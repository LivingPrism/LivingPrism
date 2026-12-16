//! Off-submit retirement thread for finished command-allocator leases and
//! COM objects whose `Drop` enters the D3D12 runtime (`ID3D12CommandAllocator::Reset`,
//! `IUnknown::Release`).
//!
//! Moving finished lease drops off the submitting/recording critical path keeps
//! driver allocator resets and COM releases from stalling frame submission while
//! remaining strictly bounded (`JOBS_MOST`) with synchronous inline fallback
//! under backpressure and clean shutdown draining (`shutdown_drain`).
//!
//! Kill-switch: `LARP_RETIRE_OFF_SUBMIT=0` (default ON).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Maximum queued retirement jobs before falling back to synchronous inline
/// execution so memory cannot grow unboundedly if the worker falls behind.
const JOBS_MOST: usize = 1024;

/// Maximum time [`shutdown_drain`] waits for pending and in-flight jobs to
/// finish before proceeding with device teardown.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

type Job = Box<dyn FnOnce() + Send + 'static>;

struct RetireQueue {
    items: VecDeque<Job>,
    active: bool,
    closed: bool,
}

impl RetireQueue {
    const fn new() -> Self {
        Self {
            items: VecDeque::new(),
            active: false,
            closed: false,
        }
    }
}

static QUEUE: Mutex<RetireQueue> = Mutex::new(RetireQueue::new());
static WAKE: Condvar = Condvar::new();
static DRAINED: Condvar = Condvar::new();
static CLOSED: AtomicBool = AtomicBool::new(false);

fn parse_off_submit(val: Option<&str>) -> bool {
    let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    !matches!(
        raw.to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// Whether finished leases and retired objects are dropped on the dedicated
/// `larp-retire` thread (`LARP_RETIRE_OFF_SUBMIT`, default ON).
pub(crate) fn off_submit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_off_submit(std::env::var("LARP_RETIRE_OFF_SUBMIT").ok().as_deref());
        if !on {
            tracing::info!("retire: off-submit retirement thread disabled (LARP_RETIRE_OFF_SUBMIT=0)");
        }
        on
    })
}

fn ensure_worker() -> bool {
    static WORKER: OnceLock<bool> = OnceLock::new();
    *WORKER.get_or_init(|| {
        let spawned = std::thread::Builder::new()
            .name("larp-retire".into())
            .spawn(|| {
                // Keep background resets/drops below active render/submit threads.
                // SAFETY: `GetCurrentThread` returns a valid pseudo-handle.
                unsafe {
                    windows_sys::Win32::System::Threading::SetThreadPriority(
                        windows_sys::Win32::System::Threading::GetCurrentThread(),
                        windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL,
                    );
                }
                let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    let Some(job) = q.items.pop_front() else {
                        if q.closed {
                            DRAINED.notify_all();
                            break;
                        }
                        q = WAKE.wait(q).unwrap_or_else(|e| e.into_inner());
                        continue;
                    };
                    q.active = true;
                    drop(q);
                    job();
                    q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    q.active = false;
                    if q.items.is_empty() {
                        DRAINED.notify_all();
                    }
                }
            });
        match spawned {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "retire: failed to spawn larp-retire thread; running inline");
                CLOSED.store(true, Ordering::Release);
                let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                q.closed = true;
                false
            }
        }
    })
}

fn enqueue_in(
    closed_flag: &AtomicBool,
    queue: &Mutex<RetireQueue>,
    wake: &Condvar,
    cap: usize,
    enabled: bool,
    ensure: impl FnOnce() -> bool,
    job: Job,
) {
    if !enabled || closed_flag.load(Ordering::Acquire) || !ensure() {
        job();
        return;
    }
    let fallback = {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        if !q.closed && q.items.len() < cap {
            q.items.push_back(job);
            wake.notify_one();
            None
        } else {
            Some(job)
        }
    };
    if let Some(job) = fallback {
        job();
    }
}

fn shutdown_drain_in(
    closed_flag: &AtomicBool,
    queue: &Mutex<RetireQueue>,
    wake: &Condvar,
    drained: &Condvar,
    timeout: Duration,
) {
    closed_flag.store(true, Ordering::Release);
    let deadline = Instant::now() + timeout;
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    q.closed = true;
    wake.notify_all();
    while !q.items.is_empty() || q.active {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            tracing::warn!(
                pending = q.items.len(),
                active = q.active,
                "retire: timed out draining larp-retire on shutdown"
            );
            break;
        }
        let (guard, _) = drained
            .wait_timeout(q, rem)
            .unwrap_or_else(|e| e.into_inner());
        q = guard;
    }
}

/// Runs `job` on the background retirement thread, or inline if off-submit
/// retirement is disabled, shutting down, or at [`JOBS_MOST`] backpressure.
///
/// Callers MUST drop any pool mutex before calling this so an inline fallback
/// never drops a lease or COM object while holding a hot pool lock.
pub(crate) fn later(job: impl FnOnce() + Send + 'static) {
    enqueue_in(
        &CLOSED,
        &QUEUE,
        &WAKE,
        JOBS_MOST,
        off_submit(),
        ensure_worker,
        Box::new(job),
    );
}

/// Extracts every finished entry's `Option<T>` (`number <= finished`) from
/// `pool` without dropping any item while the caller holds `pool`'s lock.
/// Pass the returned `Vec<T>` to [`drop_later`] after unlocking `pool`.
pub(crate) fn take_finished<T, E>(
    pool: &mut [E],
    finished: u64,
    mut entry: impl FnMut(&mut E) -> (u64, &mut Option<T>),
) -> Vec<T> {
    let mut taken = Vec::new();
    for slot in pool.iter_mut() {
        let (number, item) = entry(slot);
        if number <= finished
            && let Some(val) = item.take()
        {
            taken.push(val);
        }
    }
    taken
}

/// Drops a non-empty batch of finished leases / held objects on the retirement
/// thread (or inline when off-submit retirement is disabled or saturated).
#[inline]
pub(crate) fn drop_later<T: Send + 'static>(items: Vec<T>) {
    if !items.is_empty() {
        later(move || drop(items));
    }
}

/// Permanently closes the off-submit retirement queue and waits for every
/// queued and in-flight job to complete before D3D12 device teardown.
pub(crate) fn shutdown_drain() {
    shutdown_drain_in(&CLOSED, &QUEUE, &WAKE, &DRAINED, SHUTDOWN_DRAIN_TIMEOUT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn parse_off_submit_defaults_on_and_honors_kill_switch() {
        assert!(parse_off_submit(None));
        assert!(parse_off_submit(Some("")));
        assert!(parse_off_submit(Some("1")));
        assert!(parse_off_submit(Some("on")));
        assert!(parse_off_submit(Some("true")));
        assert!(!parse_off_submit(Some("0")));
        assert!(!parse_off_submit(Some(" 0 ")));
        assert!(!parse_off_submit(Some("off")));
        assert!(!parse_off_submit(Some("FALSE")));
        assert!(!parse_off_submit(Some("no")));
    }

    #[test]
    fn take_finished_extracts_only_settled_entries_without_dropping() {
        let mut pool = vec![
            (10u64, Some("a")),
            (25u64, Some("b")),
            (15u64, None),
            (20u64, Some("c")),
        ];
        let taken = take_finished(&mut pool, 20, |(n, item)| (*n, item));
        assert_eq!(taken, vec!["a", "c"]);
        assert_eq!(pool[0].1, None);
        assert_eq!(pool[1].1, Some("b"));
        assert_eq!(pool[2].1, None);
        assert_eq!(pool[3].1, None);
    }

    #[test]
    fn enqueue_backpressure_and_shutdown_drain_work_cleanly() {
        let closed = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(Mutex::new(RetireQueue::new()));
        let wake = Arc::new(Condvar::new());
        let drained = Arc::new(Condvar::new());
        let ran = Arc::new(AtomicUsize::new(0));

        // Fill queue to cap=2 with no worker running yet: 3rd item runs inline!
        for _ in 0..2 {
            let r = Arc::clone(&ran);
            enqueue_in(
                &closed,
                &queue,
                &wake,
                2,
                true,
                || true,
                Box::new(move || {
                    r.fetch_add(1, Ordering::SeqCst);
                }),
            );
        }
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        {
            let r = Arc::clone(&ran);
            enqueue_in(
                &closed,
                &queue,
                &wake,
                2,
                true,
                || true,
                Box::new(move || {
                    r.fetch_add(1, Ordering::SeqCst);
                }),
            );
        }
        assert_eq!(ran.load(Ordering::SeqCst), 1, "3rd job past cap must fall back inline");

        // Spawn worker to drain the 2 queued jobs and verify shutdown_drain waits cleanly.
        let q_w = Arc::clone(&queue);
        let w_w = Arc::clone(&wake);
        let d_w = Arc::clone(&drained);
        let worker = std::thread::spawn(move || {
            let mut q = q_w.lock().unwrap();
            loop {
                let Some(job) = q.items.pop_front() else {
                    if q.closed {
                        d_w.notify_all();
                        break;
                    }
                    q = w_w.wait(q).unwrap();
                    continue;
                };
                q.active = true;
                drop(q);
                job();
                q = q_w.lock().unwrap();
                q.active = false;
                if q.items.is_empty() {
                    d_w.notify_all();
                }
            }
        });

        shutdown_drain_in(&closed, &queue, &wake, &drained, Duration::from_secs(2));
        worker.join().unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 3, "shutdown_drain must complete all queued jobs");

        // Late jobs after shutdown run inline immediately without hanging.
        let r = Arc::clone(&ran);
        enqueue_in(
            &closed,
            &queue,
            &wake,
            2,
            true,
            || true,
            Box::new(move || {
                r.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert_eq!(ran.load(Ordering::SeqCst), 4);
    }
}
