//! Deferred off-lock retirement for periodic host maintenance sweeps.
//!
//! Objects unlinked by `sweep()` are captured per-thread and held behind the
//! current submission plus `LARP_BURY_LAG` (default 64) submissions so their
//! COM `Release()` / unmap work never stalls active frame submissions.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicBool,
    Ordering::{Acquire, Release},
};
use std::sync::{Mutex, OnceLock};

use super::Retired;

fn enabled_for(sweep_env: Option<&str>, lag: u64) -> bool {
    lag > 0
        && !sweep_env.is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
}

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| enabled_for(std::env::var("LARP_SWEEP").ok().as_deref(), lag()))
}

fn lag() -> u64 {
    static LAG: OnceLock<u64> = OnceLock::new();
    *LAG.get_or_init(|| {
        std::env::var("LARP_BURY_LAG")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(64)
    })
}

thread_local! {
    static SWEEP_RETIRED: RefCell<Option<Vec<Retired>>> = const { RefCell::new(None) };
}

struct Deferred {
    /// Submission active when the sweep captured these objects.
    captured_at: u64,
    /// Wait for this submission, including its copy-back, to finish.
    tag: u64,
    objects: Vec<Retired>,
}

static PENDING: Mutex<VecDeque<Deferred>> = Mutex::new(VecDeque::new());
static HAS_PENDING: AtomicBool = AtomicBool::new(false);

/// Capture retirements from this thread's sweep before the normal
/// retirement path can drop them or hand them to the reaper.
pub(super) fn capture<T: Send + 'static>(object: T) -> Option<T> {
    let mut object = Some(object);
    let _ = SWEEP_RETIRED.try_with(|retired| {
        if let Some(retired) = retired.borrow_mut().as_mut() {
            retired.push(Retired(Box::new(
                object.take().expect("the object being retired"),
            )));
        }
    });
    object
}

/// Panic-safe guard ensuring `SWEEP_RETIRED` is always drained and cleared
/// when `sweep()` exits.
struct SweepCaptureGuard;

impl Drop for SweepCaptureGuard {
    fn drop(&mut self) {
        let objects = SWEEP_RETIRED
            .try_with(|retired| retired.borrow_mut().take())
            .ok()
            .flatten()
            .unwrap_or_default();
        if objects.is_empty() {
            return;
        }
        let captured_at = super::started();
        let tag = captured_at.saturating_add(lag());
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        pending.push_back(Deferred { captured_at, tag, objects });
        HAS_PENDING.store(true, Release);
    }
}

/// Runs `super::sweep()` while capturing every object it retires into a single
/// deferred batch released after `started() + LARP_BURY_LAG` completes.
pub(super) fn sweep() {
    SWEEP_RETIRED.with(|retired| *retired.borrow_mut() = Some(Vec::new()));
    let _guard = SweepCaptureGuard;
    super::sweep();
}

/// Take fence-complete batches under the lock and release them outside it.
pub(super) fn bury(finished: u64) {
    if !HAS_PENDING.load(Acquire) {
        return;
    }
    let due = {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let count = pending
            .iter()
            .take_while(|batch| batch.tag <= finished)
            .count();
        let due: Vec<_> = pending.drain(..count).collect();
        HAS_PENDING.store(!pending.is_empty(), Release);
        due
    };
    for batch in due {
        drop(batch.objects);
    }
}

/// Drains and drops every deferred sweep batch whose `captured_at <= finished`
/// (bypassing the normal `LARP_BURY_LAG` slack while strictly keeping any batch
/// captured after a concurrent post-settle submission `S > finished` alive).
pub(super) fn flush_settled(finished: u64) {
    if !HAS_PENDING.load(Acquire) {
        return;
    }
    let settled: Vec<Deferred> = {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut due = Vec::new();
        let mut keep = VecDeque::with_capacity(pending.len());
        while let Some(batch) = pending.pop_front() {
            if batch.captured_at <= finished {
                due.push(batch);
            } else {
                keep.push_back(batch);
            }
        }
        *pending = keep;
        HAS_PENDING.store(!pending.is_empty(), Release);
        due
    };
    for batch in settled {
        drop(batch.objects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn capture_defers_objects_until_matching_bury_tag() {
        let dropped = Arc::new(AtomicBool::new(false));
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        // Outside a sweep scope, capture passes the object straight through.
        let passthrough = capture(Flag(Arc::clone(&dropped)));
        assert!(passthrough.is_some());
        drop(passthrough);
        assert!(dropped.load(Ordering::SeqCst));

        // Inside a sweep scope, capture absorbs the object and delays drop until bury().
        let dropped2 = Arc::new(AtomicBool::new(false));
        {
            SWEEP_RETIRED.with(|r| *r.borrow_mut() = Some(Vec::new()));
            let _guard = SweepCaptureGuard;
            assert!(capture(Flag(Arc::clone(&dropped2))).is_none());
        }
        assert!(!dropped2.load(Ordering::SeqCst));
        let tag = super::super::started().saturating_add(lag());
        bury(tag);
        assert!(dropped2.load(Ordering::SeqCst));
    }

    #[test]
    fn zero_bury_lag_disables_sweepfree_capture() {
        assert!(!enabled_for(None, 0));
        assert!(!enabled_for(Some("1"), 0));
        assert!(enabled_for(None, 64));
        assert!(enabled_for(Some("1"), 1));
        assert!(!enabled_for(Some("0"), 64));
        assert!(!enabled_for(Some("off"), 64));
    }

    #[test]
    fn flush_settled_drops_settled_batches_and_keeps_newer_submissions() {
        let settled_dropped = Arc::new(AtomicBool::new(false));
        let newer_dropped = Arc::new(AtomicBool::new(false));
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let base = super::super::started();
        {
            let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
            pending.push_back(Deferred {
                captured_at: base,
                tag: base.saturating_add(lag().max(1)),
                objects: vec![Retired(Box::new(Flag(Arc::clone(&settled_dropped))))],
            });
            pending.push_back(Deferred {
                captured_at: base.saturating_add(1),
                tag: base.saturating_add(1).saturating_add(lag().max(1)),
                objects: vec![Retired(Box::new(Flag(Arc::clone(&newer_dropped))))],
            });
            HAS_PENDING.store(true, Release);
        }
        assert!(!settled_dropped.load(Ordering::SeqCst));
        assert!(!newer_dropped.load(Ordering::SeqCst));

        // Settling at `base` drops the settled batch immediately (even though tag > base),
        // while keeping the post-settle submission (`base + 1`) safely alive.
        flush_settled(base);
        assert!(
            settled_dropped.load(Ordering::SeqCst),
            "flush_settled(base) must drop batches with captured_at <= base"
        );
        assert!(
            !newer_dropped.load(Ordering::SeqCst),
            "flush_settled(base) must keep batches with captured_at > base alive"
        );
        assert!(HAS_PENDING.load(Acquire), "HAS_PENDING must stay true while newer batches remain");

        flush_settled(base.saturating_add(1));
        assert!(
            newer_dropped.load(Ordering::SeqCst),
            "flush_settled(base + 1) must drop the remaining batch once settled"
        );
    }
}
