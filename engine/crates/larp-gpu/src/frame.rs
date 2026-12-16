//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Fallback spin-wait margin before a frame-wait deadline (`1.5 ms`), absorbing
/// coarse `std::thread::sleep()` timer overshoot when high-resolution waitable
/// timers are unavailable (e.g. Wine or older Windows).
const SPIN_MARGIN: Duration = Duration::from_micros(1500);
/// Tighter spin-wait margin (`450 us`) when Windows' high-resolution waitable
/// timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) is available, cutting CPU
/// busy-spin overhead by ~70% while maintaining sub-20 us deadline precision.
const SPIN_MARGIN_HIRES: Duration = Duration::from_micros(450);

/// Splits a wait duration into `(coarse_sleep, spin_tail)` for `margin`: sleeps
/// up to `margin` before the deadline and spins the remaining tail.
fn sleep_spin_split_with(wait: Duration, margin: Duration) -> (Duration, Duration) {
    if wait.is_zero() {
        return (Duration::ZERO, Duration::ZERO);
    }
    if wait > margin {
        (wait - margin, margin)
    } else {
        (Duration::ZERO, wait)
    }
}

/// Thread-local reusable Windows high-resolution waitable timer handle
/// (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`), closed cleanly on thread exit.
#[cfg(windows)]
struct HighResTimer(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl HighResTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        // SAFETY: unnamed high-resolution synchronization timer owned by this wrapper.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if handle.is_null() { None } else { Some(Self(handle)) }
    }

    fn wait_100ns(&self, neg_100ns: i64) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{
            INFINITE, SetWaitableTimer, WaitForSingleObject,
        };
        // SAFETY: `self.0` is a valid timer handle owned exclusively by this thread-local.
        unsafe {
            if SetWaitableTimer(self.0, &raw const neg_100ns, 0, None, std::ptr::null(), 0) == 0 {
                return false;
            }
            WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0
        }
    }
}

#[cfg(windows)]
impl Drop for HighResTimer {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `CreateWaitableTimerExW` and is uniquely owned here.
        unsafe {
            let _ = windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
thread_local! {
    static HI_RES_TIMER: std::cell::OnceCell<Option<HighResTimer>> = const { std::cell::OnceCell::new() };
}

/// Sleeps for `duration` using Windows' high-resolution waitable timer
/// (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`). Returns `false` if unavailable
/// (e.g. Wine or older Windows) so callers can fall back to `std::thread::sleep`.
pub(crate) fn sleep_high_res(duration: Duration) -> bool {
    #[cfg(windows)]
    {
        let ticks = (duration.as_nanos() / 100).min(i64::MAX as u128) as i64;
        if ticks <= 0 {
            return true;
        }
        HI_RES_TIMER
            .try_with(|cell| {
                cell.get_or_init(HighResTimer::new)
                    .as_ref()
                    .is_some_and(|timer| timer.wait_100ns(-ticks))
            })
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = duration;
        false
    }
}

/// Hybrid high-resolution waitable timer + QPC spin tail wait for sub-20 us
/// pacing precision: uses [`SPIN_MARGIN_HIRES`] (`450 us`) when
/// [`sleep_high_res`] succeeds, falling back to `std::thread::sleep` with
/// [`SPIN_MARGIN`] (`1500 us`) only when high-res timers are unavailable.
pub(crate) fn sleep_then_spin(wait: Duration) {
    if wait.is_zero() {
        return;
    }
    let Some(deadline) = Instant::now().checked_add(wait) else {
        return;
    };
    let (hires_coarse, _) = sleep_spin_split_with(wait, SPIN_MARGIN_HIRES);
    if !hires_coarse.is_zero() && !sleep_high_res(hires_coarse) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (fallback_coarse, _) = sleep_spin_split_with(remaining, SPIN_MARGIN);
        if !fallback_coarse.is_zero() {
            std::thread::sleep(fallback_coarse);
        }
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

/// Unified even-pacing anchor shared across all blocking event kinds
/// (`ORIGIN`, `VBLANK`, `FLIP`) so they stay phase-locked instead of running
/// independent drifting clocks. Each event kind claims a generation at most
/// once within an interval so a title blocking on both `ORIGIN` and `FLIP` in
/// the same frame waits once per interval rather than twice.
#[derive(Clone, Copy, Debug)]
struct EvenAnchor {
    at: Instant,
    generation: u64,
    last_gen: [u64; 3],
}

impl EvenAnchor {
    #[inline]
    fn slot(kind: u32) -> usize {
        (kind as usize).min(2)
    }

    fn wait_duration(state: Option<Self>, kind: u32, interval: Duration, now: Instant) -> Duration {
        let Some(s) = state else {
            return Duration::ZERO;
        };
        let idx = Self::slot(kind);
        if s.last_gen[idx] < s.generation && now < s.at + interval {
            Duration::ZERO
        } else {
            even_wait_duration(Some(s.at), interval, now)
        }
    }

    fn advance(state: Option<Self>, kind: u32, interval: Duration, now: Instant) -> Self {
        let idx = Self::slot(kind);
        match state {
            None => {
                let mut last_gen = [0u64; 3];
                last_gen[idx] = 1;
                Self { at: now, generation: 1, last_gen }
            }
            Some(mut s) if s.last_gen[idx] < s.generation && now < s.at + interval => {
                s.last_gen[idx] = s.generation;
                s
            }
            Some(mut s) => {
                s.at = even_next_anchor(Some(s.at), interval, now);
                s.generation += 1;
                s.last_gen[idx] = s.generation;
                s
            }
        }
    }
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Unified anchor shared across `ORIGIN`, `VBLANK`, and `FLIP` for opt-in
/// even pacing ([`even_pacing`]).
static LAST_PACE: Mutex<Option<EvenAnchor>> = Mutex::new(None);
/// Anchor for the optional present-side precision FPS cap (`LARP_PRESENT_PACE_FPS`).
static LAST_PRESENT_PACE: Mutex<Option<Instant>> = Mutex::new(None);

/// Parses `LARP_EVEN_PACING` (default OFF so below-cap gameplay never loses
/// FPS via Jensen's inequality; `1`/`on`/`true`/`yes` opts in).
fn parse_even_pacing(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// `LARP_EVEN_PACING` (default OFF; opt-in via `LARP_EVEN_PACING=1`): when
/// enabled, blocking frame waits (both `FLIP` and `ORIGIN`) share a unified
/// pacing anchor so frames fire at least one interval apart without catch-up
/// bursts. Off by default so below-cap gameplay keeps maximum FPS.
fn even_pacing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_even_pacing(std::env::var("LARP_EVEN_PACING").ok().as_deref());
        tracing::info!(
            on,
            "frame pacing: {} (LARP_EVEN_PACING={})",
            if on {
                "even (opt-in: blocking waits space at least one interval apart on a unified anchor, never catching up with burst frames)"
            } else {
                "legacy grid (default: zero below-cap FPS loss; set LARP_EVEN_PACING=1 for even pacing)"
            },
            if on { "1" } else { "0" },
        );
        on
    })
}

/// Whether a wait with timeout `limit` against `interval` should use even pacing.
/// Applies to ALL blocking frame waits (`limit >= interval`) across both `ORIGIN`
/// and `FLIP`, while leaving short `ORIGIN` polls (`limit < interval`) untouched.
#[inline]
fn should_use_even_pacing(even_enabled: bool, limit: Duration, interval: Duration) -> bool {
    even_enabled && limit >= interval
}

/// Remaining wait for an even-paced event given previous anchor `prev`, target
/// `interval`, and `now`. Returns `Duration::ZERO` on the first event or when
/// already late.
#[inline]
fn even_wait_duration(prev: Option<Instant>, interval: Duration, now: Instant) -> Duration {
    prev.map_or(Duration::ZERO, |b| (b + interval).saturating_duration_since(now))
}

/// Next anchor instant after an even-paced wait finishes at `now`: stays locked
/// to `prev + interval` when within 2 ms (preventing cumulative timer drift),
/// or resets to `now` after a slow frame so the next frame gets a full interval
/// instead of a 3.9 ms catch-up burst.
#[inline]
fn even_next_anchor(prev: Option<Instant>, interval: Duration, now: Instant) -> Instant {
    let target = prev.map_or(now, |b| b + interval);
    if now.saturating_duration_since(target) < Duration::from_millis(2) {
        target
    } else {
        now
    }
}

/// Parses `LARP_PRESENT_PACE_FPS` (`0`/unset/invalid disables; positive FPS
/// clamped to `10..=1000` returns the target present-to-present interval).
fn parse_present_pace_interval(raw: Option<&str>) -> Option<Duration> {
    let fps = raw?.trim().parse::<f64>().ok()?;
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    let clamped = fps.clamp(10.0, 1000.0);
    Some(Duration::from_nanos((1_000_000_000.0 / clamped).round() as u64))
}

fn present_pace_interval() -> Option<Duration> {
    static INTERVAL: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let interval = parse_present_pace_interval(std::env::var("LARP_PRESENT_PACE_FPS").ok().as_deref());
        if let Some(iv) = interval {
            tracing::info!(
                interval_us = iv.as_micros() as u64,
                "present pacer: active before swap_chain.Present (LARP_PRESENT_PACE_FPS)"
            );
        }
        interval
    })
}

/// Optional present-side precision FPS cap pacer (`LARP_PRESENT_PACE_FPS`,
/// default `0`/off), invoked right before `swap_chain.Present()` outside
/// `present_turn` / `graphics_turn` locks. Never emits catch-up bursts after
/// a slow frame.
pub(crate) fn pace_present() {
    let Some(interval) = present_pace_interval() else {
        return;
    };
    let prev = *LAST_PRESENT_PACE.lock().unwrap_or_else(|e| e.into_inner());
    let wait = even_wait_duration(prev, interval, Instant::now());
    sleep_then_spin(wait);
    let now = Instant::now();
    let mut anchor = LAST_PRESENT_PACE.lock().unwrap_or_else(|e| e.into_inner());
    *anchor = Some(even_next_anchor(*anchor, interval, now));
}

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's frame-rate cap as its settings last had it, in frames a
/// second (0: none seen, or no cap), and the interval the title last asked
/// for. Both are read and written only with the clock locked, so that a
/// change of one is never overwritten by what was computed before it.
static CAP: AtomicU32 = AtomicU32::new(0);
static ASKED_NS: AtomicU64 = AtomicU64::new(SIXTIETH.as_nanos() as u64);

/// Current active frame-rate cap in FPS (`0` = uncapped), shared with AMD
/// Anti-Lag 2 (`antilag.rs`) so hardware pacing honors the active cap.
pub(crate) fn cap_fps() -> u32 {
    CAP.load(Ordering::Relaxed)
}

/// The interval to pace by: the cap's where there is one, else `asked`.
/// After a change of the cap in a run, the title goes on asking for the
/// interval it had (#3556).
fn paced(asked: Duration, cap: u32) -> Duration {
    match cap {
        0 => asked,
        fps => Duration::from_nanos(1_000_000_000 / u64::from(fps)),
    }
}

/// [`paced`] with what is kept; the caller holds the clock's lock.
fn current_interval() -> Duration {
    let asked = Duration::from_nanos(ASKED_NS.load(Ordering::Relaxed));
    paced(asked, CAP.load(Ordering::Relaxed))
}

/// The title's settings are about to be applied with this cap.
pub fn set_cap(fps: u32) {
    let mut clock = clock();
    if CAP.swap(fps, Ordering::Relaxed) == fps {
        return;
    }
    if let Some(c) = clock.as_mut() {
        let interval = current_interval();
        tracing::info!(?interval, "frame interval: the title's new cap");
        restart(c, interval);
    }
}

/// A new interval starts from now, after the last tick handed out.
fn restart(c: &mut Clock, interval: Duration) {
    c.first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
    c.start = Instant::now();
    c.interval = interval;
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let interval = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    tracing::info!(?interval, "frame interval: asked by the title");
    let mut clock = clock();
    ASKED_NS.store(interval.as_nanos() as u64, Ordering::Relaxed);
    let interval = current_interval();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval,
        first: 0,
    });
    restart(c, interval);
    S_OK
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: current_interval(),
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval;
    let interval_ns = interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval_ns + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval_ns;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
        interval,
    )
}
/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    larp_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait, interval) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < interval {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    let even = should_use_even_pacing(even_pacing(), limit, interval);
    if even {
        // Opt-in even pacing (`LARP_EVEN_PACING=1`): blocking frame events
        // (both `FLIP` and `ORIGIN`) share a unified pacing anchor so frames
        // complete at least one interval apart without catch-up bursts.
        let state = *LAST_PACE.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        wait = EvenAnchor::wait_duration(state, kind, interval, now);
    } else if limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    let hr = if wait > limit {
        sleep_then_spin(limit);
        TIMEOUT
    } else {
        sleep_then_spin(wait);
        last(kind).fetch_max(tick, Ordering::Relaxed);
        if even {
            // Keep the unified anchor on the even schedule when on time
            // (sub-2 ms jitter never accumulates), and reset to `now` when
            // late so the next frame never triggers a catch-up burst.
            let now = Instant::now();
            let mut anchor = LAST_PACE.lock().unwrap_or_else(|e| e.into_inner());
            *anchor = Some(EvenAnchor::advance(*anchor, kind, interval, now));
        }
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        larp_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::cardmem::pressure_tick(frame);
        crate::indirect::tick_frame(frame);
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_paces_in_place_of_a_stale_interval() {
        let sixtieth = SIXTIETH;
        assert_eq!(paced(sixtieth, 30), Duration::from_nanos(33_333_333));
        assert_eq!(paced(sixtieth, 40), Duration::from_millis(25));
        // No cap seen: the title's own.
        assert_eq!(paced(sixtieth, 0), sixtieth);
    }

    #[test]
    fn the_clock_keeps_to_the_cap_and_to_the_title_without_one() {
        let interval = || clock().as_ref().map(|c| c.interval);
        // A cap seen before the clock is made by a wait.
        set_cap(40);
        next_tick(ORIGIN);
        assert_eq!(interval(), Some(Duration::from_millis(25)));
        // The title asking for another interval does not undo it.
        set_interval(std::ptr::null_mut(), std::ptr::null_mut(), 33_333, 0, 0);
        assert_eq!(interval(), Some(Duration::from_millis(25)));
        // The cap taken away: the title's last interval again.
        set_cap(0);
        assert_eq!(interval(), Some(Duration::from_micros(33_333)));
        *clock() = None;
    }

    #[test]
    fn even_pacing_defaults_off_and_opt_in_covers_flip_with_unified_anchor() {
        // Default OFF so below-cap gameplay never loses FPS via Jensen's inequality.
        assert!(!parse_even_pacing(None));
        assert!(!parse_even_pacing(Some("")));
        assert!(!parse_even_pacing(Some("   ")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no", "bogus"] {
            assert!(!parse_even_pacing(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "TRUE", "yes", "Yes"] {
            assert!(parse_even_pacing(Some(on)), "{on:?}");
        }

        let interval = SIXTIETH; // 16.667 ms
        let poll_limit = Duration::from_millis(0);
        let block_limit = Duration::from_millis(1000);

        // Default OFF leaves blocking waits on legacy grid (zero below-cap FPS loss).
        assert!(!should_use_even_pacing(false, block_limit, interval));
        // Opt-in `LARP_EVEN_PACING=1` covers both FLIP (kind=2) and ORIGIN (kind=0)
        // blocking waits, while leaving short ORIGIN polls (limit < interval) untouched.
        assert!(should_use_even_pacing(true, block_limit, interval));
        assert!(should_use_even_pacing(true, interval, interval));
        assert!(!should_use_even_pacing(true, poll_limit, interval));
        assert!(!should_use_even_pacing(true, Duration::from_millis(1), interval));

        // Opt-in FLIP (kind=2): slow frame followed by fast 3.9 ms frame must NEVER
        // produce a catch-up burst.
        const FLIP: u32 = 2;
        let t0 = Instant::now();
        let mut state: Option<EvenAnchor> = None;
        assert_eq!(EvenAnchor::wait_duration(state, FLIP, interval, t0), Duration::ZERO);
        state = Some(EvenAnchor::advance(state, FLIP, interval, t0));
        assert_eq!(state.unwrap().at, t0);

        // Frame 1 is slow (25 ms > 16.667 ms): returns immediately, anchor resets to t0 + 25 ms.
        let t1 = t0 + Duration::from_millis(25);
        assert_eq!(EvenAnchor::wait_duration(state, FLIP, interval, t1), Duration::ZERO);
        state = Some(EvenAnchor::advance(state, FLIP, interval, t1));
        assert_eq!(state.unwrap().at, t1, "late frame must reset anchor to actual completion time");

        // Frame 2 finishes fast (3.9 ms later): MUST wait the remaining ~12.767 ms (no 3.9 ms burst!).
        let t2_arrive = t1 + Duration::from_micros(3_900);
        let w2 = EvenAnchor::wait_duration(state, FLIP, interval, t2_arrive);
        assert_eq!(w2, interval - Duration::from_micros(3_900));
        let t2_done = t2_arrive + w2 + Duration::from_micros(250); // small 250 us wake jitter
        state = Some(EvenAnchor::advance(state, FLIP, interval, t2_done));
        // On-time frame locks onto exact schedule (t1 + interval), preventing cumulative drift.
        assert_eq!(state.unwrap().at, t1 + interval);

        // Unified anchor: ORIGIN (0) and FLIP (2) share one anchor instead of drifting apart;
        // blocking on FLIP within the same interval after ORIGIN does not double-wait.
        let mut shared: Option<EvenAnchor> = None;
        let s0 = Instant::now();
        shared = Some(EvenAnchor::advance(shared, ORIGIN, interval, s0));
        let s0_flip = s0 + Duration::from_millis(5);
        assert_eq!(EvenAnchor::wait_duration(shared, FLIP, interval, s0_flip), Duration::ZERO);
        shared = Some(EvenAnchor::advance(shared, FLIP, interval, s0_flip));
        assert_eq!(shared.unwrap().at, s0, "same-interval FLIP must share ORIGIN's anchor");
        // Next interval's ORIGIN waits for s0 + interval (phase-locked).
        let s1_origin = s0 + Duration::from_millis(8);
        assert_eq!(
            EvenAnchor::wait_duration(shared, ORIGIN, interval, s1_origin),
            interval - Duration::from_millis(8)
        );
    }

    #[test]
    fn present_pace_fps_parser_and_high_res_timer_work_cleanly() {
        assert_eq!(parse_present_pace_interval(None), None);
        assert_eq!(parse_present_pace_interval(Some("")), None);
        assert_eq!(parse_present_pace_interval(Some("0")), None);
        assert_eq!(parse_present_pace_interval(Some("-60")), None);
        assert_eq!(parse_present_pace_interval(Some("off")), None);
        assert_eq!(parse_present_pace_interval(Some("60")), Some(Duration::from_nanos(16_666_667)));
        assert_eq!(parse_present_pace_interval(Some("120")), Some(Duration::from_nanos(8_333_333)));
        assert_eq!(parse_present_pace_interval(Some("5")), Some(Duration::from_millis(100))); // clamped to 10 FPS
        assert_eq!(parse_present_pace_interval(Some("5000")), Some(Duration::from_millis(1))); // clamped to 1000 FPS

        // Exercise high-res timer helper and tightened 450 us vs 1500 us spin splits.
        assert_eq!(
            sleep_spin_split_with(Duration::from_micros(2000), SPIN_MARGIN_HIRES),
            (Duration::from_micros(1550), SPIN_MARGIN_HIRES)
        );
        assert_eq!(
            sleep_spin_split_with(Duration::from_micros(400), SPIN_MARGIN_HIRES),
            (Duration::ZERO, Duration::from_micros(400))
        );
        assert_eq!(
            sleep_spin_split_with(Duration::from_micros(2000), SPIN_MARGIN),
            (Duration::from_micros(500), SPIN_MARGIN)
        );
        std::thread::spawn(|| {
            let ok = sleep_high_res(Duration::from_micros(500));
            assert!(ok, "CREATE_WAITABLE_TIMER_HIGH_RESOLUTION should succeed on Windows");
        })
        .join()
        .expect("high-res timer thread");
    }
}
