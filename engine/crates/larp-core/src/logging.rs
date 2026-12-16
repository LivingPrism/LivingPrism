//! One tracing setup for every binary.
//!
//! Filter with `LARP_LOG` (falls back to `RUST_LOG`), e.g.
//! `LARP_LOG=larp_loader=trace,info`. A plain release build logs info
//! and above whatever the filter asks for; a build with the `diagnostics`
//! feature can log every level and by default logs the layer's own debug
//! lines too.
//!
//! Set `LARP_LOG_FILE` to an absolute path to mirror the same events to a
//! plain-text file, replacing the previous run's log.
//! Set `LARP_SYNC_LOG=1` to write each event synchronously for debugging.
//!
//! # Levels
//!
//! - `error`: something failed and has consequences the layer cannot
//!   cover (the device is removed, a call with no fallback fails).
//! - `warn`: something went wrong or is not supported and the layer fell
//!   back in a way that may show (a feature refused, a file missing, a view
//!   left null). Once per kind, with a count if it repeats; never for an
//!   expected event.
//! - `info`, what a release build shows: what is running (build, console,
//!   title, device, the settings and switches in effect, the upscaler),
//!   milestones (the world is running, the title exited), and the periodic
//!   frame line with the presents' timing. A few dozen lines at the start,
//!   then a few lines each report.
//! - `debug`, what a diagnostics build shows: the periodic reports of
//!   counters, once-per-kind notes, the debugging switches' states, and
//!   events that come at most a few hundred times a run.
//! - `trace`: one line per object, call or frame beyond that; shown only
//!   when `LARP_LOG` asks for it.
//!
//! # Form
//!
//! - A message starts with its subject and a colon (`copy queue: ...`,
//!   `pipelines: ...`): the thing it is about, in plain words, not the
//!   module, which the target already names.
//! - Then what happened, in plain words. A report says what it counts and
//!   over what (`per frame`, `since the last line`).
//! - Every number has a label and a unit (`sent 12.3 MB/frame`,
//!   `waited 0.4 ms`); identifiers are fields (`hash=...`).
//! - No history and no commentary: no "as before", run names, or why the
//!   code is as it is. That is for comments.
//! - A count that shows a wrong premise when it is not 0 says `expected 0`.
//! - A long report continues on lines indented two spaces; no line much
//!   past 200 characters.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// The filter without `LARP_LOG`: info, and in a diagnostics build the
/// debug lines of the layer's own crates (every target starting `larp`).
const DEFAULT: &str = if cfg!(feature = "diagnostics") {
    "info,larp=debug"
} else {
    "info"
};

const QUEUE_CAP: usize = 1024;
const BATCH_SIZE: usize = 64;
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const ERROR_TIMEOUT: Duration = Duration::from_millis(250);

static ACTIVE_TX: OnceLock<Arc<Queue>> = OnceLock::new();

/// Drain events submitted before this call. A stalled pipe must not trap a
/// panic hook or prevent process exit. Never call this in an SEH handler.
pub fn flush() {
    if let Some(queue) = ACTIVE_TX.get()
        && queue.submitted.load(Ordering::Relaxed) & DIRECT_MODE == 0
    {
        queue.flush(FLUSH_TIMEOUT);
    }
}

/// Stop queueing and give the worker one flush deadline to finish.
pub fn shutdown() {
    if let Some(queue) = ACTIVE_TX.get() {
        queue.shutdown(FLUSH_TIMEOUT);
    }
}

/// Best effort for native crash handlers. Never allocates, locks, or sends.
pub fn wait_drained_lockfree(max_ms: u64) {
    if let Some(queue) = ACTIVE_TX.get() {
        queue.wait_drained(Duration::from_millis(max_ms.min(150)));
    }
}

/// Thread ID of the async log writer so `end_other_threads` never terminates it
/// while it holds the stdio lock.
#[cfg(windows)]
pub fn worker_thread_id() -> Option<u32> {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetThreadId(thread: RawHandle) -> u32;
    }
    let worker = ACTIVE_TX.get()?.worker.0.as_ref()?;
    // SAFETY: the global queue owns the live handle for the process lifetime.
    Some(unsafe { GetThreadId(worker.as_raw_handle()) })
}

enum LogMsg {
    Line(Vec<u8>),
    Error(Arc<Mutex<Option<Vec<u8>>>>),
    Flush(SyncSender<()>),
}

const DIRECT_MODE: u64 = 1 << 63;

thread_local! {
    static DIRECT_STDERR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Queue {
    tx: SyncSender<LogMsg>,
    dropped: Arc<AtomicU64>,
    submitted: AtomicU64,
    written: Arc<AtomicU64>,
    worker: ShutdownGuard,
}

struct ShutdownGuard(Option<JoinHandle<()>>);

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            let _ = worker.join();
        }
    }
}

impl Queue {
    fn start(stderr: impl Write + Send + 'static, file: Option<Arc<File>>) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(QUEUE_CAP);
        let dropped = Arc::new(AtomicU64::new(0));
        let count = dropped.clone();
        let written = Arc::new(AtomicU64::new(0));
        let completed = written.clone();
        let worker = thread::Builder::new()
            .name("larp-log".into())
            .spawn(move || {
                drain(rx, &count, &completed, stderr, file.as_deref());
            })?;
        Ok(Self {
            tx,
            dropped,
            submitted: AtomicU64::new(0),
            written,
            worker: ShutdownGuard(Some(worker)),
        })
    }

    fn reserve(&self) -> bool {
        self.submitted
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n & DIRECT_MODE == 0).then_some(n + 1)
            })
            .is_ok()
    }

    fn enqueue_line(&self, buf: Vec<u8>) {
        if self.tx.try_send(LogMsg::Line(buf)).is_err() {
            self.submitted.fetch_sub(1, Ordering::Relaxed);
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn wait_drained(&self, timeout: Duration) -> bool {
        let mut target = self.submitted.load(Ordering::Relaxed) & !DIRECT_MODE;
        let start = Instant::now();
        while self.written.load(Ordering::Relaxed) < target {
            if start.elapsed() >= timeout {
                return false;
            }
            thread::yield_now();
            target = target.min(self.submitted.load(Ordering::Relaxed) & !DIRECT_MODE);
        }
        true
    }

    fn shutdown(&self, timeout: Duration) {
        if self.submitted.fetch_or(DIRECT_MODE, Ordering::Relaxed) & DIRECT_MODE == 0 {
            DIRECT_STDERR.set(self.wait_drained(timeout));
        }
    }

    fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let (ack, done) = mpsc::sync_channel(1);
        let mut msg = LogMsg::Flush(ack);
        loop {
            match self.tx.try_send(msg) {
                Ok(()) => {
                    return done
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                        .is_ok();
                }
                Err(TrySendError::Full(retry)) if Instant::now() < deadline => {
                    msg = retry;
                    thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return false,
            }
        }
    }
}

fn open_log(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    File::create(path)
}

struct AsyncMakeWriter {
    queue: Option<Arc<Queue>>,
    file: Option<Arc<File>>,
}

impl AsyncMakeWriter {
    fn new(path: Option<&Path>) -> Self {
        let file = path
            .filter(|path| !path.as_os_str().is_empty())
            .and_then(|path| match open_log(path) {
                Ok(file) => Some(Arc::new(file)),
                Err(error) => {
                    eprintln!("logging: cannot open {path:?}: {error}, continuing with stderr");
                    None
                }
            });
        let queue = if crate::switch::on("LARP_SYNC_LOG") {
            None
        } else {
            match Queue::start(io::stderr(), file.clone()) {
                Ok(queue) => Some(Arc::new(queue)),
                Err(error) => {
                    eprintln!("logging: cannot start worker: {error}, continuing synchronously");
                    None
                }
            }
        };
        Self { queue, file }
    }

    fn write_file(&self, buf: &[u8]) {
        if let Some(mut file) = self.file.as_deref() {
            let _ = file.write_all(plain_text(buf, &mut Vec::new()));
        }
    }

    fn direct(&self, buf: &[u8]) {
        self.write_file(buf);
        let _ = io::stderr().write_all(buf);
    }

    fn submit(&self, buf: Vec<u8>, urgent: bool) {
        let Some(queue) = &self.queue else {
            return self.direct(&buf);
        };
        if !queue.reserve() {
            return if DIRECT_STDERR.get() {
                self.direct(&buf)
            } else {
                self.write_file(&buf)
            };
        }
        if !urgent {
            queue.enqueue_line(buf);
            return;
        }
        let pending = Arc::new(Mutex::new(Some(buf)));
        let queued = queue.tx.try_send(LogMsg::Error(pending.clone())).is_ok();
        if !queued || !queue.flush(ERROR_TIMEOUT) {
            let buf = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(buf) = buf {
                self.write_file(&buf);
                queue.submitted.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

impl<'a> MakeWriter<'a> for AsyncMakeWriter {
    type Writer = LineWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        LineWriter {
            output: self,
            buf: Vec::with_capacity(256),
            urgent: false,
        }
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        let mut writer = self.make_writer();
        writer.urgent = *meta.level() == tracing::Level::ERROR;
        writer
    }
}

struct LineWriter<'a> {
    output: &'a AsyncMakeWriter,
    buf: Vec<u8>,
    urgent: bool,
}

impl Write for LineWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buf.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter<'_> {
    fn drop(&mut self) {
        self.output
            .submit(std::mem::take(&mut self.buf), self.urgent);
    }
}

fn plain_text<'a>(mut line: &'a [u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
    if !line.contains(&0x1b) {
        return line;
    }
    scratch.clear();
    while let Some(at) = line.iter().position(|&b| b == 0x1b) {
        scratch.extend_from_slice(&line[..at]);
        line = &line[at + 1..];
        if let Some(params) = line.strip_prefix(b"[") {
            let n = params
                .iter()
                .take_while(|&&b| b.is_ascii_digit() || matches!(b, b';' | b':'))
                .count();
            if params.get(n) == Some(&b'm') {
                line = &params[n + 1..];
                continue;
            }
        }
        scratch.push(0x1b);
    }
    scratch.extend_from_slice(line);
    scratch
}

fn drain(
    rx: Receiver<LogMsg>,
    dropped: &AtomicU64,
    written: &AtomicU64,
    stderr: impl Write,
    file: Option<&File>,
) {
    let mut stderr = BufWriter::new(stderr);
    let mut file = file.map(BufWriter::new);
    let mut scratch = Vec::new();
    loop {
        let first = rx.recv().ok();
        let closed = first.is_none();
        let mut ack = None;
        let mut events = 0;
        for msg in first.into_iter().chain(rx.try_iter()).take(BATCH_SIZE) {
            let line = match msg {
                LogMsg::Line(buf) => {
                    events += 1;
                    buf
                }
                LogMsg::Error(pending) => {
                    let Some(buf) = pending.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                        continue;
                    };
                    events += 1;
                    if let Some(file) = &mut file {
                        let _ = file.write_all(plain_text(&buf, &mut scratch));
                        let _ = file.flush();
                    }
                    let _ = stderr.write_all(&buf);
                    break;
                }
                LogMsg::Flush(done) => {
                    ack = Some(done);
                    break;
                }
            };
            if let Some(file) = &mut file {
                let _ = file.write_all(plain_text(&line, &mut scratch));
            }
            let _ = stderr.write_all(&line);
        }
        let count = dropped.swap(0, Ordering::Relaxed);
        if count != 0 {
            let notice = format!("[logging: dropped {count} events while output was slow]\n");
            if let Some(file) = &mut file {
                let _ = file.write_all(notice.as_bytes());
            }
            let _ = stderr.write_all(notice.as_bytes());
        }
        if let Some(file) = &mut file {
            let _ = file.flush();
        }
        let _ = stderr.flush();
        written.fetch_add(events, Ordering::Relaxed);
        if let Some(done) = ack {
            let _ = done.send(());
        }
        if closed {
            return;
        }
    }
}

fn with_writer(
    filter: EnvFilter,
    writer: AsyncMakeWriter,
) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::registry().with(CAP).with(filter).with(
        tracing_subscriber::fmt::layer()
            .with_target(true)
            .with_writer(writer),
    )
}

pub fn init() {
    let filter = filter(
        std::env::var("LARP_LOG").ok(),
        std::env::var("RUST_LOG").ok(),
    );
    let path = std::env::var_os("LARP_LOG_FILE");
    let writer = AsyncMakeWriter::new(path.as_deref().map(Path::new));
    let queue = writer.queue.clone();
    if with_writer(filter, writer).try_init().is_ok()
        && let Some(queue) = queue
    {
        let _ = ACTIVE_TX.set(queue);
    }
}

/// The filter `LARP_LOG`'s value asks for, else `RUST_LOG`'s, else
/// [`DEFAULT`]. Surrounding whitespace goes, as cmd keeps it (`set
/// LARP_LOG=info && ...` stores `"info "`, which the filter would read as a
/// target named `info `), and an empty value is as unset (the filter reads
/// it as no level at all, not even errors).
fn filter(larp: Option<String>, rust: Option<String>) -> EnvFilter {
    [larp, rust]
        .into_iter()
        .flatten()
        .map(|v| v.trim().to_owned())
        .find(|v| !v.is_empty())
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT))
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT, filter};
    use tracing_subscriber::filter::LevelFilter;

    fn read(larp: Option<&str>, rust: Option<&str>) -> String {
        filter(larp.map(str::to_owned), rust.map(str::to_owned)).to_string()
    }

    #[test]
    fn an_empty_value_is_as_unset() {
        assert_eq!(read(Some(""), None), DEFAULT);
        assert_eq!(read(Some("  "), None), DEFAULT);
        assert_eq!(read(Some(""), Some("warn")), "warn");
        let off = filter(Some(String::new()), None).max_level_hint();
        assert_ne!(
            off,
            Some(LevelFilter::OFF),
            "an empty LARP_LOG must not silence every line"
        );
    }

    #[test]
    fn the_spaces_cmd_keeps_are_not_part_of_the_filter() {
        assert_eq!(read(Some("info "), None), "info");
        assert_eq!(
            read(Some("larp_loader=trace,info "), None),
            "larp_loader=trace,info"
        );
        assert_eq!(read(None, Some(" debug\r")), "debug");
    }

    #[test]
    fn larp_log_wins_over_rust_log() {
        assert_eq!(read(Some("warn"), Some("trace")), "warn");
        assert_eq!(read(None, Some("trace")), "trace");
        assert_eq!(read(None, None), DEFAULT);
    }
}
