//! Zero-stall Windows PDH GPU engine utilization sampler (`\GPU Engine(*)\Utilization Percentage`).
//!
//! Ported from Kelvaroq (`kelvaroq-gpu/src/overlay/panel/system/gpu_load.rs` &
//! `pdh.rs`, GPL-3.0-or-later) with dynamic `pdh.dll` loading from System32 so
//! there is zero static link dependency (graceful fallback on Wine/Proton or
//! stripped Windows).
//!
//! Runs lazily on a 500 ms background thread (`larp-gpu-load`) ONLY while the
//! LivingPrism `Compact` or `Detailed` performance HUD is active (parks with
//! zero overhead when the HUD is `Off` or `FpsOnly`). Zero GPU queue impact;
//! works uniformly on AMD, NVIDIA, and Intel GPUs.
//!
//! Default ON; set `LARP_GPU_LOAD_WINDOWS=0` or `off` to disable.

use std::collections::HashMap;
use std::ffi::CStr;
use std::mem::size_of_val;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_A as Item,
    PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
};
use windows_sys::core::w;

/// Sentinel value in [`LATEST`] meaning no fresh PDH reading is available yet.
const NONE: u32 = u32::MAX;
/// Background PDH polling interval while `Compact` or `Detailed` HUD is shown.
const PERIOD: Duration = Duration::from_millis(500);
/// Backoff after a failed PDH query open/collect before retrying.
const RETRY_DELAY: Duration = Duration::from_secs(5);

static ENABLED: LazyLock<bool> =
    LazyLock::new(|| requested(std::env::var("LARP_GPU_LOAD_WINDOWS").ok().as_deref()));

static WANTED: AtomicBool = AtomicBool::new(false);
static LATEST: AtomicU32 = AtomicU32::new(NONE);
static PARKED: Mutex<bool> = Mutex::new(false);
static WAKE: Condvar = Condvar::new();
static START: Once = Once::new();

fn requested(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Enables or parks the lazy 500 ms PDH GPU-load sampler.
/// Fast-paths on a single relaxed atomic load when the state has not changed,
/// and never spawns the background thread while the HUD remains off.
pub(super) fn set_active(active: bool) {
    let active = active && *ENABLED;
    if WANTED.load(Ordering::Relaxed) == active {
        return;
    }
    let mut changed = PARKED.lock().unwrap_or_else(|e| e.into_inner());
    if WANTED.load(Ordering::Relaxed) == active {
        return;
    }
    WANTED.store(active, Ordering::Release);
    *changed = true;
    if !active {
        LATEST.store(NONE, Ordering::Relaxed);
        WAKE.notify_all();
        return;
    }
    START.call_once(|| {
        let started = std::thread::Builder::new()
            .name("larp-gpu-load".into())
            .spawn(run);
        if let Err(error) = started {
            tracing::warn!(%error, "perf overlay: could not start PDH GPU load thread");
        }
    });
    WAKE.notify_all();
}

/// Latest hardware GPU utilization percentage (`1..=100`), read lock-free.
pub(super) fn latest() -> Option<u32> {
    match LATEST.load(Ordering::Relaxed) {
        NONE => None,
        v => Some(v.min(100)),
    }
}

fn run() {
    let mut meter = Meter::default();
    let mut adapter_resolved = false;
    loop {
        {
            let mut changed = PARKED.lock().unwrap_or_else(|e| e.into_inner());
            let slept = !WANTED.load(Ordering::Acquire);
            while !WANTED.load(Ordering::Acquire) {
                changed = WAKE.wait(changed).unwrap_or_else(|e| e.into_inner());
            }
            if std::mem::take(&mut *changed) || slept {
                meter.pause();
            }
        }
        if !adapter_resolved
            && let Some(host) = crate::host::host_if_initialized()
        {
            adapter_resolved = true;
            if let Some(desc) = adapter_desc(host) {
                meter = Meter::new(&desc);
            }
        }
        let was_primed = meter.primed;
        match meter.sample() {
            Some(busy) if WANTED.load(Ordering::Acquire) => {
                LATEST.store(busy.min(100), Ordering::Relaxed);
            }
            None if was_primed => {
                LATEST.store(NONE, Ordering::Relaxed);
            }
            _ => {}
        }
        let changed = PARKED.lock().unwrap_or_else(|e| e.into_inner());
        let _ = WAKE
            .wait_timeout_while(changed, PERIOD, |c| !*c && WANTED.load(Ordering::Acquire))
            .unwrap_or_else(|e| e.into_inner());
    }
}

fn adapter_desc(host: &crate::host::Host) -> Option<DXGI_ADAPTER_DESC1> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
    };
    // SAFETY: plain DXGI queries against the already-initialized host device's LUID.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).ok()?;
        adapter.GetDesc1().ok()
    }
}

#[derive(Default)]
struct Meter {
    adapter: Option<LUID>,
    query: Option<PdhQuery>,
    retry: Option<Instant>,
    primed: bool,
    unavailable: bool,
}

impl Meter {
    fn new(desc: &DXGI_ADAPTER_DESC1) -> Self {
        let hardware = desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0;
        Self {
            adapter: (hardware && *ENABLED).then_some(desc.AdapterLuid),
            ..Self::default()
        }
    }

    fn pause(&mut self) {
        self.primed = false;
    }

    fn sample(&mut self) -> Option<u32> {
        let primed = std::mem::take(&mut self.primed);
        let adapter = self.adapter?;
        if self.unavailable || self.retry.is_some_and(|at| Instant::now() < at) {
            return None;
        }
        let Some(api) = pdh_api() else {
            self.unavailable = true;
            return None;
        };
        if self.query.is_none() {
            self.query = PdhQuery::open(api, c"\\GPU Engine(*)\\Utilization Percentage");
        }
        let Some(query) = self.query.as_mut().filter(|q| q.collect()) else {
            self.query = None;
            self.retry = (!primed).then(|| Instant::now() + RETRY_DELAY);
            return None;
        };
        self.retry = None;
        self.primed = true;
        if !primed {
            return None;
        }
        busiest(adapter, query.readings()?)
    }
}

fn busiest<'a>(adapter: LUID, readings: impl Iterator<Item = (&'a str, f64)>) -> Option<u32> {
    let mut totals = HashMap::new();
    for (name, percent) in readings {
        if percent.is_finite()
            && percent >= 0.0
            && let Some(key) = engine(name, adapter)
        {
            *totals.entry(key).or_insert(0.0) += percent;
        }
    }
    let max = totals.into_values().reduce(f64::max)?;
    if max < 1.0 {
        return None;
    }
    Some(max.min(100.0).round() as u32)
}

fn engine(name: &str, adapter: LUID) -> Option<(u32, u32)> {
    let (pid, rest) = name.strip_prefix("pid_")?.split_once("_luid_")?;
    pid.parse::<u32>().ok()?;
    let (high, rest) = rest.split_once('_')?;
    let (low, rest) = rest.split_once("_phys_")?;
    let hex = |part: &str| u32::from_str_radix(part.strip_prefix("0x")?, 16).ok();
    if hex(high)? != adapter.HighPart as u32 || hex(low)? != adapter.LowPart {
        return None;
    }
    let (physical, rest) = rest.split_once("_eng_")?;
    let (index, engtype) = rest.split_once("_engtype_")?;
    let is_3d_or_compute = engtype
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("3d"))
        || engtype
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("compute"));
    if !is_3d_or_compute {
        return None;
    }
    Some((physical.parse().ok()?, index.parse().ok()?))
}

type OpenQueryFn = unsafe extern "system" fn(*const u8, usize, *mut PDH_HQUERY) -> u32;
type AddEnglishCounterFn =
    unsafe extern "system" fn(PDH_HQUERY, *const u8, usize, *mut PDH_HCOUNTER) -> u32;
type CollectQueryDataFn = unsafe extern "system" fn(PDH_HQUERY) -> u32;
type GetFormattedCounterArrayFn =
    unsafe extern "system" fn(PDH_HCOUNTER, u32, *mut u32, *mut u32, *mut Item) -> u32;
type CloseQueryFn = unsafe extern "system" fn(PDH_HQUERY) -> u32;

#[derive(Clone, Copy)]
struct PdhApi {
    open_query: OpenQueryFn,
    add_english_counter: AddEnglishCounterFn,
    collect_query_data: CollectQueryDataFn,
    get_formatted_counter_array: GetFormattedCounterArrayFn,
    close_query: CloseQueryFn,
}

fn pdh_api() -> Option<&'static PdhApi> {
    static API: OnceLock<Option<PdhApi>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: loads `pdh.dll` exclusively from System32 and resolves standard
        // PDH Win32 exports; handle intentionally lives for process duration.
        unsafe {
            let module = LoadLibraryExW(w!("pdh.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                tracing::debug!("perf overlay: pdh.dll unavailable; GPU load % uses host fallback");
                return None;
            }
            let sym = |name: &CStr| -> Option<usize> {
                GetProcAddress(module, name.as_ptr().cast()).map(|f| f as *const () as usize)
            };
            Some(PdhApi {
                open_query: std::mem::transmute::<usize, OpenQueryFn>(sym(c"PdhOpenQueryA")?),
                add_english_counter: std::mem::transmute::<usize, AddEnglishCounterFn>(sym(
                    c"PdhAddEnglishCounterA",
                )?),
                collect_query_data: std::mem::transmute::<usize, CollectQueryDataFn>(sym(
                    c"PdhCollectQueryData",
                )?),
                get_formatted_counter_array: std::mem::transmute::<
                    usize,
                    GetFormattedCounterArrayFn,
                >(sym(c"PdhGetFormattedCounterArrayA")?),
                close_query: std::mem::transmute::<usize, CloseQueryFn>(sym(c"PdhCloseQuery")?),
            })
        }
    })
    .as_ref()
}

struct PdhQuery {
    api: &'static PdhApi,
    handle: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    buffer: Vec<u64>,
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was opened by `PdhOpenQueryA` and is closed once.
        unsafe { (self.api.close_query)(self.handle) };
    }
}

impl PdhQuery {
    fn open(api: &'static PdhApi, path: &CStr) -> Option<Self> {
        let mut handle = null_mut();
        // SAFETY: opens a real-time PDH query into `handle`.
        if unsafe { (api.open_query)(null(), 0, &mut handle) } != 0 {
            return None;
        }
        let mut query = Self {
            api,
            handle,
            counter: null_mut(),
            buffer: Vec::new(),
        };
        // SAFETY: `handle` is live and `path` is NUL-terminated ASCII.
        let status = unsafe {
            (api.add_english_counter)(handle, path.as_ptr().cast(), 0, &mut query.counter)
        };
        (status == 0).then_some(query)
    }

    fn collect(&self) -> bool {
        // SAFETY: `self.handle` is a live PDH query handle.
        unsafe { (self.api.collect_query_data)(self.handle) == 0 }
    }

    fn readings(&mut self) -> Option<impl Iterator<Item = (&str, f64)>> {
        let mut bytes = 0u32;
        let mut count = 0u32;
        // SAFETY: sizing call with null output buffer.
        let status = unsafe {
            (self.api.get_formatted_counter_array)(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                null_mut(),
            )
        };
        if status != PDH_MORE_DATA || bytes == 0 || bytes > 16 * 1024 * 1024 {
            return None;
        }
        let capacity = bytes as usize;
        self.buffer.resize(capacity.div_ceil(size_of::<u64>()), 0);
        let items = self.buffer.as_mut_ptr().cast::<Item>();
        // SAFETY: `items` points to `capacity` aligned bytes inside `self.buffer`.
        let status = unsafe {
            (self.api.get_formatted_counter_array)(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                items,
            )
        };
        let used = bytes as usize;
        let count = count as usize;
        if status != 0 || used > capacity || count > used / size_of::<Item>() {
            return None;
        }
        // SAFETY: PDH populated `count` items at `items` and NUL-terminated names
        // within `[items + size_of_val(rows), items + used)`.
        let rows = unsafe { std::slice::from_raw_parts(items, count) };
        let names = items.addr() + size_of_val(rows)..items.addr() + used;
        Some(rows.iter().filter_map(move |row| {
            if !matches!(
                row.FmtValue.CStatus,
                PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
            ) || !names.contains(&row.szName.addr())
            {
                return None;
            }
            // SAFETY: `row.szName` lies inside `names`, which is inside `self.buffer`.
            let tail =
                unsafe { std::slice::from_raw_parts(row.szName, names.end - row.szName.addr()) };
            let name = CStr::from_bytes_until_nul(tail).ok()?.to_str().ok()?;
            // SAFETY: `PDH_FMT_DOUBLE` was requested and status is VALID/NEW_DATA.
            Some((name, unsafe { row.FmtValue.Anonymous.doubleValue }))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_load_switch_defaults_on_and_honors_disable_values() {
        assert!(requested(None));
        assert!(requested(Some("")));
        assert!(requested(Some("1")));
        assert!(requested(Some("on")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!requested(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn engine_parser_filters_by_adapter_luid_and_busiest_sums_per_engine() {
        let adapter = LUID {
            LowPart: 0x0001_2A3B,
            HighPart: 0,
        };
        let other = LUID {
            LowPart: 0x0009_9999,
            HighPart: 0,
        };
        let samples = [
            // Same adapter, engine (0, 0) across two PIDs: sums to 73.6 -> 74%
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", 41.2),
            ("pid_5678_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", 32.4),
            // Same adapter, compute engine (0, 2): 91.4% (busiest!)
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_2_engtype_Compute", 91.4),
            // Same adapter, Copy/Video/Security/Timer engines: ignored even at high %
            ("pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_1_engtype_Copy", 98.0),
            ("pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_3_engtype_VideoDecode", 97.0),
            // Different adapter LUID: ignored even though 99%
            ("pid_1234_luid_0x00000000_0x00099999_phys_0_eng_0_engtype_3D", 99.0),
            // Non-finite / negative readings: ignored cleanly
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", f64::NAN),
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", -5.0),
            // Malformed instance name: ignored cleanly
            ("not_a_gpu_instance", 88.0),
        ];
        assert_eq!(busiest(adapter, samples.into_iter()), Some(91));
        assert_eq!(busiest(other, samples.into_iter()), Some(99));

        // Clamps sums exceeding 100% cleanly.
        let over = [
            ("pid_1_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", 65.0),
            ("pid_2_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", 55.0),
        ];
        assert_eq!(busiest(adapter, over.into_iter()), Some(100));

        // No matching adapter entries returns None.
        let unmatched = LUID {
            LowPart: 0xDEAD,
            HighPart: 1,
        };
        assert_eq!(busiest(unmatched, samples.into_iter()), None);
    }

    #[test]
    fn engine_filters_only_3d_and_compute_and_returns_none_when_inactive() {
        let adapter = LUID {
            LowPart: 0x0001_2A3B,
            HighPart: 0,
        };
        assert_eq!(
            engine("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", adapter),
            Some((0, 0))
        );
        assert_eq!(
            engine("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3d", adapter),
            Some((0, 0))
        );
        assert_eq!(
            engine("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_2_engtype_Compute 0", adapter),
            Some((0, 2))
        );
        for ignored in [
            "pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_1_engtype_Copy",
            "pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_1_engtype_copy",
            "pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_3_engtype_Timer",
            "pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_4_engtype_Security",
            "pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_5_engtype_VideoDecode",
        ] {
            assert_eq!(engine(ignored, adapter), None, "{ignored}");
        }

        // RX 9070 XT WDDM 3.2 PDH bug: 3D/Compute report 0% while System Copy reports 1.2%.
        // Must ignore Copy and return None (falling back to host meter) instead of GPU 0%/1%.
        let inactive_wddm = [
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", 0.0),
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_2_engtype_Compute 0", 0.0),
            ("pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_1_engtype_Copy", 1.2),
        ];
        assert_eq!(busiest(adapter, inactive_wddm.into_iter()), None);

        // Sub-1% 3D noise also returns None; >= 1.0% returns rounded 1..=100.
        let sub_one = [
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_0_engtype_3D", 0.99),
        ];
        assert_eq!(busiest(adapter, sub_one.into_iter()), None);

        let active_compute = [
            ("pid_1234_luid_0x00000000_0x00012A3B_phys_0_eng_2_engtype_Compute 0", 1.0),
            ("pid_4_luid_0x00000000_0x00012A3B_phys_0_eng_1_engtype_Copy", 45.0),
        ];
        assert_eq!(busiest(adapter, active_compute.into_iter()), Some(1));
    }

    #[test]
    fn software_adapter_is_excluded_from_pdh_metering() {
        let mut desc = DXGI_ADAPTER_DESC1 {
            AdapterLuid: LUID {
                LowPart: 0x1234,
                HighPart: 0,
            },
            Flags: DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
            ..Default::default()
        };
        assert!(Meter::new(&desc).adapter.is_none());

        desc.Flags = 0;
        assert_eq!(Meter::new(&desc).adapter, Some(desc.AdapterLuid));
    }
}
