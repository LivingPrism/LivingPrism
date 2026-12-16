//! Early low-4 GiB placeholder reservation (`LOW_HOLD`) for the title's 32-bit
//! `XMemVirtualAlloc` allocations (such as its 185 MiB descriptor heap).
//!
//! Ported from Kelvaroq (`kelvaroq-hle/src/modules/system/xmem/low_hold.rs`,
//! GPL-3.0-or-later): reserves a 185–512 MiB `MEM_RESERVE_PLACEHOLDER` below
//! 4 GiB before D3D12 / driver DLLs / overlays load so they cannot fragment the
//! low 4 GiB VA space and cause startup OOM.
//!
//! Default ON; set `LARP_LOW_HOLD=0` or `LARP_LOW_HOLD=off` to disable.

use std::ffi::c_void;
use std::sync::Mutex;

use windows_sys::Win32::System::Memory::{
    MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER, MEM_FREE, MEM_PRESERVE_PLACEHOLDER,
    MEM_RELEASE, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, VirtualAlloc, VirtualAlloc2,
    VirtualFree, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const MIB: usize = 1 << 20;
const GRANULE: usize = 64 << 10;
const LOW_END: usize = 1 << 32;

/// Minimum contiguous 32-bit placeholder needed by the title's descriptor heap.
const DESCRIPTORS: usize = 185 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    start: usize,
    len: usize,
    placeholder: bool,
}

static HELD: Mutex<Option<Run>> = Mutex::new(None);

/// Parses `LARP_LOW_HOLD`: defaults to ON; `0`, `off`, `false`, or `no` disables.
fn hold_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Reserves a low-4 GiB placeholder run early in startup (before D3D12 device
/// creation, driver DLL loads, or mod overlays). Graceful no-op if disabled via
/// `LARP_LOW_HOLD=0`/`off` or if `VirtualAlloc2` cannot find a contiguous run.
pub fn before_device() {
    if hold_enabled(std::env::var("LARP_LOW_HOLD").ok().as_deref()) {
        reserve(true);
    } else {
        tracing::info!("low 4 GiB: early placeholder hold disabled (LARP_LOW_HOLD)");
    }
}

/// Fallback low-4 GiB reservation before title execution if [`before_device`]
/// did not already hold a run. Respects `LARP_LOW_HOLD=0`/`off`.
pub fn hold() {
    if hold_enabled(std::env::var("LARP_LOW_HOLD").ok().as_deref()) {
        reserve(false);
    }
}

fn reserve(early: bool) {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_some() {
        return;
    }
    for len in [512 * MIB, 384 * MIB, 256 * MIB, 192 * MIB, DESCRIPTORS] {
        if !early && len < 256 * MIB {
            break;
        }
        let run = if early { reserve_low(len, true) } else { None };
        if let Some(run) = run.or_else(|| reserve_low(len, false)) {
            *held = Some(run);
            tracing::info!(
                at = format_args!("{:#x}", run.start),
                mib = len / MIB,
                placeholder = run.placeholder,
                "low 4 GiB: held for the title's 32-bit memory (LARP_LOW_HOLD)"
            );
            return;
        }
    }
    let (largest, free) = free_low();
    tracing::warn!(
        largest_free_mib = largest / MIB,
        free_mib = free / MIB,
        "low 4 GiB: no suitable run left to hold for the title"
    );
}

fn reserve_low(len: usize, placeholder: bool) -> Option<Run> {
    let kind = if placeholder {
        MEM_RESERVE | MEM_RESERVE_PLACEHOLDER
    } else {
        MEM_RESERVE
    };
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: std::ptr::null_mut(),
        HighestEndingAddress: (LOW_END - 1) as *mut c_void,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // SAFETY: reserves virtual address space below 4 GiB only (no commit);
    // `requirements` outlives the call through `parameter`.
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            len,
            kind,
            PAGE_NOACCESS,
            &mut parameter,
            1,
        )
    };
    (!at.is_null()).then_some(Run {
        start: at as usize,
        len,
        placeholder,
    })
}

/// Transfers a `size`-byte placeholder (`>= 185 MiB`, 64 KiB-aligned) directly
/// from the held low-4 GiB placeholder run, splitting off and retaining any
/// remaining tail placeholder so subsequent 32-bit allocations stay protected.
pub(super) fn take_placeholder(size: usize) -> Option<usize> {
    if size < DESCRIPTORS || !size.is_multiple_of(GRANULE) {
        return None;
    }
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let run = (*held)?;
    take_placeholder_from(&mut held, run, size)
}

fn take_placeholder_from(held: &mut Option<Run>, run: Run, size: usize) -> Option<usize> {
    if !run.placeholder || size > run.len {
        return None;
    }
    if size < run.len {
        // SAFETY: `[run.start, run.start + size)` is a 64 KiB-aligned prefix
        // of our owned placeholder reservation.
        let split = unsafe {
            VirtualFree(
                run.start as *mut c_void,
                size,
                MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
            )
        };
        if split == 0 {
            return None;
        }
        *held = Some(Run {
            start: run.start + size,
            len: run.len - size,
            ..run
        });
    } else {
        *held = None;
    }
    tracing::info!(
        at = format_args!("{:#x}", run.start),
        size,
        "low 4 GiB: placeholder transferred to the title"
    );
    Some(run.start)
}

/// Releases the held low-4 GiB run when a 32-bit reservation (or an explicit
/// address overlapping the held run) fails, retries `again()`, and re-reserves
/// the larger unused head or tail remainder so future 32-bit calls stay guarded.
pub(super) fn serve(
    base: usize,
    size: usize,
    low: bool,
    again: impl FnOnce() -> *mut c_void,
) -> *mut c_void {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    serve_from(&mut held, base, size, low, again)
}

fn serve_from(
    held: &mut Option<Run>,
    base: usize,
    size: usize,
    low: bool,
    again: impl FnOnce() -> *mut c_void,
) -> *mut c_void {
    let Some(Run { start, len, .. }) = *held else {
        return std::ptr::null_mut();
    };
    let end = start.saturating_add(len);
    let inside = base != 0 && base < end && base.saturating_add(size) > start;
    let concerned = (low && base == 0) || inside;
    if !concerned {
        return std::ptr::null_mut();
    }
    // SAFETY: releases the whole low-4 GiB reservation owned by `held`.
    if unsafe { VirtualFree(start as *mut c_void, 0, MEM_RELEASE) } == 0 {
        return std::ptr::null_mut();
    }
    *held = None;
    let at = again() as usize;
    let first = at & !(GRANULE - 1);
    let left = if at == 0 {
        Some((start, len))
    } else {
        rest((start, len), (first, at.saturating_add(size).saturating_sub(first)))
    };
    if let Some((from, bytes)) = left {
        // SAFETY: re-reserves the unused 64 KiB-aligned remainder (no commit).
        let again_held =
            unsafe { VirtualAlloc(from as *const c_void, bytes, MEM_RESERVE, PAGE_NOACCESS) };
        if !again_held.is_null() {
            *held = Some(Run {
                start: from,
                len: bytes,
                placeholder: false,
            });
        }
    }
    let still = held.map_or(0, |r| r.len / MIB);
    if at == 0 {
        tracing::warn!(
            size_mib = size / MIB,
            held_mib = still,
            "low 4 GiB: the run held is too small for the title"
        );
    } else {
        tracing::info!(
            at = format_args!("{at:#x}"),
            size_mib = size / MIB,
            held_mib = still,
            "low 4 GiB: a reservation of the title placed in the run held for it"
        );
    }
    at as *mut c_void
}

/// Returns the larger 64 KiB-aligned sub-range of `held` not covered by `used`.
fn rest(held: (usize, usize), used: (usize, usize)) -> Option<(usize, usize)> {
    let (start, end) = (held.0, held.0.saturating_add(held.1));
    let used_end = used.0.saturating_add(used.1);
    let to = used_end.checked_next_multiple_of(GRANULE).unwrap_or(usize::MAX);
    let from = used.0;
    if to <= start || from >= end {
        return Some(held);
    }
    let head = (start, from.saturating_sub(start));
    let tail = (to.min(end), end.saturating_sub(to));
    let (at, bytes) = if head.1 >= tail.1 { head } else { tail };
    let bytes = bytes / GRANULE * GRANULE;
    (bytes > 0).then_some((at, bytes))
}

pub(super) fn refused(size: usize) {
    let (largest, free) = free_low();
    tracing::warn!(
        size_mib = size / MIB,
        largest_free_mib = largest / MIB,
        free_mib = free / MIB,
        held_mib = HELD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(0, |r| r.len / MIB),
        "low 4 GiB: a 32-bit reservation of the title refused"
    );
}

fn free_low() -> (usize, usize) {
    let (mut at, mut largest, mut free) = (0usize, 0usize, 0usize);
    while at < LOW_END {
        // SAFETY: `MEMORY_BASIC_INFORMATION` is plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries our own address space into `info`.
        let got = unsafe {
            VirtualQuery(
                at as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 || info.RegionSize == 0 {
            break;
        }
        let end = (info.BaseAddress as usize)
            .saturating_add(info.RegionSize)
            .min(LOW_END);
        if end <= at {
            break;
        }
        if info.State == MEM_FREE {
            let run = end - at;
            largest = largest.max(run);
            free += run;
        }
        at = end;
    }
    (largest, free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_hold_defaults_on_and_honors_kill_switches() {
        assert!(hold_enabled(None));
        assert!(hold_enabled(Some("")));
        assert!(hold_enabled(Some("1")));
        assert!(hold_enabled(Some("on")));
        assert!(hold_enabled(Some("true")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!hold_enabled(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn rest_keeps_the_larger_granule_aligned_remainder() {
        let base = 0x1000_0000usize;
        let len = 512 * MIB;
        // Disjoint used range keeps the entire held run.
        assert_eq!(rest((base, len), (base + len, 64 * MIB)), Some((base, len)));
        assert_eq!(rest((base, len), (base - 64 * MIB, 64 * MIB)), Some((base, len)));
        // Prefix used: keeps the tail.
        assert_eq!(
            rest((base, len), (base, 185 * MIB)),
            Some((base + 185 * MIB, len - 185 * MIB))
        );
        // Suffix used: keeps the head.
        assert_eq!(
            rest((base, len), (base + 300 * MIB, 212 * MIB)),
            Some((base, 300 * MIB))
        );
        // Middle used (larger tail wins).
        assert_eq!(
            rest((base, len), (base + 100 * MIB, 100 * MIB)),
            Some((base + 200 * MIB, 312 * MIB))
        );
        // Whole range consumed -> None.
        assert_eq!(rest((base, len), (base, len)), None);
        // Sub-granule allocation rounds end up to 64 KiB.
        assert_eq!(
            rest((base, 4 * GRANULE), (base, 4096)),
            Some((base + GRANULE, 3 * GRANULE))
        );
    }

    #[test]
    fn placeholder_split_and_serve_keep_remaining_tail_held() {
        // Reserve a small isolated placeholder for testing without touching global `HELD`.
        let total = 4 * GRANULE;
        // SAFETY: reserving a private placeholder, freed before the test exits.
        let base = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                total,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        } as usize;
        assert_ne!(base, 0);
        let run = Run {
            start: base,
            len: total,
            placeholder: true,
        };
        let mut held = Some(run);

        // Split off 1 granule as a placeholder and verify 3 granules remain held.
        let taken = take_placeholder_from(&mut held, run, GRANULE).expect("placeholder split");
        assert_eq!(taken, base);
        assert_eq!(
            held,
            Some(Run {
                start: base + GRANULE,
                len: 3 * GRANULE,
                placeholder: true,
            })
        );
        // SAFETY: freeing the split-out prefix placeholder.
        assert_ne!(unsafe { VirtualFree(taken as *mut c_void, 0, MEM_RELEASE) }, 0);

        // Serve a 1-granule reservation out of the remaining 3-granule held run;
        // verify `serve_from` re-holds the 2-granule tail.
        let target = base + GRANULE;
        let served = serve_from(&mut held, target, GRANULE, true, || {
            // SAFETY: reserving the first granule of the just-freed run.
            unsafe { VirtualAlloc(target as *const c_void, GRANULE, MEM_RESERVE, PAGE_NOACCESS) }
        });
        assert_eq!(served as usize, target);
        assert_eq!(
            held,
            Some(Run {
                start: base + 2 * GRANULE,
                len: 2 * GRANULE,
                placeholder: false,
            })
        );

        // Clean up both reservations.
        // SAFETY: reservations owned by this test.
        unsafe {
            assert_ne!(VirtualFree(served, 0, MEM_RELEASE), 0);
            if let Some(rem) = held {
                assert_ne!(VirtualFree(rem.start as *mut c_void, 0, MEM_RELEASE), 0);
            }
        }
    }
}
