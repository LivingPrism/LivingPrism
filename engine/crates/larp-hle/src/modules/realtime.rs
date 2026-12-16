//! Windows MMCSS `"Pro Audio"` scheduling membership for audio decoder and DSP
//! worker threads.
//!
//! Ported from Kelvaroq (`kelvaroq-hle/src/modules/media/realtime.rs` &
//! `realtime_host.rs`, GPL-3.0-or-later): dynamically resolves `avrt.dll`
//! (`AvSetMmThreadCharacteristicsW`, `AvRevertMmThreadCharacteristics`,
//! `AvSetMmThreadPriority`) from System32 so missing DLLs (e.g. minimal Wine)
//! degrade cleanly to plain `SetThreadPriority`, and uses an RAII [`Membership`]
//! guard so threads always revert cleanly on exit.
//!
//! Default ON; set `LARP_AUDIO_REALTIME=0` or `LARP_AUDIO_REALTIME=off` to disable.

use std::ffi::{OsStr, c_void};
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};

pub const TIME_CRITICAL: i32 = 15;
const ABOVE_NORMAL: i32 = 1;

/// Windows Multimedia Class Scheduler Service task name for low-latency audio.
pub const TASK: &str = "Pro Audio";

pub type JoinFn = unsafe extern "system" fn(*const u16, *mut u32) -> *mut c_void;
pub type LeaveFn = unsafe extern "system" fn(*mut c_void) -> i32;
#[allow(dead_code)]
pub type RankFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;

/// Parses an opt-out audio switch (`LARP_AUDIO_REALTIME`): default ON unless
/// `0`, `off`, `false`, or `no`.
pub fn switch_on(value: Option<&OsStr>) -> bool {
    !value.and_then(OsStr::to_str).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Priority chosen for the XMA decoder thread given `realtime` and optional
/// `LARP_XMA_PRIORITY` override (`-2..=2`).
pub fn decoder_priority(realtime: bool, asked: Option<&str>) -> i32 {
    match asked.and_then(|v| v.trim().parse::<i32>().ok()) {
        Some(p) => p.clamp(-2, 2),
        None if realtime => TIME_CRITICAL,
        None => ABOVE_NORMAL,
    }
}

/// Outcome of attempting to register the calling thread with MMCSS.
pub enum Joined {
    Member(Membership),
    Missing,
    Refused(Option<i32>),
}

/// RAII handle to an active MMCSS thread registration; reverts automatically
/// when the owning worker thread exits. Intentionally `!Send` / `!Sync` because
/// `AvRevertMmThreadCharacteristics` must run on the thread that joined.
pub struct Membership {
    handle: *mut c_void,
    leave: LeaveFn,
}

impl Membership {
    #[allow(dead_code)]
    pub fn set_rank(&self, set: RankFn, rank: i32) -> bool {
        // SAFETY: `self.handle` is a live MMCSS handle owned by this thread.
        unsafe { set(self.handle, rank) != 0 }
    }
}

impl Drop for Membership {
    fn drop(&mut self) {
        // SAFETY: `self.handle` came from `AvSetMmThreadCharacteristicsW` on
        // this thread and is reverted once on drop.
        unsafe { (self.leave)(self.handle) };
    }
}

/// Registers the calling thread with MMCSS `task` using `entry`, returning an
/// RAII [`Membership`] on success.
pub fn join(entry: Option<(JoinFn, LeaveFn)>, task: &str) -> Joined {
    let Some((join_fn, leave_fn)) = entry else {
        return Joined::Missing;
    };
    let name: Vec<u16> = task.encode_utf16().chain([0]).collect();
    let mut index = 0u32;
    // SAFETY: `name` is NUL-terminated UTF-16 and `index` is a valid out-pointer.
    let handle = unsafe { join_fn(name.as_ptr(), &mut index) };
    if handle.is_null() {
        Joined::Refused(std::io::Error::last_os_error().raw_os_error())
    } else {
        Joined::Member(Membership {
            handle,
            leave: leave_fn,
        })
    }
}

/// Whether MMCSS `"Pro Audio"` scheduling is enabled (`LARP_AUDIO_REALTIME`, default ON).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_on(std::env::var_os("LARP_AUDIO_REALTIME").as_deref());
        tracing::info!(
            on,
            "audio: MMCSS Pro Audio scheduling for audio decoder/DSP threads (LARP_AUDIO_REALTIME)"
        );
        on
    })
}

static JOINED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static MISSING_LOGGED: AtomicBool = AtomicBool::new(false);

fn avrt() -> Option<(JoinFn, LeaveFn)> {
    static AVRT: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    let (join_addr, leave_addr) = (*AVRT.get_or_init(|| {
        let found = crate::host::function("avrt.dll", "AvSetMmThreadCharacteristicsW").zip(
            crate::host::function("avrt.dll", "AvRevertMmThreadCharacteristics"),
        );
        if found.is_none() && !MISSING_LOGGED.swap(true, Relaxed) {
            tracing::warn!(
                "audio: avrt.dll MMCSS functions unavailable; audio threads keep Win32 thread priority"
            );
        }
        found
    }))?;
    // SAFETY: resolved System32 exports from `avrt.dll` with matching Win32 ABIs.
    Some(unsafe {
        (
            std::mem::transmute::<usize, JoinFn>(join_addr),
            std::mem::transmute::<usize, LeaveFn>(leave_addr),
        )
    })
}

/// Joins the calling audio worker thread to the Windows MMCSS `"Pro Audio"`
/// task, returning an RAII [`Membership`] guard to hold for the thread's loop.
/// Returns `None` cleanly if `LARP_AUDIO_REALTIME=0`/`off`, `avrt.dll` is
/// absent, or MMCSS declines registration.
pub fn join_pro_audio(who: &'static str) -> Option<Membership> {
    if !enabled() {
        return None;
    }
    match join(avrt(), TASK) {
        Joined::Member(member) => {
            if JOINED.fetch_add(1, Relaxed) < 16 {
                tracing::info!(
                    thread = who,
                    task = TASK,
                    "audio: worker thread joined MMCSS Pro Audio"
                );
            }
            Some(member)
        }
        Joined::Missing => None,
        Joined::Refused(error) => {
            if REFUSED.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    thread = who,
                    ?error,
                    "audio: MMCSS refused a worker thread; keeping Win32 priority"
                );
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize};

    #[test]
    fn switch_and_decoder_priority_honor_defaults_and_overrides() {
        assert!(switch_on(None));
        assert!(switch_on(Some(OsStr::new("1"))));
        assert!(switch_on(Some(OsStr::new("on"))));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!switch_on(Some(OsStr::new(off))), "{off:?}");
        }

        assert_eq!(decoder_priority(true, None), TIME_CRITICAL);
        assert_eq!(decoder_priority(false, None), ABOVE_NORMAL);
        assert_eq!(decoder_priority(true, Some("0")), 0);
        assert_eq!(decoder_priority(true, Some(" 2 ")), 2);
        assert_eq!(decoder_priority(true, Some("99")), 2);
        assert_eq!(decoder_priority(false, Some("-9")), -2);
        assert_eq!(decoder_priority(true, Some("bogus")), TIME_CRITICAL);
    }

    #[test]
    fn membership_joins_sets_rank_and_reverts_cleanly_on_drop() {
        static LEFT: AtomicUsize = AtomicUsize::new(0);
        static LAST_RANK: AtomicI32 = AtomicI32::new(i32::MIN);
        static SEEN_UTF16_LEN: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn fake_join(name: *const u16, idx: *mut u32) -> *mut c_void {
            // SAFETY: `join` passes a NUL-terminated UTF-16 slice and valid `idx`.
            let mut len = 0usize;
            while unsafe { *name.add(len) } != 0 {
                len += 1;
            }
            SEEN_UTF16_LEN.store(len, Relaxed);
            unsafe { *idx = 7 };
            0x1234usize as *mut c_void
        }
        unsafe extern "system" fn fake_join_refused(_name: *const u16, _idx: *mut u32) -> *mut c_void {
            std::ptr::null_mut()
        }
        unsafe extern "system" fn fake_leave(handle: *mut c_void) -> i32 {
            assert_eq!(handle as usize, 0x1234usize);
            LEFT.fetch_add(1, Relaxed);
            1
        }
        unsafe extern "system" fn fake_rank(handle: *mut c_void, rank: i32) -> i32 {
            assert_eq!(handle as usize, 0x1234usize);
            LAST_RANK.store(rank, Relaxed);
            1
        }

        assert!(matches!(join(None, TASK), Joined::Missing));
        assert!(matches!(
            join(Some((fake_join_refused, fake_leave)), TASK),
            Joined::Refused(_)
        ));
        assert_eq!(LEFT.load(Relaxed), 0);

        {
            let Joined::Member(member) = join(Some((fake_join, fake_leave)), TASK) else {
                panic!("expected Joined::Member");
            };
            assert_eq!(SEEN_UTF16_LEN.load(Relaxed), TASK.len());
            assert!(member.set_rank(fake_rank, 1));
            assert_eq!(LAST_RANK.load(Relaxed), 1);
            assert_eq!(LEFT.load(Relaxed), 0);
        }
        assert_eq!(LEFT.load(Relaxed), 1, "Drop must call AvRevertMmThreadCharacteristics once");
    }
}
