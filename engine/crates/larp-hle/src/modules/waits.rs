//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! The `LARP_WAIT_SPIN_US` setting lets title-imported non-alertable single-object waits poll briefly
//! before blocking; defaults to `0` (disabled; set `LARP_WAIT_SPIN_US=<us>` up to `200` to opt in).
//! Ported from MrEikka/jaxe & VictoryX-dev/Revive#106 (GPL-3.0-or-later).
#![allow(non_snake_case)]

use std::cell::OnceCell;
use std::hint::spin_loop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};

use crate::{HleModule, hle_export, runtime};

/// Reusable thread-local high-resolution waitable timer handle, closed on thread exit.
struct HighResTimer(HANDLE);

impl HighResTimer {
    fn new() -> Option<Self> {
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

    fn wait_100ns(&self, due_100ns: i64) -> bool {
        // SAFETY: `self.0` is a valid timer handle owned exclusively by this thread-local.
        unsafe {
            if SetWaitableTimer(self.0, &raw const due_100ns, 0, None, std::ptr::null(), 0) == 0 {
                return false;
            }
            host_wait_for_single_object(self.0, INFINITE) == WAIT_OBJECT_0
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `CreateWaitableTimerExW` and is owned by this wrapper.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

thread_local! {
    static HI_RES_TIMER: OnceCell<Option<HighResTimer>> = const { OnceCell::new() };
}

/// Parses `LARP_PRECISE_SLEEP` (default OFF; `1`/`on`/`true`/`yes` enables).
fn parse_precise_sleep(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

fn precise_sleep_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_precise_sleep(std::env::var("LARP_PRECISE_SLEEP").ok().as_deref());
        tracing::info!(
            on,
            "waits: high-resolution Sleep(1)/Sleep(2) waitable timer (LARP_PRECISE_SLEEP={})",
            if on { "1" } else { "0" }
        );
        on
    })
}

/// Relative 100-ns waitable-timer due time for short title `Sleep(1)` / `Sleep(2)`
/// calls so Windows never oversleeps past 1 ms / 2 ms (e.g. 5.9 ms `Sleep(1)` spikes)
/// while still yielding cleanly with zero busy-spin waste.
const fn precise_sleep_due_100ns(ms: u32) -> Option<i64> {
    match ms {
        1 => Some(-8_000),  // 0.8 ms
        2 => Some(-18_000), // 1.8 ms
        _ => None,
    }
}

fn wait_high_res_timer(due_100ns: i64) -> bool {
    HI_RES_TIMER
        .try_with(|cell| {
            cell.get_or_init(HighResTimer::new)
                .as_ref()
                .is_some_and(|timer| timer.wait_100ns(due_100ns))
        })
        .unwrap_or(false)
}

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0);
    larp_gpu::framewaits::title_sleep(place, ms, || {
        if precise_sleep_enabled()
            && let Some(due) = precise_sleep_due_100ns(ms)
            && wait_high_res_timer(due)
        {
            return;
        }
        // SAFETY: plain wait.
        unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
    });
}

/// Maximum spin window accepted from the environment. Longer windows
/// have already shown diminishing returns and can steal time from workers.
const MAX_WAIT_SPIN_US: u32 = 200;

/// Poll cadence while the title's wait is in its short spin window.
const WAIT_POLL_INTERVAL: Duration = Duration::from_micros(1);

/// Default spin window: `0` (disabled by default; opt in with `LARP_WAIT_SPIN_US`).
fn default_wait_spin_us(_logical_threads: usize) -> u32 {
    0
}

/// Parse the spin window, falling back to `default_us` when unset/empty and 0 on malformed values.
fn parse_wait_spin_us(raw: Option<&str>, default_us: u32) -> u32 {
    match raw {
        None => default_us.min(MAX_WAIT_SPIN_US),
        Some(value) if value.trim().is_empty() => default_us.min(MAX_WAIT_SPIN_US),
        Some(value) => value
            .trim()
            .parse::<u32>()
            .unwrap_or(0)
            .min(MAX_WAIT_SPIN_US),
    }
}

/// The spin window is fixed at module initialization, before title imports are resolved.
fn wait_spin_us() -> u32 {
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let logical = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(0);
        let default_us = default_wait_spin_us(logical);
        let raw = std::env::var("LARP_WAIT_SPIN_US").ok();
        let trimmed = raw.as_deref().map(str::trim);
        let requested = trimmed.and_then(|value| value.parse::<u32>().ok());
        let spin_us = parse_wait_spin_us(raw.as_deref(), default_us);

        if let Some(requested) = requested {
            if requested > MAX_WAIT_SPIN_US {
                tracing::warn!(
                    requested_us = requested,
                    max_us = MAX_WAIT_SPIN_US,
                    "LARP_WAIT_SPIN_US was clamped"
                );
            }
        } else if trimmed.is_some_and(|v| !v.is_empty()) {
            tracing::warn!("invalid LARP_WAIT_SPIN_US; wait polling remains disabled");
        }

        if spin_us != 0 {
            tracing::info!(
                spin_us,
                logical_threads = logical,
                "title wait polling enabled (non-alertable single-object waits; LARP_WAIT_SPIN_US=0 disables)"
            );
        }
        spin_us
    })
}

/// Poll a waitable object briefly before making the requested blocking wait.
///
/// A zero-timeout wait is not a peek: if the object is signaled, the call
/// performs the normal acquisition/auto-reset and that result belongs to
/// the caller. Only WAIT_TIMEOUT is safe to retry. If the object is signaled
/// after the last poll, it remains signaled for the final blocking wait.
///
/// A finite timeout can be extended by the spin window plus one in-flight poll;
/// INFINITE remains infinite because internal WAIT_TIMEOUT results are never returned.
#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, mut wait: impl FnMut(u32) -> u32) -> u32 {
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }

    let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
    let mut first_poll = true;
    loop {
        if !first_poll && Instant::now() >= deadline {
            break;
        }
        first_poll = false;

        let result = wait(0);
        if result != WAIT_TIMEOUT {
            return result;
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }

        let next_poll = now + WAIT_POLL_INTERVAL;
        while {
            let now = Instant::now();
            now < next_poll && now < deadline
        } {
            spin_loop();
        }
    }

    wait(timeout_ms)
}

/// Alertable waits are passed straight through so APC delivery remains exactly
/// the host API's responsibility.
#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }

    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

/// The title's WaitForSingleObject, with the optional poll-before-block path.
extern "system" fn WaitForSingleObject(handle: HANDLE, timeout_ms: u32) -> u32 {
    wait_with_spin(timeout_ms, wait_spin_us(), |timeout| unsafe {
        host_wait_for_single_object(handle, timeout)
    })
}

/// The title's WaitForSingleObjectEx; alertable waits are never polled.
extern "system" fn WaitForSingleObjectEx(handle: HANDLE, timeout_ms: u32, alertable: i32) -> u32 {
    wait_ex_with_spin(
        timeout_ms,
        wait_spin_us(),
        alertable,
        |timeout, alertable| unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) },
    )
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![hle_export!(Sleep)];
    // Do not install wait hooks at all unless explicitly enabled. The default
    // path therefore adds no per-wait branch or atomic read.
    if wait_spin_us() != 0 {
        exports.push(hle_export!(WaitForSingleObject));
        exports.push(hle_export!(WaitForSingleObjectEx));
    }

    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent,
    };

    #[test]
    fn spin_setting_defaults_to_zero_and_is_bounded() {
        assert_eq!(default_wait_spin_us(4), 0);
        assert_eq!(default_wait_spin_us(8), 0);
        assert_eq!(default_wait_spin_us(9), 0);
        assert_eq!(default_wait_spin_us(12), 0);
        assert_eq!(default_wait_spin_us(32), 0);

        assert_eq!(parse_wait_spin_us(None, 0), 0);
        assert_eq!(parse_wait_spin_us(Some(""), 0), 0);
        assert_eq!(parse_wait_spin_us(Some("0"), 50), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 "), 0), 50);
        assert_eq!(parse_wait_spin_us(Some("200"), 0), 200);
        assert_eq!(parse_wait_spin_us(Some("201"), 0), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("not-a-number"), 0), 0);
    }

    #[test]
    fn signaled_poll_result_is_returned_without_a_second_wait() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });

        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn zero_timeout_is_not_extended_by_the_spin_window() {
        let mut calls = Vec::new();
        let result = wait_with_spin(0, 50, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn disabled_spin_uses_the_original_timeout_once() {
        let mut calls = Vec::new();
        let result = wait_with_spin(17, 0, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [17]);
    }

    #[test]
    fn final_wait_keeps_the_callers_original_timeout() {
        for original_timeout in [17, u32::MAX] {
            let mut calls = Vec::new();
            let result = wait_with_spin(original_timeout, 1, |timeout| {
                calls.push(timeout);
                if timeout == 0 {
                    WAIT_TIMEOUT
                } else {
                    WAIT_OBJECT_0
                }
            });

            assert_eq!(result, WAIT_OBJECT_0);
            assert_eq!(calls.first(), Some(&0));
            assert_eq!(calls.last(), Some(&original_timeout));
        }
    }

    #[test]
    fn non_timeout_statuses_are_returned_without_retrying() {
        for status in [0x80, u32::MAX] {
            let mut calls = 0;
            let result = wait_with_spin(17, 50, |_| {
                calls += 1;
                status
            });

            assert_eq!(result, status);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn alertable_waits_bypass_polling() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_poll_consumes_the_signal_exactly_once() {
        // SAFETY: create and close an event owned by this test.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        // SAFETY: event is valid and owned by this test.
        assert_ne!(unsafe { SetEvent(event) }, 0);

        let result = wait_ex_with_spin(u32::MAX, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);

        // The successful poll was the caller's wait and consumed the auto-reset
        // signal; it must not be consumed a second time.
        // SAFETY: event remains valid until CloseHandle below.
        assert_eq!(
            unsafe { host_wait_for_single_object(event, 0) },
            WAIT_TIMEOUT
        );
        // SAFETY: close the handle created above.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn abandoned_mutex_result_is_returned_and_ownership_is_granted_once() {
        // SAFETY: create and close a mutex owned by this test.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, std::ptr::null()) };
        assert!(!mutex.is_null());

        let mutex_handle = mutex as usize;
        let owner = std::thread::spawn(move || {
            // SAFETY: the parent keeps the mutex handle open until this thread joins.
            assert_eq!(
                unsafe { host_wait_for_single_object(mutex_handle as HANDLE, u32::MAX) },
                WAIT_OBJECT_0
            );
            // Exiting while owning the mutex deliberately makes it abandoned.
        });
        owner.join().expect("mutex owner thread");

        let mut calls = Vec::new();
        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| {
            calls.push(timeout);
            // SAFETY: the mutex remains valid and is not owned by another thread.
            unsafe { host_wait_for_single_object_ex(mutex, timeout, alertable) }
        });

        assert_eq!(result, 0x80); // WAIT_ABANDONED_0
        assert_eq!(calls, [0]);
        // SAFETY: WAIT_ABANDONED granted ownership to this thread.
        assert_ne!(unsafe { ReleaseMutex(mutex) }, 0);
        // SAFETY: close the mutex created above.
        assert_ne!(unsafe { CloseHandle(mutex) }, 0);
    }

    #[test]
    fn signal_after_the_spin_window_is_seen_by_the_final_wait() {
        // SAFETY: create an event shared with the signaling test thread.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let signal_handle = event as usize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            // SAFETY: the parent keeps the event alive until this thread joins.
            assert_ne!(unsafe { SetEvent(signal_handle as HANDLE) }, 0);
        });

        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);
        signaler.join().expect("event signaler thread");

        // SAFETY: close the handle created above after the signaler has joined.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn precise_sleep_defaults_off_targets_1ms_and_2ms_only_and_waits_cleanly() {
        assert!(!parse_precise_sleep(None));
        assert!(!parse_precise_sleep(Some("")));
        for on in ["1", " 1 ", "on", "ON", "true", "TRUE", "yes", "YES"] {
            assert!(parse_precise_sleep(Some(on)), "{on:?}");
        }
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!parse_precise_sleep(Some(off)), "{off:?}");
        }

        assert_eq!(precise_sleep_due_100ns(0), None);
        assert_eq!(precise_sleep_due_100ns(1), Some(-8_000));
        assert_eq!(precise_sleep_due_100ns(2), Some(-18_000));
        assert_eq!(precise_sleep_due_100ns(3), None);
        assert_eq!(precise_sleep_due_100ns(16), None);

        // Exercise the thread-local high-res waitable timer and Drop cleanup on a worker thread.
        std::thread::spawn(|| {
            let started = Instant::now();
            let ok = wait_high_res_timer(-8_000);
            assert!(ok, "high-resolution waitable timer should succeed on Windows 10 1803+");
            assert!(started.elapsed() < Duration::from_millis(50));
        })
        .join()
        .expect("high-res timer thread");
    }
}
