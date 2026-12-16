//! Throttles D3D12's internal `"D3D Background Thread"` worker threads so
//! background driver shader recompilation does not preempt active render,
//! recording, or submission threads.
//!
//! When the host system has at least 6 logical CPUs (`MIN_LOGICAL_CPUS = 6`),
//! each detected `"D3D Background Thread"` in this process is lowered to
//! `THREAD_PRIORITY_IDLE` and assigned via `SetThreadSelectedCpuSets` to the
//! last 2 logical CPUs (preferring lower efficiency class when heterogeneous).
//!
//! Kill-switch: `LARP_DRIVER_BG_THREADS=0` (default ON).

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessAffinityMask, GetThreadDescription,
    OpenThread, SetThreadPriority, THREAD_PRIORITY_IDLE, THREAD_QUERY_LIMITED_INFORMATION,
    THREAD_SET_LIMITED_INFORMATION,
};

/// Minimum logical CPU count required before pinning/throttling D3D driver
/// background threads (avoids starving driver compilation on 4-core CPUs).
const MIN_LOGICAL_CPUS: usize = 6;

/// How many trailing logical CPUs are reserved for D3D driver background work.
const PIN_CPU_COUNT: usize = 2;

/// Polling cadence for discovering newly spawned D3D background threads.
const SCAN_INTERVAL: Duration = Duration::from_secs(1);

const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;

#[repr(C)]
struct ThreadEntry32 {
    dw_size: u32,
    cnt_usage: u32,
    th32_thread_id: u32,
    th32_owner_process_id: u32,
    tp_base_pri: i32,
    tp_delta_pri: i32,
    dw_flags: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> HANDLE;
    fn Thread32First(h_snapshot: HANDLE, lpte: *mut ThreadEntry32) -> i32;
    fn Thread32Next(h_snapshot: HANDLE, lpte: *mut ThreadEntry32) -> i32;
}

/// Prefix of the WinNT `SYSTEM_CPU_SET_INFORMATION` header (`winnt.h`), up
/// through `EfficiencyClass`, matching both x64 and ARM64 Windows ABIs.
#[repr(C)]
struct CpuSetHeader {
    size: u32,
    kind: u32,
    id: u32,
    group: u16,
    logical_processor_index: u8,
    core_index: u8,
    last_level_cache_index: u8,
    numa_node_index: u8,
    efficiency_class: u8,
}

type GetSystemCpuSetInformationFn = unsafe extern "system" fn(
    information: *mut c_void,
    buffer_length: u32,
    returned_length: *mut u32,
    process: HANDLE,
    flags: u32,
) -> i32;

type SetThreadSelectedCpuSetsFn = unsafe extern "system" fn(
    thread: HANDLE,
    cpu_set_ids: *const u32,
    cpu_set_id_count: u32,
) -> i32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    IdleAndPin,
    IdleOnly,
}

fn mode_of(val: Option<&str>) -> Mode {
    let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return Mode::IdleAndPin;
    };
    match raw.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Mode::Off,
        "priority" | "idle-only" | "idle_only" => Mode::IdleOnly,
        _ => Mode::IdleAndPin,
    }
}

fn should_run(mode: Mode, logical_cpus: usize) -> bool {
    mode != Mode::Off && logical_cpus >= MIN_LOGICAL_CPUS
}

fn is_d3d_background(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.starts_with("larp-") && trimmed.starts_with("D3D Background Thread")
}

/// Selects the last `PIN_CPU_COUNT` CPU Set IDs from `(id, logical_index, efficiency_class)`
/// entries (sorting by ascending efficiency class first when heterogeneous, then
/// preferring the highest logical indices so background threads sit on the tail
/// E-cores / last 2 logical CPUs).
fn pick_tail_cpu_sets(entries: &[(u32, u8, u8)]) -> Vec<u32> {
    if entries.is_empty() {
        return Vec::new();
    }
    let min_eff = entries.iter().map(|&(_, _, eff)| eff).min().unwrap_or(0);
    let mut candidates: Vec<(u32, u8)> = entries
        .iter()
        .filter(|&&(_, _, eff)| eff == min_eff)
        .map(|&(id, logical, _)| (id, logical))
        .collect();
    if candidates.len() < PIN_CPU_COUNT {
        candidates = entries.iter().map(|&(id, logical, _)| (id, logical)).collect();
    }
    candidates.sort_by_key(|&(_, logical)| logical);
    if candidates.len() > PIN_CPU_COUNT {
        candidates = candidates.split_off(candidates.len() - PIN_CPU_COUNT);
    }
    candidates.into_iter().map(|(id, _)| id).collect()
}

/// Filters `entries` to ALL logical CPUs allowed by `proc_mask` (when non-zero)
/// BEFORE delegating to [`pick_tail_cpu_sets`], so hybrid topologies whose
/// E-cores are not the highest logical indices still route background threads
/// onto E-cores while staying strictly inside the process affinity mask.
fn select_tail_cpu_sets_for_mask(entries: &[(u32, u8, u8)], proc_mask: usize) -> Vec<u32> {
    if proc_mask != 0 {
        let filtered: Vec<(u32, u8, u8)> = entries
            .iter()
            .copied()
            .filter(|&(_, logical, _)| {
                (logical as usize) < usize::BITS as usize
                    && ((proc_mask >> usize::from(logical)) & 1) != 0
            })
            .collect();
        if !filtered.is_empty() {
            return pick_tail_cpu_sets(&filtered);
        }
    }
    pick_tail_cpu_sets(entries)
}

fn resolve_cpu_set_apis() -> Option<(GetSystemCpuSetInformationFn, SetThreadSelectedCpuSetsFn)> {
    // SAFETY: `kernel32.dll` is always loaded in Win32 processes; symbol names
    // are NUL-terminated ASCII strings.
    unsafe {
        let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        if k32.is_null() {
            return None;
        }
        let get_fn = GetProcAddress(k32, b"GetSystemCpuSetInformation\0".as_ptr())?;
        let set_fn = GetProcAddress(k32, b"SetThreadSelectedCpuSets\0".as_ptr())?;
        Some((
            std::mem::transmute::<_, GetSystemCpuSetInformationFn>(get_fn),
            std::mem::transmute::<_, SetThreadSelectedCpuSetsFn>(set_fn),
        ))
    }
}

fn query_tail_cpu_sets(get_info: GetSystemCpuSetInformationFn) -> Vec<u32> {
    let mut needed: u32 = 0;
    // SAFETY: probing required buffer size with null output pointer.
    unsafe {
        let _ = get_info(
            std::ptr::null_mut(),
            0,
            &mut needed,
            GetCurrentProcess(),
            0,
        );
    }
    if needed < size_of::<CpuSetHeader>() as u32 {
        return Vec::new();
    }
    let mut buf = vec![0u8; needed as usize];
    let mut returned: u32 = 0;
    // SAFETY: `buf` is at least `needed` bytes and writable.
    let ok = unsafe {
        get_info(
            buf.as_mut_ptr().cast(),
            needed,
            &mut returned,
            GetCurrentProcess(),
            0,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let total = (returned as usize).min(buf.len());
    let mut entries: Vec<(u32, u8, u8)> = Vec::new();
    let mut off = 0usize;
    while off + size_of::<CpuSetHeader>() <= total {
        // SAFETY: unaligned read of `CpuSetHeader` within `buf[..total]`.
        let hdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast::<CpuSetHeader>()) };
        if hdr.size < size_of::<CpuSetHeader>() as u32 || off + hdr.size as usize > total {
            break;
        }
        // `CpuSetInformation` == 0; group 0 matches `GetProcessAffinityMask`.
        if hdr.kind == 0 && hdr.group == 0 {
            entries.push((hdr.id, hdr.logical_processor_index, hdr.efficiency_class));
        }
        off += hdr.size as usize;
    }
    // Filter by current process affinity mask (group 0) when available so we
    // never pick CPUs outside the process's allowed set, preserving all allowed
    // E-cores before `pick_tail_cpu_sets` chooses the lowest-efficiency tail.
    let mut proc_mask: usize = 0;
    let mut sys_mask: usize = 0;
    // SAFETY: out pointers valid for the call.
    let mask = if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut proc_mask, &mut sys_mask) } != 0 {
        proc_mask
    } else {
        0
    };
    select_tail_cpu_sets_for_mask(&entries, mask)
}

fn thread_description(handle: HANDLE) -> Option<String> {
    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: `handle` has `THREAD_QUERY_LIMITED_INFORMATION`; Win32 allocates
    // `raw` via `LocalAlloc` and we release it with `LocalFree`.
    let hr = unsafe { GetThreadDescription(handle, &mut raw) };
    if hr < 0 || raw.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: `raw` is a NUL-terminated UTF-16 string returned by `GetThreadDescription`.
    unsafe {
        while len < 512 && *raw.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(raw, len);
        let text = String::from_utf16_lossy(slice);
        LocalFree(raw.cast());
        Some(text)
    }
}

fn scan_once(
    mode: Mode,
    cpu_sets: &[u32],
    set_cpu_sets: Option<SetThreadSelectedCpuSetsFn>,
    seen: &mut HashSet<u32>,
) -> usize {
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: `TH32CS_SNAPTHREAD` enumerates threads across processes; handle
    // is closed before returning.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return 0;
    }
    let mut active = HashSet::new();
    let mut throttled = 0usize;
    let mut entry = ThreadEntry32 {
        dw_size: size_of::<ThreadEntry32>() as u32,
        cnt_usage: 0,
        th32_thread_id: 0,
        th32_owner_process_id: 0,
        tp_base_pri: 0,
        tp_delta_pri: 0,
        dw_flags: 0,
    };
    // SAFETY: `snap` is valid and `entry.dw_size` is initialized.
    let mut ok = unsafe { Thread32First(snap, &mut entry) } != 0;
    while ok {
        if entry.th32_owner_process_id == pid {
            let tid = entry.th32_thread_id;
            active.insert(tid);
            if !seen.contains(&tid) {
                let access = THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION;
                // SAFETY: opens a thread belonging to the current process.
                let handle = unsafe { OpenThread(access, 0, tid) };
                if !handle.is_null() {
                    if let Some(desc) = thread_description(handle) {
                        if is_d3d_background(&desc) {
                            // SAFETY: valid handle with `THREAD_SET_LIMITED_INFORMATION`.
                            unsafe {
                                SetThreadPriority(handle, THREAD_PRIORITY_IDLE);
                                if mode == Mode::IdleAndPin
                                    && let Some(set_fn) = set_cpu_sets
                                    && !cpu_sets.is_empty()
                                {
                                    let _ = set_fn(handle, cpu_sets.as_ptr(), cpu_sets.len() as u32);
                                }
                            }
                            seen.insert(tid);
                            throttled += 1;
                        } else if !desc.trim().is_empty() {
                            // Named non-D3D thread: remember so we don't reopen every second.
                            seen.insert(tid);
                        }
                    }
                    // SAFETY: valid handle opened above.
                    unsafe { CloseHandle(handle) };
                }
            }
        }
        entry.dw_size = size_of::<ThreadEntry32>() as u32;
        // SAFETY: `snap` is valid and `entry.dw_size` is initialized.
        ok = unsafe { Thread32Next(snap, &mut entry) } != 0;
    }
    // SAFETY: valid snapshot handle.
    unsafe { CloseHandle(snap) };
    // Prune exited thread IDs so OS TID reuse is never misclassified.
    seen.retain(|tid| active.contains(tid));
    throttled
}

static STOP: AtomicBool = AtomicBool::new(false);
static STOP_LOCK: Mutex<()> = Mutex::new(());
static STOP_WAKE: Condvar = Condvar::new();

/// Starts the D3D driver background-thread monitor once after host device
/// creation. No-op when disabled (`LARP_DRIVER_BG_THREADS=0`) or when the
/// machine has fewer than 6 logical CPUs.
pub(crate) fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let mode = mode_of(std::env::var("LARP_DRIVER_BG_THREADS").ok().as_deref());
        let logical_cpus = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        if !should_run(mode, logical_cpus) {
            tracing::debug!(
                ?mode,
                logical_cpus,
                "driver bg threads: inactive (LARP_DRIVER_BG_THREADS or < {MIN_LOGICAL_CPUS} logical CPUs)"
            );
            return;
        }
        let apis = resolve_cpu_set_apis();
        let cpu_sets = if mode == Mode::IdleAndPin {
            apis.map(|(get_fn, _)| query_tail_cpu_sets(get_fn))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let set_cpu_sets = apis.map(|(_, set_fn)| set_fn);
        tracing::info!(
            ?mode,
            logical_cpus,
            ?cpu_sets,
            "driver bg threads: throttling D3D Background Thread workers (LARP_DRIVER_BG_THREADS)"
        );
        let _ = std::thread::Builder::new()
            .name("larp-driver-bg".into())
            .spawn(move || {
                // SAFETY: `GetCurrentThread` returns a valid pseudo-handle.
                unsafe {
                    SetThreadPriority(
                        windows_sys::Win32::System::Threading::GetCurrentThread(),
                        windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL,
                    );
                }
                let mut seen: HashSet<u32> = HashSet::new();
                let mut total_throttled = 0usize;
                loop {
                    let newly = scan_once(mode, &cpu_sets, set_cpu_sets, &mut seen);
                    if newly > 0 {
                        total_throttled += newly;
                        tracing::debug!(
                            newly,
                            total = total_throttled,
                            "driver bg threads: applied idle priority/CPU-set cap to D3D Background Thread"
                        );
                    }
                    if STOP.load(Ordering::Acquire) {
                        break;
                    }
                    let guard = STOP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    if STOP.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = STOP_WAKE.wait_timeout(guard, SCAN_INTERVAL);
                    if STOP.load(Ordering::Acquire) {
                        break;
                    }
                }
            });
    });
}

/// Signals the background-thread watcher to exit cleanly on shutdown.
pub(crate) fn stop() {
    STOP.store(true, Ordering::Release);
    let _guard = STOP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    STOP_WAKE.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_of_defaults_on_and_honors_overrides() {
        assert_eq!(mode_of(None), Mode::IdleAndPin);
        assert_eq!(mode_of(Some("")), Mode::IdleAndPin);
        assert_eq!(mode_of(Some("1")), Mode::IdleAndPin);
        assert_eq!(mode_of(Some("on")), Mode::IdleAndPin);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("off")), Mode::Off);
        assert_eq!(mode_of(Some("false")), Mode::Off);
        assert_eq!(mode_of(Some("no")), Mode::Off);
        assert_eq!(mode_of(Some("priority")), Mode::IdleOnly);
    }

    #[test]
    fn should_run_requires_at_least_six_logical_cpus() {
        assert!(!should_run(Mode::IdleAndPin, 4));
        assert!(!should_run(Mode::IdleAndPin, 5));
        assert!(should_run(Mode::IdleAndPin, 6));
        assert!(should_run(Mode::IdleAndPin, 16));
        assert!(!should_run(Mode::Off, 16));
    }

    #[test]
    fn identifies_only_d3d_background_threads() {
        assert!(is_d3d_background("D3D Background Thread"));
        assert!(is_d3d_background("D3D Background Thread 0"));
        assert!(!is_d3d_background("larp-driver-bg"));
        assert!(!is_d3d_background("larp-retire"));
        assert!(!is_d3d_background("RenderThread"));
        assert!(!is_d3d_background(""));
    }

    #[test]
    fn select_tail_cpu_sets_for_mask_preserves_hybrid_ecores_not_at_tail() {
        // Hybrid topology where E-cores (eff=0) are logical 0..=3 and P-cores
        // (eff=1) are logical 4..=7 (NOT the last 2 logical indices!).
        let ecores_first = [
            (256, 0, 0),
            (257, 1, 0),
            (258, 2, 0),
            (259, 3, 0),
            (260, 4, 1),
            (261, 5, 1),
            (262, 6, 1),
            (263, 7, 1),
        ];
        // Full 8-CPU affinity mask must select the tail E-cores (258, 259), NOT P-cores (262, 263).
        assert_eq!(select_tail_cpu_sets_for_mask(&ecores_first, 0b1111_1111), vec![258, 259]);
        // Restricted mask allowing only E-cores 0..=1 and P-cores 4..=7 still picks E-cores (256, 257).
        assert_eq!(select_tail_cpu_sets_for_mask(&ecores_first, 0b1111_0011), vec![256, 257]);
        // Restricted mask excluding all E-cores falls back to the tail allowed P-cores (262, 263).
        assert_eq!(select_tail_cpu_sets_for_mask(&ecores_first, 0b1111_0000), vec![262, 263]);

        // Hybrid topology with E-cores in the middle (logical 4..=5) and P-cores at 0..=3, 6..=7.
        let ecores_middle = [
            (300, 0, 1),
            (301, 1, 1),
            (302, 2, 1),
            (303, 3, 1),
            (304, 4, 0),
            (305, 5, 0),
            (306, 6, 1),
            (307, 7, 1),
        ];
        assert_eq!(select_tail_cpu_sets_for_mask(&ecores_middle, 0b1111_1111), vec![304, 305]);

        // Homogeneous CPU with sparse affinity mask selects the trailing 2 allowed CPUs.
        let uniform = [
            (10, 0, 0),
            (11, 1, 0),
            (12, 2, 0),
            (13, 3, 0),
            (14, 4, 0),
            (15, 5, 0),
            (16, 6, 0),
            (17, 7, 0),
        ];
        assert_eq!(select_tail_cpu_sets_for_mask(&uniform, 0b1010_0101), vec![15, 17]);
        assert_eq!(select_tail_cpu_sets_for_mask(&uniform, 0b101), vec![10, 12]);
        // Zero mask falls back to unfiltered entries.
        assert_eq!(select_tail_cpu_sets_for_mask(&ecores_first, 0), vec![258, 259]);
        // Out-of-range logical index (>= usize::BITS) does not panic on shift.
        let high = [(999, u8::MAX, 0), (100, 0, 0), (101, 1, 0)];
        assert_eq!(select_tail_cpu_sets_for_mask(&high, 0b11), vec![100, 101]);
    }

    #[test]
    fn pick_tail_cpu_sets_prefers_lowest_efficiency_tail() {
        // Hybrid CPU: 4 P-cores (eff=1) + 4 E-cores (eff=0)
        let hybrid = [
            (256, 0, 1),
            (257, 1, 1),
            (258, 2, 1),
            (259, 3, 1),
            (260, 4, 0),
            (261, 5, 0),
            (262, 6, 0),
            (263, 7, 0),
        ];
        assert_eq!(pick_tail_cpu_sets(&hybrid), vec![262, 263]);

        // Homogeneous CPU (e.g. Ryzen 8-core / 16-thread, eff=0)
        let uniform = [(10, 0, 0), (11, 1, 0), (12, 2, 0), (13, 3, 0), (14, 4, 0), (15, 5, 0)];
        assert_eq!(pick_tail_cpu_sets(&uniform), vec![14, 15]);
    }
}
