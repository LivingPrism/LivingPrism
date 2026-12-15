//! Process-wide state the implementations need.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

static MAIN_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

/// Records where the title's main image is mapped. The title expects
/// `GetModuleHandle(NULL)` and friends to return this, not our own exe.
pub fn set_main_image(base: usize) {
    MAIN_IMAGE_BASE.store(base, Ordering::Release);
}

pub fn main_image() -> Option<usize> {
    match MAIN_IMAGE_BASE.load(Ordering::Acquire) {
        0 => None,
        base => Some(base),
    }
}

/// The `SizeOfImage` of the image mapped at `base`.
pub(crate) fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

/// Original file of each title image we mapped, by base address.
static IMAGE_PATHS: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::new());

/// Records the file a title image was mapped from: the title asks for its
/// own path (`GetModuleFileName`) to find its data, and must not get our
/// cache copy.
pub fn set_image_path(base: usize, path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths.retain(|(b, _)| *b != base);
    paths.push((base, path));
}

/// Forgets a title image that was unmapped again.
pub fn forget_image(base: usize) {
    let mut paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths.retain(|(b, _)| *b != base);
}

pub fn image_path(base: usize) -> Option<PathBuf> {
    let paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths
        .iter()
        .find(|(b, _)| *b == base)
        .map(|(_, p)| p.clone())
}

/// The title image whose original file is called `file` (any case).
pub fn image_named(file: &str) -> Option<usize> {
    let paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths
        .iter()
        .find(|(_, p)| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(file)))
        .map(|(b, _)| *b)
}

/// Maps a title DLL the title loads itself (`LoadLibrary`) and returns its
/// base; `Ok(None)` if `file` is not one of the title's DLLs.
pub type TitleDllLoader = Box<dyn Fn(&str) -> Result<Option<usize>, String> + Send + Sync>;

static TITLE_DLL_LOADER: std::sync::OnceLock<TitleDllLoader> = std::sync::OnceLock::new();

/// Set once, by whoever mapped the title (it knows the folders and the
/// resolver); later calls are ignored.
pub fn set_title_dll_loader(loader: TitleDllLoader) {
    let _ = TITLE_DLL_LOADER.set(loader);
}

pub fn load_title_dll(file: &str) -> Result<Option<usize>, String> {
    TITLE_DLL_LOADER.get().map_or(Ok(None), |load| load(file))
}

/// What the title's manifest (`MicrosoftGame.config` beside its executable)
/// says about it, and where its persistent local storage lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Title {
    pub id: u32,
    /// The store's product id (empty if the manifest has none).
    pub store_id: String,
    /// Persistent local storage: our folder for it and the title's quota.
    /// Game saves live beside it ([`Title::saves`]).
    pub storage: PathBuf,
    pub storage_bytes: u64,
}

impl Title {
    /// Id, store id and storage quota from the manifest (zero or empty
    /// where it has none); the storage folder is left for the caller.
    pub fn from_manifest(text: &str) -> Title {
        let elements = elements(text);
        let get = |path: &str| {
            elements
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, text)| text.as_str())
        };
        let id = get("Game/TitleId").and_then(|v| u32::from_str_radix(v, 16).ok());
        let storage_mb = get("Game/PersistentLocalStorage/SizeMB").and_then(|v| v.parse().ok());
        Title {
            id: id.unwrap_or(0),
            store_id: get("Game/StoreId").unwrap_or_default().to_owned(),
            storage: PathBuf::new(),
            storage_bytes: storage_mb.unwrap_or(0) << 20,
        }
    }

    /// Where game saves live: next to persistent local storage, under the
    /// data directory, never the cache.
    pub fn saves(&self) -> PathBuf {
        self.storage.with_file_name("saves")
    }

    /// The layer's settings file for the title (`crate::settings`): beside
    /// the saves.
    pub fn settings_file(&self) -> PathBuf {
        self.storage.with_file_name("settings.ini")
    }
}

/// Each element of an XML text as its path from the root (`Game/TitleId`)
/// and its trimmed text up to the first child, the predefined entities
/// decoded; comments, CDATA sections, declarations and attributes are
/// skipped.
fn elements(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut path: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let end = if rest.starts_with("<!--") {
            rest.find("-->").map(|e| e + 3)
        } else if rest.starts_with("<![CDATA[") {
            rest.find("]]>").map(|e| e + 3)
        } else {
            rest.find('>').map(|e| e + 1)
        };
        let Some(end) = end else { break };
        let tag = &rest[1..end - 1];
        rest = &rest[end..];
        if tag.starts_with(['!', '?']) {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            if let Some(at) = path.iter().rposition(|n| *n == name.trim()) {
                path.truncate(at);
            }
            continue;
        }
        let closed = tag.ends_with('/');
        let name = tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        path.push(name);
        let body = rest[..rest.find('<').unwrap_or(rest.len())].trim();
        let body = [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&apos;", "'"), ("&amp;", "&")]
            .iter()
            .fold(body.to_owned(), |b, (entity, c)| b.replace(entity, c));
        out.push((path.join("/"), body));
        if closed {
            path.pop();
        }
    }
    out
}

static TITLE: Mutex<Option<Title>> = Mutex::new(None);

pub fn set_title(title: Title) {
    *TITLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(title);
}

/// The running title; the default (id 0, no storage) until set.
pub fn title() -> Title {
    TITLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Applies Windows 11 EcoQoS execution-speed and timer-resolution opt-out masks.
/// If the combined update is rejected (e.g. older Windows builds that reject
/// `IGNORE_TIMER_RESOLUTION`), each opt-out is applied independently so the
/// 1 ms mixer timer opt-out is never dropped silently.
fn configure_throttling(setting: Option<&str>, mut apply: impl FnMut(u32) -> bool) {
    use windows_sys::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED as SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION as TIMER,
    };
    if setting.map(str::trim) == Some("0") {
        apply(TIMER);
    } else if !apply(SPEED | TIMER) {
        // If the combined update is rejected, apply each opt-out independently
        // so the 1 ms mixer timer opt-out is never dropped silently.
        apply(SPEED);
        apply(TIMER);
    }
}

const MIN_TIMER_RES_US: u32 = 100;
const MAX_TIMER_RES_US: u32 = 15_625;

/// Parses `LARP_TIMER_RES_US` into 100-nanosecond units for `NtSetTimerResolution`.
/// Default is `None` (disabled, keeping `timeBeginPeriod(1)` + EcoQoS opt-out);
/// opt-in via a positive microsecond value (e.g. `LARP_TIMER_RES_US=500`).
fn parse_timer_res_100ns(raw: Option<&str>) -> Option<u32> {
    let trimmed = raw.map(str::trim).filter(|v| !v.is_empty())?;
    if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no")
    {
        return None;
    }
    match trimmed.parse::<u32>() {
        Ok(0) => None,
        Ok(us) => Some(us.clamp(MIN_TIMER_RES_US, MAX_TIMER_RES_US) * 10),
        Err(_) => None,
    }
}

/// Parses `LARP_PROCESS_PRIORITY`: defaults to `false` (normal priority class);
/// `above_normal`/`above`/`1`/`on`/`true`/`yes` opts in to `ABOVE_NORMAL_PRIORITY_CLASS`.
fn wants_above_normal_priority(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v.eq_ignore_ascii_case("above_normal")
            || v.eq_ignore_ascii_case("above")
            || v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// Dynamically resolves `ntdll.dll!NtSetTimerResolution` and requests `desired_100ns`
/// (in 100-nanosecond units). Returns `Some((status, current_100ns))` if invoked.
fn request_nt_timer_resolution(desired_100ns: u32) -> Option<(i32, u32)> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    type NtSetTimerResolutionFn = unsafe extern "system" fn(u32, u8, *mut u32) -> i32;
    let ntdll_name: [u16; 10] = [
        b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16, b'.' as u16,
        b'd' as u16, b'l' as u16, b'l' as u16, 0,
    ];
    // SAFETY: `ntdll.dll` is permanently loaded in every Windows process; symbol
    // matches `NTSTATUS NTAPI NtSetTimerResolution(ULONG, BOOLEAN, PULONG)`.
    unsafe {
        let module = GetModuleHandleW(ntdll_name.as_ptr());
        if module.is_null() {
            return None;
        }
        let proc = GetProcAddress(module, c"NtSetTimerResolution".as_ptr().cast())?;
        let set_res: NtSetTimerResolutionFn = std::mem::transmute(proc);
        let mut current = 0u32;
        let status = set_res(desired_100ns, 1, &raw mut current);
        Some((status, current))
    }
}

/// Gives the process the console's 1 ms timers (`timeBeginPeriod(1)`) and opts
/// out of Windows 11 EcoQoS CPU execution-speed throttling. Opt-in
/// `LARP_TIMER_RES_US=500` requests sub-millisecond `NtSetTimerResolution`, and
/// opt-in `LARP_PROCESS_PRIORITY=above_normal` elevates process priority class.
/// Titles pace themselves with short waits (the title's audio mixer sleeps about
/// 4 ms per 5.3 ms block) and cannot tune the timer on the console; a desktop
/// process waits in 15.6 ms ticks unless it asks for finer ones, and Windows 11
/// drops both timer resolution and CPU speed while the window is unfocused or
/// occluded unless the process opts out. Process-wide, for the whole run.
pub fn use_console_timers() {
    use windows_sys::Win32::Media::timeBeginPeriod;
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetPriorityClass,
        SetProcessInformation,
    };
    configure_throttling(None, |mask| {
        let keep = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: mask,
            StateMask: 0,
        };
        // SAFETY: plain process settings; `keep` outlives the call.
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const keep).cast(),
                size_of_val(&keep) as u32,
            ) != 0
        }
    });
    // Always keep `timeBeginPeriod(1)` active as the baseline/fallback.
    // SAFETY: process-wide timer resolution request.
    unsafe {
        timeBeginPeriod(1);
    }
    let raw_timer = std::env::var("LARP_TIMER_RES_US").ok();
    if let Some(desired_100ns) = parse_timer_res_100ns(raw_timer.as_deref()) {
        match request_nt_timer_resolution(desired_100ns) {
            Some((0, current_100ns)) => {
                tracing::info!(
                    desired_us = desired_100ns / 10,
                    current_us = current_100ns / 10,
                    "timers: NtSetTimerResolution active (LARP_TIMER_RES_US)"
                );
            }
            Some((status, current_100ns)) => {
                tracing::debug!(
                    status,
                    desired_us = desired_100ns / 10,
                    current_us = current_100ns / 10,
                    "timers: NtSetTimerResolution returned non-zero status; keeping timeBeginPeriod(1)"
                );
            }
            None => {
                tracing::debug!("timers: NtSetTimerResolution unavailable; keeping timeBeginPeriod(1)");
            }
        }
    } else {
        tracing::info!("timers: keeping timeBeginPeriod(1) (LARP_TIMER_RES_US=500 opts in to NtSetTimerResolution)");
    }

    let raw_prio = std::env::var("LARP_PROCESS_PRIORITY").ok();
    if wants_above_normal_priority(raw_prio.as_deref()) {
        // SAFETY: plain process priority update on the current process pseudo-handle.
        let ok = unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) != 0 };
        tracing::info!(
            ok,
            "process priority: ABOVE_NORMAL_PRIORITY_CLASS requested (LARP_PROCESS_PRIORITY)"
        );
    } else {
        tracing::info!("process priority: normal (LARP_PROCESS_PRIORITY=above_normal opts in)");
    }
}

#[cfg(test)]
mod throttling_tests {
    use super::{configure_throttling, parse_timer_res_100ns, wants_above_normal_priority};
    use windows_sys::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED as SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION as TIMER,
    };

    #[test]
    fn ecoqos_opt_out_preserves_timers_and_handles_older_windows() {
        let masks = |setting: Option<&str>, combined_ok: bool| {
            let mut calls = Vec::new();
            configure_throttling(setting, |mask| {
                calls.push(mask);
                if mask == (SPEED | TIMER) {
                    combined_ok
                } else {
                    true
                }
            });
            calls
        };
        assert_eq!(masks(None, true), [SPEED | TIMER]);
        assert_eq!(masks(Some("1"), false), [SPEED | TIMER, SPEED, TIMER]);
        assert_eq!(masks(Some(" 0 "), true), [TIMER]);
        assert_eq!(masks(Some("0"), false), [TIMER]);
    }

    #[test]
    fn timer_resolution_and_process_priority_parsers_have_safe_defaults_and_opt_ins() {
        assert_eq!(parse_timer_res_100ns(None), None);
        assert_eq!(parse_timer_res_100ns(Some("")), None);
        assert_eq!(parse_timer_res_100ns(Some("bogus")), None);
        assert_eq!(parse_timer_res_100ns(Some("500")), Some(5_000));
        assert_eq!(parse_timer_res_100ns(Some(" 1000 ")), Some(10_000));
        assert_eq!(parse_timer_res_100ns(Some("50")), Some(1_000)); // clamped to 100 us
        assert_eq!(parse_timer_res_100ns(Some("50000")), Some(156_250)); // clamped to 15625 us
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert_eq!(parse_timer_res_100ns(Some(off)), None, "{off:?}");
        }

        assert!(!wants_above_normal_priority(None));
        assert!(!wants_above_normal_priority(Some("")));
        for on in ["above_normal", "ABOVE_NORMAL", "above", "1", "on", "true", "yes"] {
            assert!(wants_above_normal_priority(Some(on)), "{on:?}");
        }
        for off in ["normal", "NORMAL", " normal ", "0", "off", "false", "no", "bogus"] {
            assert!(!wants_above_normal_priority(Some(off)), "{off:?}");
        }
    }
}
