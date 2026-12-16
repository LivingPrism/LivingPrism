//! The title's three worker-thread object pools (192, 544, and 224 bytes each),
//! created at start from configuration sizes looked up by name hash, are doubled
//! below their 17-bit free-list ceiling (`0x1_FFF0`) unless `LARP_POOL_ROOM=0`.
//!
//! Root cause (adapted from Ravana `pools.rs`, GPL-3.0-or-later): a long session
//! (~27 minutes) hit the title's own assertion at `game_scarlett_master.exe+0x5248f91`
//! when seven worker threads found a pool's free list empty (head sentinel `0x1FFFE`).
//!
//! Build 1.0.2.1 only: BLAKE3 hash, lookup prologue, `mov r8d <hash>` immediate,
//! and exact `call rel32` target bytes are all verified fail-closed before patching.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Retail 1.0.2.1 BLAKE3 digest for which these exact RVAs are verified.
const BUILD_1_0_2_1_BLAKE3: &str =
    "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The title's lookup of a pool's size by the hash of its name:
/// `(buckets, count, hash, fallback) -> u32`.
const LOOKUP: usize = 0x50C_EF40;

/// Expected first six bytes of [`LOOKUP`].
const LOOKUP_START: [u8; 6] = [0x85, 0xD2, 0x74, 0x2A, 0x41, 0x89];

/// Opcode bytes of `mov r8d, imm32` naming the pool hash immediately before the call.
const NAMES: [u8; 2] = [0x41, 0xB8];

/// Field offset inside a pool holding its capacity (object count).
const ROOM_AT: usize = 0xC;

/// Field offset inside a pool counting objects currently in use.
const USED_AT: usize = 0x10;

/// Maximum objects a pool may hold: its free list numbers entries in 17 bits
/// and reserves `0x1FFFE` as the empty sentinel.
const MOST: u32 = 0x1_FFF0;

/// Growth factor applied to each pool's configured object count.
const TIMES: u32 = 2;

/// One of the title's worker-thread object pools.
struct Pool {
    /// RVA of the `call LOOKUP` instruction asking for its size.
    call: usize,
    /// RVA of the `mov r8d, <hash>` instruction naming its hash before `call`.
    names: usize,
    /// Name hash passed in `r8d`.
    hash: u32,
    /// RVA of the global pointer holding the constructed pool.
    global: usize,
    /// Size in bytes of each object in this pool.
    bytes: u32,
}

/// The three worker pools in the order the title constructs them.
const POOLS: [Pool; 3] = [
    Pool {
        call: 0x5AB_B940,
        names: 0x5AB_B92D,
        hash: 0x1EFC_75E3,
        global: 0x98F_14D0,
        bytes: 0xC0,
    },
    Pool {
        call: 0x5AB_BA40,
        names: 0x5AB_BA2D,
        hash: 0xDA79_3F18,
        global: 0x98F_14D8,
        bytes: 0x220,
    },
    Pool {
        call: 0x5AB_BE40,
        names: 0x5AB_BE2D,
        hash: 0x89FD_A7D2,
        global: 0x98F_14E0,
        bytes: 0xE0,
    },
];

/// Signature of the title's [`LOOKUP`] helper.
type Lookup = extern "system" fn(usize, u32, u32, u32) -> u32;

/// Runtime address of [`LOOKUP`] once verified and installed.
static LOOKUP_AT: AtomicUsize = AtomicUsize::new(0);

/// Mapped image base once verified for telemetry reads.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// High-water mark of objects in use seen by [`tell`] for each pool.
static PEAKS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

/// Configured size returned by the title's lookup for each pool.
static ASKED: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

fn parse_pool_room(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether `LARP_POOL_ROOM` is enabled (default ON; `0`/`off`/`false`/`no` disables).
fn pool_room_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_pool_room(std::env::var("LARP_POOL_ROOM").ok().as_deref()))
}

/// Computes the grown pool capacity for a requested count `asked`:
/// [`TIMES`] as many, capped at [`MOST`], and never fewer than `asked`.
const fn grown(asked: u32) -> u32 {
    let wanted = asked.saturating_mul(TIMES);
    let most = if asked > MOST { asked } else { MOST };
    if wanted > most { most } else { wanted }
}

/// Encodes the expected 5-byte `call rel32` instruction at `call_rva` targeting `target_rva`.
fn expected_call_bytes(call_rva: usize, target_rva: usize) -> Option<[u8; 5]> {
    let disp = i32::try_from(target_rva as i64 - (call_rva as i64 + 5)).ok()?;
    let mut bytes = [0xE8u8; 5];
    bytes[1..].copy_from_slice(&disp.to_le_bytes());
    Some(bytes)
}

/// Safely reads `out.len()` bytes from `address` in the current process without faulting.
#[cfg(windows)]
fn safe_read(address: usize, out: &mut [u8]) -> bool {
    if address < 0x1_0000 || out.is_empty() {
        return false;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn ReadProcessMemory(
            hprocess: *mut std::ffi::c_void,
            lpbaseaddress: *const std::ffi::c_void,
            lpbuffer: *mut std::ffi::c_void,
            nsize: usize,
            lpnumberofbytesread: *mut usize,
        ) -> i32;
    }
    let mut read = 0usize;
    // SAFETY: `ReadProcessMemory` safely checks accessibility of `address` in
    // this process and writes at most `out.len()` bytes into `out`.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const std::ffi::c_void,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut read,
        )
    };
    ok != 0 && read == out.len()
}

#[cfg(not(windows))]
fn safe_read(_address: usize, _out: &mut [u8]) -> bool {
    false
}

/// Verifies that mapped memory at `address` starts with `expected`.
fn holds(address: usize, expected: &[u8]) -> bool {
    let mut actual = vec![0u8; expected.len()];
    safe_read(address, &mut actual) && actual == expected
}

/// Replacement for [`LOOKUP`] at the three worker-pool creation call sites:
/// invokes the title's lookup, records the requested size, and returns [`grown`].
extern "system" fn sized(buckets: usize, count: u32, hash: u32, fallback: u32) -> u32 {
    let at = LOOKUP_AT.load(Ordering::Acquire);
    // SAFETY: `LOOKUP_AT` was verified against `LOOKUP_START` and holds `Lookup`.
    let lookup = unsafe { std::mem::transmute::<usize, Lookup>(at) };
    let asked = lookup(buckets, count, hash, fallback);
    let Some(place) = POOLS.iter().position(|pool| pool.hash == hash) else {
        return asked;
    };
    let room = grown(asked);
    if let Some(noted) = ASKED.get(place) {
        noted.store(asked, Ordering::Relaxed);
    }
    let bytes = POOLS.get(place).map_or(0, |pool| pool.bytes);
    tracing::info!(
        hash = format_args!("{hash:#010x}"),
        bytes,
        asked,
        room,
        "pools: worker object pool grown above configured size (LARP_POOL_ROOM)"
    );
    room
}

fn word(address: usize) -> Option<u32> {
    let mut bytes = [0u8; 4];
    safe_read(address, &mut bytes).then(|| u32::from_le_bytes(bytes))
}

fn pointer(address: usize) -> Option<usize> {
    let mut bytes = [0u8; 8];
    safe_read(address, &mut bytes)
        .then(|| u64::from_le_bytes(bytes))
        .and_then(|value| usize::try_from(value).ok())
        .filter(|&value| value >= 0x1_0000)
}

fn told(base: usize, place: usize, pool: &Pool) -> String {
    let Some(made) = pointer(base + pool.global) else {
        return String::from("-");
    };
    let (Some(used), Some(room)) = (word(made + USED_AT), word(made + ROOM_AT)) else {
        return String::from("-");
    };
    let most = PEAKS.get(place).map_or(used, |peak| {
        peak.fetch_max(used, Ordering::Relaxed).max(used)
    });
    format!("{used}/{most}/{room}")
}

/// Logs each worker pool's current in-use count, peak since start, capacity,
/// and originally requested size (`used/most/room`). Safe to call from periodic
/// report callbacks; no-op on unknown builds or before install.
#[allow(dead_code)]
pub(crate) fn tell() {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let [small, large, middle] = [0, 1, 2].map(|place| {
        POOLS
            .get(place)
            .map_or_else(|| String::from("-"), |pool| told(base, place, pool))
    });
    let asked = ASKED.each_ref().map(|a| a.load(Ordering::Relaxed));
    tracing::info!(
        objects_192 = %small,
        objects_544 = %large,
        objects_224 = %middle,
        asked = ?asked,
        grown = pool_room_on(),
        "pools: worker object pools (used/peak/room; LARP_POOL_ROOM)"
    );
}

/// Redirects the three worker-pool size lookup call sites in the image at `base`
/// (`blake3_hex`) to [`sized`] unless `LARP_POOL_ROOM=0`. Fail-closed: verifies
/// build digest, lookup prologue, `mov r8d <hash>` immediate, and exact `call`
/// displacement bytes before patching. Call before the title starts.
pub(crate) fn install(blake3_hex: &str, base: usize) {
    if blake3_hex != BUILD_1_0_2_1_BLAKE3 || larp_game::hooks::hooks(blake3_hex).is_none() {
        return;
    }
    BASE.store(base, Ordering::Release);
    if !pool_room_on() {
        tracing::info!("pools: worker pool growth disabled (LARP_POOL_ROOM=0); keeping configured sizes");
        return;
    }
    if !holds(base + LOOKUP, &LOOKUP_START) {
        tracing::warn!(
            "pools: size lookup at title+{LOOKUP:#x} differs from expected build bytes; keeping configured pool sizes (LARP_POOL_ROOM)"
        );
        return;
    }
    LOOKUP_AT.store(base + LOOKUP, Ordering::Release);
    let hook = sized as *const () as usize;
    let mut patched = 0usize;
    for pool in &POOLS {
        let mut names = [0u8; 6];
        names[..2].copy_from_slice(&NAMES);
        names[2..].copy_from_slice(&pool.hash.to_le_bytes());
        if !holds(base + pool.names, &names) {
            tracing::warn!(
                hash = format_args!("{:#010x}", pool.hash),
                rva = format_args!("{:#x}", pool.names),
                "pools: pool hash load differs from expected build bytes; keeping configured size (LARP_POOL_ROOM)"
            );
            continue;
        }
        let Some(old_call) = expected_call_bytes(pool.call, LOOKUP) else {
            tracing::warn!(
                hash = format_args!("{:#010x}", pool.hash),
                "pools: call displacement out of 32-bit range; keeping configured size (LARP_POOL_ROOM)"
            );
            continue;
        };
        // SAFETY: build digest, `LOOKUP_START`, `mov r8d <hash>`, and exact `E8`
        // call bytes to `LOOKUP` are all verified, and no title thread has started.
        match unsafe { larp_loader::call_site(base + pool.call, &old_call, hook) } {
            Ok(()) => patched += 1,
            Err(error) => tracing::warn!(
                hash = format_args!("{:#010x}", pool.hash),
                %error,
                "pools: could not redirect pool size call; keeping configured size (LARP_POOL_ROOM)"
            ),
        }
    }
    if patched > 0 {
        tracing::info!(
            patched,
            total = POOLS.len(),
            "pools: worker object pool size lookups redirected (2x capacity cap {MOST:#x}, LARP_POOL_ROOM)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{LOOKUP, MOST, POOLS, expected_call_bytes, grown, parse_pool_room, safe_read};

    #[test]
    fn pools_take_twice_the_size_asked() {
        assert_eq!(grown(0), 0);
        assert_eq!(grown(1), 2);
        assert_eq!(grown(20_000), 40_000);
        assert_eq!(grown(MOST / 2 + 1), MOST);
        assert_eq!(grown(MOST), MOST);
        assert_eq!(grown(MOST + 5), MOST + 5);
    }

    #[test]
    fn pool_room_flag_defaults_on_and_honors_opt_out() {
        assert!(parse_pool_room(None));
        assert!(parse_pool_room(Some("")));
        assert!(parse_pool_room(Some("1")));
        assert!(parse_pool_room(Some("on")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!parse_pool_room(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn expected_call_bytes_encodes_relative_call_to_lookup() {
        for pool in &POOLS {
            let bytes = expected_call_bytes(pool.call, LOOKUP).expect("in 32-bit reach");
            assert_eq!(bytes[0], 0xE8);
            let rel = i32::from_le_bytes(bytes[1..5].try_into().unwrap()) as i64;
            assert_eq!(pool.call as i64 + 5 + rel, LOOKUP as i64);
        }
    }

    #[cfg(windows)]
    #[test]
    fn safe_read_reads_valid_memory_and_rejects_null() {
        let sample = 0x1234_5678u32;
        let mut buf = [0u8; 4];
        assert!(safe_read((&raw const sample) as usize, &mut buf));
        assert_eq!(u32::from_le_bytes(buf), sample);
        assert!(!safe_read(0, &mut buf));
        assert!(!safe_read(0x100, &mut buf));
    }
}
