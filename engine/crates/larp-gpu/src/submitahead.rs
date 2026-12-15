//! `LARP_SUBMIT_AHEAD`: offloads the title's queue submissions and subsequent
//! queue `Signal`/`Wait`/PIX marker calls onto a dedicated layer thread
//! (`larp-submit-ahead`), preserving strict call order while letting the
//! title's `ExecuteCommandLists` return as soon as host-side command lists are
//! detached.
//!
//! Default ON on `>= 6` logical core CPUs when late submission (`host::late()`)
//! is active and `LARP_SEND_AS_PREPARED` is not explicitly enabled; set
//! `LARP_SUBMIT_AHEAD=0` (or `off`/`false`) as an instant kill-switch.
//!
//! Ported from LarpCity PR #5706 (`LARP_SUBMIT_AHEAD`, GPL-3.0-or-later).
//!
//! What runs where:
//! - On the title's thread, at `ExecuteCommandLists`: what touches the title's
//!   lists (`crate::list::detach`, `detach_parts` from the first list cut at a
//!   memory-value wait, and frame-generation's note of an upscaler dispatch).
//!   The title may reset its lists immediately once the call returns: the
//!   detached host sides (`crate::list::Detached`: its `HostList`, upload
//!   memory and draw state) are owned by the queued call, exactly as with a
//!   submission a waiting queue holds (`Held::Run`).
//! - On `larp-submit-ahead`, in the order of the title's calls across all
//!   queues: submission preparation and host `ExecuteCommandLists`
//!   (`crate::queue::Ahead::run`), plus any queue `Signal`, `Wait`, or PIX
//!   marker made while queued calls are still pending.
//!
//! Drain points ([`drain`]) where the title thread waits until every call
//! queued so far has executed: `PresentX`, final queue `Release`, blocking
//! `SetEventOnCompletion` with no event handle, queue `Suspend`, and a
//! null-queue `ExecuteCommandLists`. Fences still signal when their flights
//! land after the worker submits them, so title fence waits remain ordered.
//!
//! Lease lifetimes are thread-independent: `keep_small`'s `(lease, list)` holds
//! and `Deferred::copies_held` travel with the detached lists and are kept
//! until the flight the worker's `execute_late` starts lands, whichever thread
//! started it. `cardzones::frame()` runs on the title's present after the
//! present drain, so no detached list can race it.
//!
//! Disabled automatically when `LARP_GPU_TIMING` is enabled (no late flights).
//! Logs a periodic summary line alongside the frame line ([`line`]).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

/// Maximum queued calls before the title thread waits for room (counted).
const MOST_QUEUED: usize = 64;

/// Minimum logical core count to enable submit-ahead by default.
const AUTO_MIN_CORES: usize = 6;

/// Parses `LARP_SUBMIT_AHEAD`: explicit `1`/`on`/`true`/`yes` enables,
/// `0`/`off`/`false`/`no` disables; unset enables by default on `>= 6` logical
/// cores when `LARP_SEND_AS_PREPARED` is not explicitly configured.
fn parse_switch(value: Option<&str>, logical_cores: usize, sendprep_active: bool) -> (bool, bool) {
    if let Some(raw) = value {
        let v = raw.trim();
        if v == "0"
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("no")
        {
            return (false, true);
        }
        if v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
        {
            return (true, true);
        }
    }
    (logical_cores >= AUTO_MIN_CORES && !sendprep_active, false)
}

fn resolve_on(value: Option<&str>, logical_cores: usize, sendprep_configured: bool, late: bool) -> (bool, bool) {
    let (want, explicit) = parse_switch(value, logical_cores, sendprep_configured);
    if !want || sendprep_configured || !late {
        return (false, explicit);
    }
    (true, explicit)
}

/// Whether `LARP_SUBMIT_AHEAD` is active.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(0, |n| n.get());
        let sendprep_configured = crate::host::sendprep::configured();
        let late = crate::host::late();
        let env = std::env::var("LARP_SUBMIT_AHEAD").ok();
        let (want, explicit) = parse_switch(env.as_deref(), logical, sendprep_configured);
        if !want {
            if explicit {
                tracing::info!("submit ahead (LARP_SUBMIT_AHEAD=0): disabled by environment override");
            }
            return false;
        }
        if sendprep_configured {
            if explicit {
                tracing::warn!(
                    "submit ahead (LARP_SUBMIT_AHEAD): LARP_SEND_AS_PREPARED is set; off"
                );
            }
            return false;
        }
        if !late {
            if explicit {
                tracing::warn!(
                    "submit ahead (LARP_SUBMIT_AHEAD): requires late submission, and LARP_GPU_TIMING is set; off"
                );
            }
            return false;
        }
        let (enabled, _) = resolve_on(env.as_deref(), logical, sendprep_configured, late);
        debug_assert!(enabled);
        tracing::info!(
            logical,
            explicit,
            "submit ahead (LARP_SUBMIT_AHEAD): on; title queue calls run in order on larp-submit-ahead \
             (LARP_SUBMIT_AHEAD=0 to disable)"
        );
        enabled
    })
}

/// Parses `LARP_ASYNC_PRESENT` (default OFF; `1`/`on`/`true`/`yes` enables).
fn parse_async_present(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// Whether `LARP_ASYNC_PRESENT` is enabled (default OFF; opt-in via `1`/`on`/`true`/`yes`):
/// offloads steady-state presents onto `larp-submit-ahead` without draining the title
/// thread on every frame (bounded to at most 1 async present in flight via
/// [`wait_previous_present`]).
pub(crate) fn async_present_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_async_present(std::env::var("LARP_ASYNC_PRESENT").ok().as_deref());
        tracing::info!(
            on,
            "submit ahead: async present on larp-submit-ahead (LARP_ASYNC_PRESENT={})",
            if on { "1" } else { "0" }
        );
        on
    })
}

/// A call queued for `larp-submit-ahead`.
enum Work {
    /// A detached title submission.
    Lists(crate::queue::Ahead),
    /// A queue `Signal`, `Wait`, or forwarded PIX marker.
    Call(Box<dyn FnOnce() + Send>),
    /// An async present (`LARP_ASYNC_PRESENT`), executed strictly in FIFO order
    /// after all submissions of `frame` on `larp-submit-ahead`.
    Present {
        texture: std::sync::Arc<crate::resource::HostTexture>,
        over: Vec<std::sync::Arc<crate::resource::HostTexture>>,
        frame: u64,
    },
}

/// Pending calls in FIFO order, plus monotonic pushed/done counters.
struct Line {
    queue: VecDeque<(Work, Instant)>,
    pushed: u64,
    done: u64,
    present_pushed: u64,
    present_done: u64,
}

static LINE: Mutex<Line> = Mutex::new(Line {
    queue: VecDeque::new(),
    pushed: 0,
    done: 0,
    present_pushed: 0,
    present_done: 0,
});
/// Signalled when work is pushed to [`LINE`].
static GIVEN: Condvar = Condvar::new();
/// Signalled when the worker completes work (wakes drains and full-queue waiters).
static RAN: Condvar = Condvar::new();
/// Lock-free mirror of [`Line::pushed`] and [`Line::done`] for [`busy`] (updated under [`LINE`]).
static PUSHED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
/// Lock-free mirror of [`Line::present_pushed`] and [`Line::present_done`] for [`wait_previous_present`].
static PRESENT_PUSHED: AtomicU64 = AtomicU64::new(0);
static PRESENT_DONE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// True on the `larp-submit-ahead` worker thread.
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

fn lock() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Total work items ever enqueued to [`LINE`] (monotonic).
pub(crate) fn pushed() -> u64 {
    PUSHED.load(SeqCst)
}

/// Total work items completed on `larp-submit-ahead` (monotonic, updated strictly
/// after `run(work)` has executed and advanced `host::STARTED`).
pub(crate) fn done() -> u64 {
    DONE.load(SeqCst)
}

/// Whether any queued calls have not yet finished running. False when idle or off.
pub(crate) fn busy() -> bool {
    done() < pushed()
}

/// Serializes unit tests that drive the global `submitahead` worker against
/// tests that inspect global retirement / `slotfree` state.
#[cfg(test)]
pub(crate) fn test_serial_lock() -> std::sync::MutexGuard<'static, ()> {
    static TEST_SERIAL: Mutex<()> = Mutex::new(());
    TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reason the title thread drained the worker ([`drain`]).
#[derive(Clone, Copy)]
pub(crate) enum Drain {
    Present = 0,
    Fence = 1,
    Release = 2,
    Other = 3,
}

// Per-interval telemetry counters.
const CALLS: usize = 0;
const LISTS: usize = 1;
const OTHER: usize = 2;
const TAKE_US: usize = 3;
const RUN_US: usize = 4;
const DELAY_US: usize = 5;
const DELAY_MOST_US: usize = 6;
const QUEUED_MOST: usize = 7;
const FULL: usize = 8;
const FULL_US: usize = 9;
const RUNS: usize = 10;
/// Drains that waited, and their microseconds, by [`Drain`] (2 slots each).
const DRAINS: usize = 11;
/// Runs begun more than [`LATE_US`] after enqueue.
const LATE: usize = DRAINS + 8;
const N: usize = LATE + 1;

/// Threshold (8 ms, half a 60 FPS frame) past which a queued run is counted late ([`LATE`]).
const LATE_US: u64 = 8_000;

static STATS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Relaxed);
}

/// Spawns `larp-submit-ahead` once; returns false if spawning failed (calls run inline).
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        match std::thread::Builder::new()
            .name("larp-submit-ahead".into())
            .spawn(worker)
        {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "submit ahead (LARP_SUBMIT_AHEAD): failed to spawn worker thread; running inline"
                );
                false
            }
        }
    })
}

/// Enqueues `work` in FIFO order behind previously queued calls.
fn push(work: Work) {
    let is_present = matches!(work, Work::Present { .. });
    if !started() {
        run(work);
        return;
    }
    let mut line = lock();
    if line.queue.len() >= MOST_QUEUED {
        let began = Instant::now();
        while line.queue.len() >= MOST_QUEUED {
            line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
        }
        add(FULL, 1);
        add(FULL_US, began.elapsed().as_micros() as u64);
    }
    line.queue.push_back((work, Instant::now()));
    line.pushed += 1;
    PUSHED.store(line.pushed, SeqCst);
    if is_present {
        line.present_pushed += 1;
        PRESENT_PUSHED.store(line.present_pushed, SeqCst);
    }
    STATS[QUEUED_MOST].fetch_max(line.queue.len() as u64, Relaxed);
    drop(line);
    GIVEN.notify_one();
}

/// Enqueues a detached title submission (taken starting at `began`).
pub(crate) fn push_lists(ahead: crate::queue::Ahead, began: Instant) {
    add(CALLS, 1);
    add(LISTS, ahead.lists() as u64);
    push(Work::Lists(ahead));
    add(TAKE_US, began.elapsed().as_micros() as u64);
}

/// Enqueues a queue `Signal`, `Wait`, or forwarded PIX marker behind pending calls ([`busy`]).
pub(crate) fn push_call(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    push(Work::Call(Box::new(call)));
}

/// Waits until any previously queued `Work::Present` has finished executing on
/// `larp-submit-ahead`, bounding async presents to at most 1 in flight so
/// swapchain textures can never be reused prematurely. Lock-free no-op when
/// the prior present already completed while the title recorded this frame.
pub(crate) fn wait_previous_present() {
    if WORKER.get() {
        return;
    }
    let target = PRESENT_PUSHED.load(SeqCst);
    if PRESENT_DONE.load(SeqCst) >= target {
        return;
    }
    let began = Instant::now();
    let mut line = lock();
    let target = line.present_pushed;
    if line.present_done >= target {
        return;
    }
    while line.present_done < target {
        line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(line);
    add(DRAINS + 2 * Drain::Present as usize, 1);
    add(DRAINS + 2 * Drain::Present as usize + 1, began.elapsed().as_micros() as u64);
}

/// Enqueues an offloaded frame present onto `larp-submit-ahead` in strict FIFO
/// order behind all submissions of `frame`.
pub(crate) fn push_present(
    texture: std::sync::Arc<crate::resource::HostTexture>,
    over: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    frame: u64,
) {
    add(OTHER, 1);
    push(Work::Present { texture, over, frame });
}

/// Waits until every call enqueued before this point has run, then flushes
/// any host retirements that were waiting on those calls.
/// No-op on the worker thread itself.
pub(crate) fn drain(why: Drain) {
    if WORKER.get() {
        return;
    }
    if busy() {
        wait_all(why);
    }
    crate::host::flush_ahead_retired(done());
}

fn wait_all(why: Drain) {
    let began = Instant::now();
    let mut line = lock();
    let target = line.pushed;
    if line.done >= target {
        return;
    }
    while line.done < target {
        line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(line);
    add(DRAINS + 2 * why as usize, 1);
    add(DRAINS + 2 * why as usize + 1, began.elapsed().as_micros() as u64);
}

fn run(work: Work) {
    match work {
        Work::Lists(ahead) => ahead.run(),
        Work::Call(call) => call(),
        Work::Present { texture, over, frame } => {
            crate::queue::run_present_from_worker(&texture, &over, frame);
        }
    }
}

/// Worker loop for `larp-submit-ahead`: executes queued calls in strict FIFO order.
fn worker() {
    WORKER.set(true);
    crate::host::frame_thread();
    // Match the title's submit thread priority so queued submissions are not delayed behind bulk workers.
    // SAFETY: GetCurrentThread returns a valid pseudo-handle for this thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    loop {
        let (work, at) = {
            let mut line = lock();
            while line.queue.is_empty() {
                line = GIVEN.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            let Some((work, at)) = line.queue.pop_front() else { continue };
            (work, at)
        };
        let is_present = matches!(work, Work::Present { .. });
        let delay = at.elapsed().as_micros() as u64;
        add(RUNS, 1);
        add(DELAY_US, delay);
        STATS[DELAY_MOST_US].fetch_max(delay, Relaxed);
        if delay > LATE_US {
            add(LATE, 1);
        }
        let began = Instant::now();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(work))).is_err() {
            // Mirror the title-thread FFI boundary where unwinding is impossible.
            tracing::error!("submit ahead (LARP_SUBMIT_AHEAD): a queued title call panicked on larp-submit-ahead; aborting");
            std::process::abort();
        }
        add(RUN_US, began.elapsed().as_micros() as u64);
        let completed = {
            let mut line = lock();
            line.done += 1;
            DONE.store(line.done, SeqCst);
            if is_present {
                line.present_done += 1;
                PRESENT_DONE.store(line.present_done, SeqCst);
            }
            line.done
        };
        crate::host::flush_ahead_retired(completed);
        crate::slotfree::send();
        RAN.notify_all();
    }
}

/// Logs per-frame `LARP_SUBMIT_AHEAD` telemetry alongside the periodic frame line.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let s: [u64; N] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let runs = s[RUNS].max(1);
    let drain = |d: Drain| (per(s[DRAINS + 2 * d as usize]), ms(s[DRAINS + 2 * d as usize + 1]));
    let (present, fence, release, other) = (
        drain(Drain::Present),
        drain(Drain::Fence),
        drain(Drain::Release),
        drain(Drain::Other),
    );
    if crate::cardzones::times() {
        tracing::info!(
            "submit ahead (LARP_SUBMIT_AHEAD), a frame over {frames:.0} frames: {:.1} title submissions ({:.1} lists) \
             and {:.1} signals and waits behind them; on the title's threads {:.3} ms taking the lists, {:.3} ms waiting \
             at present ({:.1}), {:.3} at a fence ({:.1}), {:.3} at queue release ({:.1}), {:.3} elsewhere ({:.1}), \
             {:.3} for room in a full line ({:.1}); on larp-submit-ahead {:.3} ms running them, begun {:.3} ms after \
             enqueue on average and {:.3} at most, {} runs over 8 ms late; at most {} calls waiting",
            per(s[CALLS]),
            per(s[LISTS]),
            per(s[OTHER]),
            ms(s[TAKE_US]),
            present.1,
            present.0,
            fence.1,
            fence.0,
            release.1,
            release.0,
            other.1,
            other.0,
            ms(s[FULL_US]),
            per(s[FULL]),
            ms(s[RUN_US]),
            s[DELAY_US] as f64 / 1e3 / runs as f64,
            s[DELAY_MOST_US] as f64 / 1e3,
            s[LATE],
            s[QUEUED_MOST],
        );
    } else {
        tracing::debug!(
            "submit ahead (LARP_SUBMIT_AHEAD), a frame over {frames:.0} frames: {:.1} title submissions ({:.1} lists) \
             and {:.1} signals and waits behind them; on the title's threads {:.3} ms taking the lists, {:.3} ms waiting \
             at present ({:.1}), {:.3} at a fence ({:.1}), {:.3} at queue release ({:.1}), {:.3} elsewhere ({:.1}), \
             {:.3} for room in a full line ({:.1}); on larp-submit-ahead {:.3} ms running them, begun {:.3} ms after \
             enqueue on average and {:.3} at most, {} runs over 8 ms late; at most {} calls waiting",
            per(s[CALLS]),
            per(s[LISTS]),
            per(s[OTHER]),
            ms(s[TAKE_US]),
            present.1,
            present.0,
            fence.1,
            fence.0,
            release.1,
            release.0,
            other.1,
            other.0,
            ms(s[FULL_US]),
            per(s[FULL]),
            ms(s[RUN_US]),
            s[DELAY_US] as f64 / 1e3 / runs as f64,
            s[DELAY_MOST_US] as f64 / 1e3,
            s[LATE],
            s[QUEUED_MOST],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Drain, Work, parse_switch, push, resolve_on, wait_all};
    use std::sync::{Arc, Mutex};

    #[test]
    fn switch_defaults_on_with_six_or_more_cores_and_respects_overrides() {
        // Default: on for >= 6 logical cores unless sendprep is active.
        assert_eq!(parse_switch(None, 6, false), (true, false));
        assert_eq!(parse_switch(None, 16, false), (true, false));
        assert_eq!(parse_switch(None, 4, false), (false, false));
        assert_eq!(parse_switch(None, 16, true), (false, false));
        // Explicit kill-switch overrides even on high-core CPUs.
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert_eq!(parse_switch(Some(off), 16, false), (false, true), "{off:?}");
        }
        // Explicit opt-in overrides low core count when late & sendprep is off.
        for on in ["1", " 1 ", "on", "ON", "true", "yes"] {
            assert_eq!(resolve_on(Some(on), 4, false, true), (true, true), "{on:?}");
            // Explicit LARP_SEND_AS_PREPARED always disables submitahead cleanly.
            assert_eq!(resolve_on(Some(on), 16, true, true), (false, true), "{on:?}");
            // Non-late mode (LARP_GPU_TIMING) always disables submitahead.
            assert_eq!(resolve_on(Some(on), 16, false, false), (false, true), "{on:?}");
        }
        // Unknown values fall back to default.
        assert_eq!(parse_switch(Some(""), 8, false), (true, false));
        assert_eq!(parse_switch(Some("2"), 4, false), (false, false));
    }

    /// Calls run in strict FIFO order even past a full line, and `wait_all` waits for completion.
    #[test]
    fn calls_run_in_order_and_a_drain_waits_for_them() {
        let _serial = super::test_serial_lock();
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..200u32 {
            let seen = Arc::clone(&seen);
            push(Work::Call(Box::new(move || {
                if i % 50 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                seen.lock().unwrap().push(i);
            })));
        }
        wait_all(Drain::Other);
        assert_eq!(*seen.lock().unwrap(), (0..200).collect::<Vec<_>>());
    }

    #[test]
    fn async_present_switch_defaults_off_and_honors_opt_in() {
        assert!(!super::parse_async_present(None));
        assert!(!super::parse_async_present(Some("")));
        for on in ["1", " 1 ", "on", "ON", "true", "TRUE", "yes", "YES"] {
            assert!(super::parse_async_present(Some(on)), "{on:?}");
        }
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!super::parse_async_present(Some(off)), "{off:?}");
        }
        // No pending present -> wait_previous_present returns immediately without blocking.
        super::wait_previous_present();
    }
}
