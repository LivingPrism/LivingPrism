//! Bounded object-handle-map probe guard for `frameheap_view_entry_fill_q`
//! (`view_entry`, Kelvaroq S2, GPL-3.0-or-later).
//!
//! Prevents in-world watchdog freezes when a view-finish job worker looks up
//! an object whose handle key is missing (or whose pool slot was freed and
//! reused with a newer generation) in the title's open-addressed SwissTable-style
//! object map, where the title's probe loop never terminates.
//!
//! Build-verified against retail 1.0.2.1 (`RETAIL_BUILD`) and prologue-verified
//! via `larp_loader::detour` before patching a single byte. Default ON; set
//! `LARP_VIEW_ENTRY_GUARD=0` or `LARP_VIEW_ENTRY_GUARD=off` to disable.

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const GROUP: usize = 16;
const SLOT_BYTES: usize = 8;
const GROUP_BYTES: usize = GROUP + GROUP * SLOT_BYTES;
const FREE_SLOT: u8 = 0x80;
const NULL_KEY: u32 = 0x1_FFFF;
const SLOT_BITS: u32 = 0x3F_FFFF;

#[derive(Debug, Clone, Copy)]
struct GuestFn {
    rva: usize,
    entry: &'static [u8],
    rip_relative: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
struct ViewEntryFill {
    function: GuestFn,
    pools: usize,
    pool_type_at: usize,
    pool_base_at: usize,
    pool_stride_at: usize,
    pool_generations_at: usize,
    map_groups: usize,
    map_count: usize,
    map_table: usize,
    readers: usize,
}

const SITE_1_0_2_1: ViewEntryFill = ViewEntryFill {
    // push r15; push r14; push r13
    function: GuestFn {
        rva: 0x50E_B750,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    pools: 0xABB_E7C0,
    pool_type_at: 0x30,
    pool_base_at: 0,
    pool_stride_at: 8,
    pool_generations_at: 0x28,
    map_groups: 0x876_FC48,
    map_count: 0x876_FC4C,
    map_table: 0x876_FC50,
    readers: 0x8D7_A9B0,
};

fn site(blake3_hex: &str) -> Option<ViewEntryFill> {
    RETAIL_BUILD
        .eq_ignore_ascii_case(blake3_hex)
        .then_some(SITE_1_0_2_1)
}

fn hash(key: u32) -> u32 {
    let mut h = key ^ (key >> 16);
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    h = h.wrapping_mul(0xC2B2_AE35);
    h ^ (h >> 16)
}

fn make_key(pool_type: u8, index: u64, generation: u32) -> u32 {
    ((u32::from(pool_type) & 0x1F) << 17)
        | (index as u32 & 0x1_FFFF)
        | ((generation << 5) & 0xFFC0_0000)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
struct SlotPosition {
    group: usize,
    slot: usize,
}

/// Probes the object handle map for `key`, visiting each of the `groups`
/// power-of-two groups at most once so a missing key can never spin forever.
fn probe_key(
    key: u32,
    groups: u32,
    control: impl Fn(usize) -> [u8; GROUP],
    slot_key: impl Fn(usize, usize) -> u32,
) -> Option<SlotPosition> {
    if groups == 0 || !groups.is_power_of_two() {
        return None;
    }
    let h = hash(key);
    let tag = (h & 0x7F) as u8;
    let mask = groups.wrapping_sub(1);
    let mut g = h >> 7;
    for _ in 0..groups {
        let group = (g & mask) as usize;
        let bytes = control(group);
        for (slot, &byte) in bytes.iter().enumerate() {
            if byte == tag && slot_key(group, slot) == key {
                return Some(SlotPosition { group, slot });
            }
        }
        g = g.wrapping_add(1);
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct MissReport {
    full: usize,
    same_slot: Option<u32>,
}

fn describe_miss(
    key: u32,
    groups: u32,
    control: impl Fn(usize) -> [u8; GROUP],
    slot_key: impl Fn(usize, usize) -> u32,
) -> MissReport {
    let mut c = MissReport::default();
    for group in 0..groups as usize {
        for (slot, &byte) in control(group).iter().enumerate() {
            if byte & FREE_SLOT != 0 {
                continue;
            }
            c.full += 1;
            let k = slot_key(group, slot);
            if c.same_slot.is_none() && k != key && (k & SLOT_BITS) == (key & SLOT_BITS) {
                c.same_slot = Some(k);
            }
        }
    }
    c
}

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TABLE: OnceLock<(ViewEntryFill, usize)> = OnceLock::new();
static MISSES: AtomicU64 = AtomicU64::new(0);

const MISSES_SAID: u64 = 16;
const MISSES_PER_LINE: u64 = 1024;

type Fill = extern "system" fn(u64, usize, usize, u64, u64, u64, u64) -> u64;

unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: caller guarantees `address` points to readable title memory.
    unsafe { (address as *const T).read_unaligned() }
}

unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: caller guarantees `address` points to a readable title global.
    unsafe { (address as *const T).read_volatile() }
}

unsafe fn object_key(t: &ViewEntryFill, image: usize, object: usize) -> Option<u32> {
    if object == 0 {
        return Some(NULL_KEY);
    }
    // SAFETY: `t` is verified for this exact build mapped at `image`; `object`
    // is the title's live object pointer passed into `frameheap_view_entry_fill_q`.
    unsafe {
        let pool_type: u8 = load(object + t.pool_type_at);
        let pool: usize = global(image + t.pools + 8 * usize::from(pool_type));
        if pool < 0x1_0000 {
            return None;
        }
        let base: u64 = load(pool + t.pool_base_at);
        let stride = u64::from(load::<u32>(pool + t.pool_stride_at));
        if stride == 0 {
            return None;
        }
        let index = ((object as u64).wrapping_sub(base) / stride) & 0x1_FFFF;
        let generations: usize = load(pool + t.pool_generations_at);
        if generations < 0x1_0000 {
            return None;
        }
        let generation: u32 = load(generations + 4 * index as usize);
        Some(make_key(pool_type, index, generation))
    }
}

struct Miss {
    key: u32,
    groups: u32,
    count: u32,
    readers: u32,
    census: MissReport,
}

unsafe fn missing(t: &ViewEntryFill, image: usize, key: u32) -> Option<Miss> {
    // SAFETY: `t` is verified for this exact build mapped at `image`.
    unsafe {
        let groups: u32 = global(image + t.map_groups);
        let table: usize = global(image + t.map_table);
        if groups != 0 && (table < 0x1_0000 || !groups.is_power_of_two()) {
            return None;
        }
        let control = |g: usize| -> [u8; GROUP] { load(table + g * GROUP_BYTES) };
        let slot_key =
            |g: usize, s: usize| -> u32 { load(table + g * GROUP_BYTES + GROUP + s * SLOT_BYTES) };
        if probe_key(key, groups, control, slot_key).is_some() {
            return None;
        }
        Some(Miss {
            key,
            groups,
            count: global(image + t.map_count),
            readers: global(image + t.readers),
            census: describe_miss(key, groups, control, slot_key),
        })
    }
}

fn said(miss: &Miss, id: u64, object: usize, views: u64) {
    let n = MISSES.fetch_add(1, Ordering::Relaxed) + 1;
    if n > MISSES_SAID && !n.is_multiple_of(MISSES_PER_LINE) {
        return;
    }
    let k = miss.key;
    let same = match miss.census.same_slot {
        Some(other) => format!(
            "{other:#x} (generation bits {:#x}: the slot was freed and reused)",
            other >> 22
        ),
        None => "none".to_owned(),
    };
    tracing::warn!(
        "view finish: object {object:#x} (key {k:#x}: pool type {}, slot {:#x}, generation bits {:#x}; entity id {:#x}, \
         views {:#x}) is in no group of the title's map of objects ({} groups, count {}, {} full slots; same slot: {same}; \
         view finish jobs running {:#x}): its item is left out of the views' lists for this frame, where the title's \
         lookup would never end (miss {n}; LARP_VIEW_ENTRY_GUARD=0 disables)",
        (k >> 17) & 0x1F,
        k & 0x1_FFFF,
        k >> 22,
        id as u32,
        views as u8,
        miss.groups,
        miss.count,
        miss.census.full,
        miss.readers,
    );
}

extern "system" fn entry_filling(
    id: u64,
    object: usize,
    item: usize,
    a: u64,
    b: u64,
    flag: u64,
    views: u64,
) -> u64 {
    // SAFETY: installed detour saved the original function with `Fill` ABI.
    let original: Fill =
        unsafe { std::mem::transmute::<usize, Fill>(ORIGINAL.load(Ordering::Acquire)) };
    // SAFETY: `TABLE` is populated only for the verified build mapped at `image`.
    if let Some((t, image)) = TABLE.get()
        && let Some(key) = unsafe { object_key(t, *image, object) }
        && let Some(miss) = unsafe { missing(t, *image, key) }
    {
        said(&miss, id, object, views);
        return 0;
    }
    original(id, object, item, a, b, flag, views)
}

fn wanted(value: Option<&OsStr>) -> bool {
    !value.and_then(OsStr::to_str).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Installs the bounded handle-map probe guard on verified retail 1.0.2.1 builds.
/// Leaves any other binary or mismatched prologue completely untouched.
pub fn install(blake3_hex: &str, base: usize) {
    const WITHOUT: &str =
        "an object missing from the title's map spins a job worker until the title's watchdog stops the game";
    if !wanted(std::env::var_os("LARP_VIEW_ENTRY_GUARD").as_deref()) {
        tracing::info!(
            "hook: frameheap_view_entry_fill_q left as it was (LARP_VIEW_ENTRY_GUARD=0): {WITHOUT}"
        );
        return;
    }
    let Some(t) = site(blake3_hex) else {
        tracing::debug!("hook: none for this build (frameheap_view_entry_fill_q): {WITHOUT}");
        return;
    };
    let _ = TABLE.set((t, base));
    let f = t.function;
    // SAFETY: exact build hash checked above; `larp_loader::detour` verifies
    // the exact prologue bytes before writing and no title thread runs yet.
    match unsafe {
        larp_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            entry_filling as *const () as usize,
            &ORIGINAL,
        )
    } {
        Ok(()) => tracing::info!(
            "hook: frameheap_view_entry_fill_q at title+{:#x} (handle-map probe bounded, LARP_VIEW_ENTRY_GUARD=0 off)",
            f.rva
        ),
        Err(e) => tracing::warn!(
            "hook: frameheap_view_entry_fill_q at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_finds_direct_and_wrapped_keys_and_terminates_on_full_table_miss() {
        let groups = 4u32;
        let k1 = make_key(3, 0x42, 5 << 17);
        let k2 = make_key(3, 0x42, 6 << 17); // same slot, newer generation
        assert_ne!(k1, k2);
        let h1 = hash(k1);
        let tag1 = (h1 & 0x7F) as u8;
        let start_g = ((h1 >> 7) & (groups - 1)) as usize;
        let wrapped_g = (start_g + 2) % groups as usize;

        // Place k1 two groups past its primary group (linear wrap-around) and fill
        // every other slot with non-matching occupied entries (no FREE_SLOT byte!)
        // to prove probe_key terminates in `groups` iterations instead of spinning.
        let mut ctrl = [[0x7Fu8; GROUP]; 4];
        let mut keys = [[0xDEAD_BEEFu32; GROUP]; 4];
        // Avoid accidental tag collision with k1 or k2.
        for g in 0..4 {
            for s in 0..GROUP {
                ctrl[g][s] = (tag1 + 1) & 0x7F;
            }
        }
        ctrl[wrapped_g][9] = tag1;
        keys[wrapped_g][9] = k1;

        assert_eq!(
            probe_key(k1, groups, |g| ctrl[g], |g, s| keys[g][s]),
            Some(SlotPosition {
                group: wrapped_g,
                slot: 9
            })
        );
        // Searching for stale generation `k2` misses cleanly without hanging.
        assert_eq!(probe_key(k2, groups, |g| ctrl[g], |g, s| keys[g][s]), None);

        // `describe_miss` finds the reused slot with the newer/other generation.
        let miss = describe_miss(k2, groups, |g| ctrl[g], |g, s| keys[g][s]);
        assert_eq!(miss.full, 4 * GROUP);
        assert_eq!(miss.same_slot, Some(k1));

        // Degenerate empty / non-power-of-two table never loops or panics.
        assert_eq!(probe_key(k1, 0, |_| [FREE_SLOT; GROUP], |_, _| 0), None);
        assert_eq!(probe_key(k1, 3, |_| [FREE_SLOT; GROUP], |_, _| 0), None);
    }

    #[test]
    fn retail_site_matches_view_items_globals_and_kill_switch() {
        assert!(site("0000000000000000").is_none());
        let t = site(RETAIL_BUILD).expect("retail 1.0.2.1 site");
        let vi = larp_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.heap_events)
            .expect("retail heap_events")
            .view_items;
        assert_eq!(t.pools, vi.pools);
        assert_eq!(t.pool_type_at, vi.pool_at);
        assert_eq!(t.pool_stride_at, vi.pool_stride_at);
        assert_eq!(t.pool_generations_at, vi.pool_generations_at);
        assert_eq!(t.map_groups, vi.map);
        assert_eq!(GROUP_BYTES, vi.map_group);
        assert!((5..=19).contains(&t.function.entry.len()));
        assert!(t.function.rip_relative.is_empty());

        assert!(wanted(None));
        assert!(wanted(Some(OsStr::new("1"))));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!wanted(Some(OsStr::new(off))), "{off:?}");
        }
    }
}
