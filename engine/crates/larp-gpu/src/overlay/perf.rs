//! The `LivingPrism` performance HUD in a corner of the output: four modes —
//! `Off`, `FpsOnly`, `Compact`, and `Detailed` — controlled live from Settings
//! -> Display (`Performance Overlay`, `When::Now`) or `LARP_PERF_OVERLAY`
//! (`off`, `fps`/`mini`/`small`, `compact`/`1`, `detailed`/`medium`/`2`).
//!
//! `F9` hotkey toggling is disabled by default (`LARP_F9_KEY=1` opt-in only).
//! When `Off`, a present reads one atomic and returns immediately (`0.000 ms`,
//! zero locks, zero syscalls). All three active modes render off-thread at 4 Hz
//! via [`super::painted`] onto hardware alpha-blended D3D12 overlays.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[path = "gpu_load.rs"]
mod gpu_load;

/// The performance HUD's display mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Off = 0,
    FpsOnly = 1,
    Compact = 2,
    Detailed = 3,
}

impl Size {
    pub fn of(n: u32) -> Size {
        match n % 4 {
            1 => Size::FpsOnly,
            2 => Size::Compact,
            3 => Size::Detailed,
            _ => Size::Off,
        }
    }

    pub fn parse(raw: &str) -> Size {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "false" | "none" => Size::Off,
            "fps" | "mini" | "small" => Size::FpsOnly,
            "compact" | "1" => Size::Compact,
            "detailed" | "medium" | "2" | "3" | "full" | "large" => Size::Detailed,
            _ => Size::Detailed,
        }
    }
}

/// Whether `F9` hotkey cycling is enabled (`LARP_F9_KEY=1` opt-in only, default `false`).
fn parse_f9_hotkey(raw: Option<&str>) -> bool {
    match raw.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) => matches!(v.as_str(), "1" | "on" | "true" | "yes"),
        None => false,
    }
}

pub fn f9_hotkey_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| parse_f9_hotkey(std::env::var("LARP_F9_KEY").ok().as_deref()))
}

/// Cycles so far (the mode is this modulo 4, [`Size::of`]), with the environment's
/// start mode; [`UNREAD`] until the environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let start = Size::parse(&std::env::var("LARP_PERF_OVERLAY").unwrap_or_default());
    let _ = TOGGLES.compare_exchange(UNREAD, start as u32, Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// The panel's mode now.
pub fn size() -> Size {
    Size::of(toggles())
}

/// Sessions of the panel so far: increments each time it re-opens after `Off`.
pub(super) fn session() -> u32 {
    toggles() / 4
}

/// Whether F9 is held, as last seen.
static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// F9 seen held or not (by the title's input or by [`poll_key`]): only active
/// when `LARP_F9_KEY=1` is explicitly enabled.
pub fn key(held: bool) {
    if !f9_hotkey_enabled() {
        return;
    }
    if HELD.swap(held, Ordering::AcqRel) != held && held {
        toggle();
    }
}

/// F9 read while the game's window has the focus, at most every [`POLL_EVERY_MS`].
/// Immediate no-op (`0` syscalls) when `LARP_F9_KEY` is disabled (default).
fn poll_key() {
    if !f9_hotkey_enabled() {
        return;
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && now - last < POLL_EVERY_MS {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window and the key's state.
    let ours = unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid() && GetWindowThreadProcessId(window, Some(&mut pid)) != 0 && pid == std::process::id()
    };
    if ours {
        // SAFETY: as above.
        key(unsafe { GetAsyncKeyState(0x78) } as u16 & 0x8000 != 0);
    }
}

/// The time between two readings of F9 by [`poll_key`].
const POLL_EVERY_MS: u64 = 50;

/// Advances to the next mode: Off -> FpsOnly -> Compact -> Detailed -> Off.
pub fn toggle() {
    toggles();
    let now = Size::of(TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1));
    sync_gpu_load(now);
    super::painted::sized(now);
}

/// Switches the HUD to `size` immediately (`When::Now`, from Settings -> Display).
pub fn set_size(size: Size) {
    let t = toggles();
    let ahead = (size as u32 + 4 - t % 4) % 4;
    if ahead == 0 {
        return;
    }
    TOGGLES.store(t + ahead, Ordering::Release);
    sync_gpu_load(size);
    super::painted::sized(size);
}

/// Starts or parks the lazy 500 ms Windows PDH GPU-load sampler so it incurs
/// zero background overhead when the HUD is `Off`, `FpsOnly`, or `LARP_PANEL_READINGS=0`.
pub(super) fn sync_gpu_load(mode: Size) {
    gpu_load::set_active(
        matches!(mode, Size::Compact | Size::Detailed) && !panel_readings_off(),
    );
}

/// Frame generation now: frames shown for each of the title's (0: off), its name, whether it is
/// AMD's (one added to each), and whether Streamline or AMD's swap chain presents the generated
/// frames (our presents then count only the title's).
pub(super) fn generation() -> (u32, &'static str, bool, bool) {
    if crate::slfg::live() {
        let n = crate::slfg::shown_per_frame();
        return if n > 1 { (n, "DLSS", false, true) } else { (0, "", false, true) };
    }
    match crate::dlssfg::running() {
        Some(g) => (
            crate::dlssfg::generated_each() + 1,
            g.name(),
            matches!(g, crate::dlssfg::Generator::Fsr | crate::dlssfg::Generator::Ditto),
            // AMD's swap chain (`LARP_FSR_FG_PROXY`) presents the generated frames itself, as
            // Streamline does.
            matches!(g, crate::dlssfg::Generator::Fsr) && crate::dlssfg::amd_presents_generated(),
        ),
        None => (0, "", false, false),
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent (NaN too while it is not
/// known), and the megabytes of title memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(busy_percent: Option<f64>, copied_mb: f64) {
    BUSY.store(
        (busy_percent.unwrap_or(f64::NAN) as f32).to_bits(),
        Ordering::Relaxed,
    );
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

/// `LARP_PANEL_READINGS=0`: disables VRAM/RAM system queries inside the perf HUD
/// painter (shows those metrics empty so users can measure zero-syscall HUD overhead).
pub(crate) fn panel_readings_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var("LARP_PANEL_READINGS").is_ok_and(|v| v.trim() == "0"))
}

/// The card's memory groups for the perf HUD (`Host::video_memory_groups`),
/// queried from DXGI at most once per second instead of every 250 ms repaint.
/// Returns `None` when [`panel_readings_off`] is active.
pub(crate) fn panel_vram() -> Option<[[u64; 4]; 2]> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    if panel_readings_off() {
        return None;
    }
    static LAST: Mutex<Option<(Instant, Option<[[u64; 4]; 2]>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, groups)) = *last
        && at.elapsed() < Duration::from_secs(1)
    {
        return groups;
    }
    let groups = crate::host::host().and_then(|h| h.video_memory_groups());
    *last = Some((Instant::now(), groups));
    groups
}

/// Last-second `(gpu_busy_pct, copy_mb)` read lock-free on the painter thread.
/// Prefers live zero-stall Windows PDH hardware GPU engine utilization when
/// primed, falling back seamlessly to `host`'s submission-queue meter (`BUSY`).
pub(super) fn last_second() -> (Option<u32>, f32) {
    let busy = f32::from_bits(BUSY.load(Ordering::Relaxed));
    let copied = f32::from_bits(COPIED.load(Ordering::Relaxed));
    let gpu = gpu_load::latest()
        .or_else(|| (!busy.is_nan()).then(|| busy.clamp(0.0, 100.0).round() as u32));
    let copy_mb = if copied.is_nan() { 0.0 } else { copied.max(0.0) };
    (gpu, copy_mb)
}

/// Called once per title frame at present. When `Off`, reads one atomic and
/// returns immediately (`0.000 ms`, zero locks, zero syscalls).
pub(crate) fn frame() {
    poll_key();
    let mode = Size::of(toggles());
    if mode == Size::Off {
        return;
    }
    super::painted::frame(PRESENTS.load(Ordering::Relaxed), mode);
}

/// Frame times (ms) for the 1% low, 0.1% low, and longest frame.
pub(super) fn frame_lows(times: impl ExactSizeIterator<Item = f32>) -> Option<[f32; 3]> {
    let count = times.len();
    if count < 100 {
        return None;
    }
    let mut samples: Vec<_> = times.collect();
    let one = count.div_ceil(100);
    let tenth = count.div_ceil(1000);
    let descending = |a: &f32, b: &f32| b.total_cmp(a);
    samples.select_nth_unstable_by(one - 1, descending);
    let tail = &mut samples[..one];
    tail.sort_unstable_by(descending);
    Some([tail.iter().sum::<f32>() / one as f32, tail[..tenth].iter().sum::<f32>() / tenth as f32, tail[0]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_lows_match_the_sorted_tail_across_cutoffs_and_ties() {
        for n in [0usize, 99, 100, 101, 200, 999, 1000, 1001, 3600] {
            let mut times: Vec<_> = (0..n).map(|i| (i * 37 % 53 + 5) as f32).collect();
            let got = frame_lows(times.iter().copied());
            if n < 100 {
                assert_eq!(got, None);
                continue;
            }
            times.sort_by(|a, b| b.total_cmp(a));
            let mean = |k: usize| times[..k].iter().sum::<f32>() / k as f32;
            assert_eq!(got, Some([mean(n.div_ceil(100)), mean(n.div_ceil(1000)), times[0]]));
        }
    }

    #[test]
    fn size_modes_parse_and_cycle_modulo_four_with_f9_disabled_by_default() {
        assert_eq!(Size::of(0), Size::Off);
        assert_eq!(Size::of(1), Size::FpsOnly);
        assert_eq!(Size::of(2), Size::Compact);
        assert_eq!(Size::of(3), Size::Detailed);
        assert_eq!(Size::of(4), Size::Off);

        assert_eq!(Size::parse(""), Size::Off);
        assert_eq!(Size::parse("0"), Size::Off);
        assert_eq!(Size::parse("off"), Size::Off);
        assert_eq!(Size::parse("fps"), Size::FpsOnly);
        assert_eq!(Size::parse("mini"), Size::FpsOnly);
        assert_eq!(Size::parse("small"), Size::FpsOnly);
        assert_eq!(Size::parse("compact"), Size::Compact);
        assert_eq!(Size::parse("1"), Size::Compact);
        assert_eq!(Size::parse("detailed"), Size::Detailed);
        assert_eq!(Size::parse("medium"), Size::Detailed);
        assert_eq!(Size::parse("2"), Size::Detailed);

        assert!(!parse_f9_hotkey(None));
        assert!(!parse_f9_hotkey(Some("")));
        assert!(!parse_f9_hotkey(Some("0")));
        assert!(!parse_f9_hotkey(Some("off")));
        assert!(parse_f9_hotkey(Some("1")));
        assert!(parse_f9_hotkey(Some("true")));
    }
}
