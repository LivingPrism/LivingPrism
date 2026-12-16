//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Condvar, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;

/// The piece a buffer of `size` bytes takes (whole 64 KiB steps); `None`
/// where it is larger than [`MOST`] (the caller commits it).
fn piece_len(size: u64) -> Option<u64> {
    let len = size.max(1).next_multiple_of(STEP);
    (len <= MOST).then_some(len)
}
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// A heap's size for [`Kind::CardTilesFixed`]. Port of the standalone
/// fixed-heap sizing of upstream project PR #5692 (`15e0c686`): ray tracing's
/// 64 KiB structure tiles and 1 MiB positions' pool chunks never move, so
/// giving them 4 MiB card heaps of their own keeps them from pinning
/// 64–128 MiB frame-buffer card heaps open.
const FIXED_TILE_HEAP: u64 = 4 << 20;

/// A heap's size on a card with under [`SMALL_CARD`] of its own memory
/// (upstream project PR #5691).
const SMALL_CARD_HEAP: u64 = 64 << 20;
const SMALL_CARD: u64 = 10 << 30;

/// The heap size for a card of `dedicated` bytes of its own memory (0:
/// unknown). (upstream project PR #5691.)
fn heap_size_for(dedicated: u64) -> u64 {
    if dedicated != 0 && dedicated < SMALL_CARD { SMALL_CARD_HEAP } else { HEAP }
}

/// The heaps' size for the run, by the adapter's memory at the first heap.
/// (upstream project PR #5691.)
fn heap_size() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if let Some(&size) = SIZE.get() {
        return size;
    }
    // Before the host is made the default, not kept: each heap keeps its own size.
    let Some(host) = crate::host::host_if_initialized() else { return HEAP };
    *SIZE.get_or_init(|| heap_size_for(host.adapter_memory()))
}

/// The size of a new heap of `kind`: [`FIXED_TILE_HEAP`] for tiles that
/// never move, else [`heap_size`] (smaller on a card under [`SMALL_CARD`]).
fn heap_size_of(kind: Kind) -> u64 {
    match kind {
        Kind::CardTilesFixed => FIXED_TILE_HEAP,
        _ => heap_size(),
    }
}

/// Where a buffer's memory is and how it is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// The card's memory for [`Tiles`] of chunks that never move: ray
    /// tracing's structures and positions' pool (`crate::sparse`), in heaps
    /// of [`FIXED_TILE_HEAP`] apart from the buffers a frame makes
    /// (upstream project #5692). Chosen by [`tiles`] only; callers ask for [`Kind::Card`].
    CardTilesFixed = 4,
}

/// How many [`Kind`]s there are.
const KINDS: usize = 5;

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self.on_card() { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }

    /// Whether its heaps are in the card's own memory.
    fn on_card(self) -> bool {
        matches!(self, Kind::Card | Kind::CardTilesFixed)
    }
}

struct Heap {
    heap: ID3D12Heap,
    /// Its size ([`heap_size_of`] its kind).
    size: u64,
    free: Free,
    /// When this heap last became completely empty (`crate::host::now_ms()`),
    /// cleared immediately when a piece is taken out of it again.
    empty_since: Option<u64>,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free.empty(self.size)
    }
}

/// A heap's free pieces, apart from the heap (no device needed to test them).
struct Free {
    /// Offset to length, none touching another.
    pieces: BTreeMap<u64, u64>,
    /// Their bytes.
    bytes: u64,
}

impl Free {
    /// A new heap of `size` bytes whose first piece, `len` bytes at 0, is taken.
    fn first_taken(size: u64, len: u64) -> Free {
        let mut pieces = BTreeMap::new();
        if size > len {
            pieces.insert(len, size - len);
        }
        Free {
            pieces,
            bytes: size - len,
        }
    }

    /// The first free piece at least `len` long: its offset and length.
    fn fit(&self, len: u64) -> Option<(u64, u64)> {
        self.pieces
            .iter()
            .find(|&(_, &n)| n >= len)
            .map(|(&at, &n)| (at, n))
    }

    /// `len` bytes taken from the front of the free piece of `n` at `at` ([`Free::fit`]'s).
    fn take(&mut self, at: u64, n: u64, len: u64) {
        self.pieces.remove(&at);
        if n > len {
            self.pieces.insert(at + len, n - len);
        }
        self.bytes -= len;
    }

    /// A piece free again: joined with the free pieces beside it.
    fn give_back(&mut self, mut at: u64, mut len: u64) {
        self.bytes += len;
        if let Some((&before, &n)) = self.pieces.range(..at).next_back()
            && before + n == at
        {
            self.pieces.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.pieces.get(&(at + len)) {
            self.pieces.remove(&(at + len));
            len += n;
        }
        self.pieces.insert(at, len);
    }

    /// Every piece of a heap of `size` bytes is free.
    fn empty(&self, size: u64) -> bool {
        self.bytes == size
    }
}

/// Back-off after a failed 128 MiB `CreateHeap`, so transient VRAM/RAM
/// pressure temporarily falls back to committed buffers without permanently
/// disabling placed-buffer pooling for the rest of the session.
const REFUSE_COOLDOWN: Duration = Duration::from_secs(5);

/// Cooldown state after a `CreateHeap` failure.
#[derive(Default)]
struct Refusal {
    at: Option<Instant>,
    warned: bool,
}

impl Refusal {
    const fn new() -> Self {
        Self { at: None, warned: false }
    }

    /// Whether new `CreateHeap` attempts are suppressed at `now`.
    fn active(&self, now: Instant) -> bool {
        self.at.is_some_and(|at| now.saturating_duration_since(at) < REFUSE_COOLDOWN)
    }

    /// Records a `CreateHeap` failure at `now`; returns `true` only on the
    /// first refusal of this pool (for a one-time warning).
    fn record(&mut self, now: Instant) -> bool {
        self.at = Some(now);
        !std::mem::replace(&mut self.warned, true)
    }

    /// Clears the cooldown (after a successful `CreateHeap` or immediately
    /// after releasing a heap back to the host).
    fn reset(&mut self) {
        self.at = None;
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    /// Cooldown after a failed `CreateHeap` (transient OOM).
    refusal: Refusal,
}

impl Pool {
    fn refusal_active(&self, now: Instant) -> bool {
        self.refusal.active(now)
    }

    fn record_refusal(&mut self, now: Instant) -> bool {
        self.refusal.record(now)
    }

    fn clear_refusal(&mut self) {
        self.refusal.reset();
    }
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

static POOLS: Mutex<[Pool; KINDS]> =
    Mutex::new([const { Pool { heaps: Vec::new(), refusal: Refusal::new() } }; KINDS]);

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; KINDS]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

// Adapted from iPixzl/kovak's upload burst handling while preserving
// LivingPrism's five independent heap kinds, variable sizes, CREATE_NOT_ZEROED,
// OOM refusal cooldown, residency priorities, and card pressure policy.
static GROWTH: [Mutex<()>; KINDS] = [const { Mutex::new(()) }; KINDS];
// Foreground uploads and the speculative worker share one bounded gate.
// It is independent of the texture arena, which itself needs upload heaps.
static UPLOAD_GROWTH: crate::refill::Refill = crate::refill::Refill::new();
const UPLOAD_WAIT: Duration = Duration::from_secs(2);
const UPLOAD_LIMIT: usize = 8;
const UPLOAD_IDLE_MS: u64 = 10_000;
static PRESSURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn needs_room(pool: &Pool) -> bool {
    !pool.refusal_active(Instant::now())
        && !PRESSURE.load(Ordering::Relaxed)
        && pool
            .heaps
            .iter()
            .flatten()
            .flat_map(|h| h.free.pieces.values())
            .map(|n| n / MOST)
            .sum::<u64>()
            < 2
}

fn request_growth(device: &ID3D12Device) {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let device = device.clone();
        let work = move || {
            while rx.recv().is_ok() {
                let Some(_growth) = UPLOAD_GROWTH.begin(UPLOAD_WAIT) else { continue };
                let needed = needs_room(&pools()[Kind::Upload as usize]);
                if needed {
                    let _ = grow(&device, Kind::Upload, 0);
                }
            }
        };
        std::thread::Builder::new()
            .name("larp-upload-heaps".into())
            .spawn(work)
            .ok()
            .map(|_| tx)
    });
    if let Some(tx) = worker {
        let _ = tx.try_send(());
    }
}

fn trim_upload(empty: usize, since: Option<u64>, now: u64, pressure: bool) -> bool {
    pressure || (empty > 2 && since.is_some_and(|t| now.saturating_sub(t) >= UPLOAD_IDLE_MS))
}

fn upload_pressure(uma: bool, [own_budget, own_used, shared_budget, shared_used]: [u64; 4]) -> bool {
    let shared_high = shared_budget > 0 && shared_used > shared_budget / 4 * 3;
    if uma {
        shared_high || (own_budget > 0 && own_used > own_budget / 4 * 3)
    } else {
        shared_high
    }
}

/// Trim one cold spare per tick, or all empty uploads under memory pressure.
/// Freeing a heap can enter the driver, so release after unlocking the table.
pub(crate) fn second() {
    if !crate::perf_flags::upload_heap_retain() && !crate::perf_flags::heap_grow_one() {
        return;
    }
    let pressure = crate::host::host_if_initialized()
        .and_then(|h| h.video_memory())
        .is_some_and(|mem| upload_pressure(crate::host::uma_opt(), mem));
    PRESSURE.store(pressure, Ordering::Relaxed);
    if !crate::perf_flags::upload_heap_retain() {
        return;
    }
    let now = crate::host::now_ms();
    let mut retired = Vec::new();
    {
        let mut pools = pools();
        let pool = &mut pools[Kind::Upload as usize];
        let empty = pool.heaps.iter().flatten().filter(|h| h.empty()).count();
        for slot in &mut pool.heaps {
            if slot
                .as_ref()
                .is_some_and(|h| h.empty() && trim_upload(empty, h.empty_since, now, pressure))
            {
                retired.extend(slot.take());
                if !pressure {
                    break;
                }
            }
        }
    }
    if !retired.is_empty() {
        retire_heaps_async(Kind::Upload, retired);
    }
}

/// Maximum pending + in-flight bytes buffered on the background
/// `larp-heap-release` thread before falling back to synchronous `drop(heap)`.
/// Prevents 15-40 ms world-streaming frame hitches while bounding deferred
/// VRAM/RAM teardown tightly to 256 MiB.
const ASYNC_RELEASE_CAP_BYTES: u64 = 256 << 20;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

struct PendingRelease {
    kind: Kind,
    heap: Heap,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for PendingRelease {}

struct ReleaseQueue<T = PendingRelease> {
    items: VecDeque<T>,
    /// Queued + currently-dropping heap bytes on `larp-heap-release`.
    pending_bytes: u64,
    active: bool,
    closed: bool,
}

impl<T> ReleaseQueue<T> {
    const fn new() -> Self {
        Self {
            items: VecDeque::new(),
            pending_bytes: 0,
            active: false,
            closed: false,
        }
    }
}

static RELEASE_QUEUE: Mutex<ReleaseQueue> = Mutex::new(ReleaseQueue::new());
static RELEASE_WAKE: Condvar = Condvar::new();
static RELEASE_DRAINED: Condvar = Condvar::new();
static RELEASE_CLOSED: AtomicBool = AtomicBool::new(false);

fn parse_heap_release_thread(val: Option<&str>) -> bool {
    let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    !matches!(
        raw.to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// Whether empty 64–128 MiB `ID3D12Heap` teardowns offload to the dedicated
/// `larp-heap-release` thread (`LARP_HEAP_RELEASE_THREAD`, default ON).
fn heap_release_thread_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_heap_release_thread(
            std::env::var("LARP_HEAP_RELEASE_THREAD").ok().as_deref(),
        );
        if !on {
            tracing::info!("heaps: async heap release thread disabled (LARP_HEAP_RELEASE_THREAD=0)");
        }
        on
    })
}

fn should_release_async(
    size: u64,
    pending_bytes: u64,
    cap_bytes: u64,
    under_pressure: bool,
    closed: bool,
) -> bool {
    !closed && !under_pressure && pending_bytes.saturating_add(size) <= cap_bytes
}

fn under_release_pressure(kind: Kind) -> bool {
    if PRESSURE.load(Ordering::Relaxed) {
        return true;
    }
    if kind.on_card() {
        return crate::cardmem::figures().is_some_and(|f| f.used > f.budget);
    }
    false
}

fn ensure_release_worker() -> bool {
    static WORKER: OnceLock<bool> = OnceLock::new();
    *WORKER.get_or_init(|| {
        let spawned = std::thread::Builder::new()
            .name("larp-heap-release".into())
            .spawn(|| {
                // Keep background WDDM unmaps below active render/submit threads.
                // SAFETY: `GetCurrentThread` returns a valid pseudo-handle.
                unsafe {
                    windows_sys::Win32::System::Threading::SetThreadPriority(
                        windows_sys::Win32::System::Threading::GetCurrentThread(),
                        windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL,
                    );
                }
                let mut q = RELEASE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    let Some(job) = q.items.pop_front() else {
                        if q.closed {
                            RELEASE_DRAINED.notify_all();
                            break;
                        }
                        q = RELEASE_WAKE.wait(q).unwrap_or_else(|e| e.into_inner());
                        continue;
                    };
                    let size = job.heap.size;
                    q.active = true;
                    drop(q);
                    // Drop `ID3D12Heap` completely outside `RELEASE_QUEUE` and `POOLS`.
                    release_card_heap(job.kind, Some(job.heap));
                    q = RELEASE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    q.pending_bytes = q.pending_bytes.saturating_sub(size);
                    q.active = false;
                    if q.items.is_empty() {
                        RELEASE_DRAINED.notify_all();
                    }
                }
            });
        match spawned {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "heaps: failed to spawn larp-heap-release thread; releasing synchronously");
                RELEASE_CLOSED.store(true, Ordering::Release);
                let mut q = RELEASE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                q.closed = true;
                false
            }
        }
    })
}

fn retire_items_in<T>(
    closed_flag: &AtomicBool,
    queue: &Mutex<ReleaseQueue<T>>,
    wake: &Condvar,
    pressure: bool,
    cap_bytes: u64,
    ensure_worker: impl FnOnce() -> bool,
    items: Vec<(u64, T)>,
    mut release_now: impl FnMut(T),
) {
    if items.is_empty() {
        return;
    }
    if pressure || closed_flag.load(Ordering::Acquire) || !ensure_worker() {
        for (_, item) in items {
            release_now(item);
        }
        return;
    }
    let mut sync_fallback = Vec::new();
    {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        let mut pushed = false;
        for (size, item) in items {
            if should_release_async(size, q.pending_bytes, cap_bytes, false, q.closed) {
                q.pending_bytes = q.pending_bytes.saturating_add(size);
                q.items.push_back(item);
                pushed = true;
            } else {
                sync_fallback.push(item);
            }
        }
        if pushed {
            wake.notify_one();
        }
    }
    for item in sync_fallback {
        release_now(item);
    }
}

fn shutdown_drain_in<T>(
    closed_flag: &AtomicBool,
    queue: &Mutex<ReleaseQueue<T>>,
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
                "heaps: timed out draining larp-heap-release on shutdown"
            );
            break;
        }
        let (guard, _) = drained
            .wait_timeout(q, rem)
            .unwrap_or_else(|e| e.into_inner());
        q = guard;
    }
}

/// Offloads `ID3D12Heap` teardown to the dedicated `larp-heap-release` thread
/// when below [`ASYNC_RELEASE_CAP_BYTES`] and not under memory pressure;
/// otherwise releases synchronously on the calling thread.
///
/// Must NEVER be called while holding `POOLS`.
fn retire_heaps_async(kind: Kind, heaps: Vec<Heap>) {
    let items: Vec<(u64, PendingRelease)> = heaps
        .into_iter()
        .map(|heap| (heap.size, PendingRelease { kind, heap }))
        .collect();
    retire_items_in(
        &RELEASE_CLOSED,
        &RELEASE_QUEUE,
        &RELEASE_WAKE,
        !heap_release_thread_on() || under_release_pressure(kind),
        ASYNC_RELEASE_CAP_BYTES,
        ensure_release_worker,
        items,
        |job| release_card_heap(job.kind, Some(job.heap)),
    );
}

/// Synchronously flushes any empty `ID3D12Heap`s currently queued on
/// `larp-heap-release` (without permanently closing the worker) so commit
/// returns to WDDM immediately on an `E_OUTOFMEMORY` retry.
///
/// Must NEVER be called while holding `POOLS`.
pub(crate) fn drain_pending_releases() {
    let stolen: Vec<PendingRelease> = {
        let mut q = RELEASE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(q.items.len());
        while let Some(job) = q.items.pop_front() {
            q.pending_bytes = q.pending_bytes.saturating_sub(job.heap.size);
            out.push(job);
        }
        out
    };
    for job in stolen {
        release_card_heap(job.kind, Some(job.heap));
    }
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut q = RELEASE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    while q.active {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let (guard, _) = RELEASE_DRAINED
            .wait_timeout(q, rem)
            .unwrap_or_else(|e| e.into_inner());
        q = guard;
    }
}

/// Permanently closes the async heap release queue and drains any pending or
/// active teardowns on shutdown so no `ID3D12Heap` outlives device teardown.
/// Unconditionally marks `closed = true` even when the background worker was
/// never spawned, preventing concurrent/late `retire_heaps_async` calls from
/// enqueueing after shutdown begins.
pub(crate) fn shutdown_drain() {
    shutdown_drain_in(
        &RELEASE_CLOSED,
        &RELEASE_QUEUE,
        &RELEASE_WAKE,
        &RELEASE_DRAINED,
        SHUTDOWN_DRAIN_TIMEOUT,
    );
}

/// Creates a buffer-only heap with `CREATE_NOT_ZEROED` (safe because every
/// `heaps.rs` caller writes every byte it reads and reused pieces are already
/// unzeroed), falling back to plain `ALLOW_ONLY_BUFFERS` if an older driver
/// or runtime rejects the flag with `E_INVALIDARG`.
fn create_buffer_heap_with<T>(
    mut make: impl FnMut(D3D12_HEAP_FLAGS) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let primary = D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED;
    match make(primary) {
        Err(e) if e.code() == windows::Win32::Foundation::E_INVALIDARG => {
            make(D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS)
        }
        other => other,
    }
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once make a heap each; one
/// that empties goes by the rule for empty heaps, as any other.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let one = crate::perf_flags::heap_grow_one();
    // Some(None) is a refusal, not a request for more space.
    let available = || {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.free.fit(len)?;
                Some((h.free.bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.take(at, n, len);
            h.empty_since = None;
            let result = (h.heap.clone(), i, at);
            let ahead = one && kind == Kind::Upload && len >= MOST / 2 && needs_room(pool);
            return Some(Some((result, ahead)));
        }
        pool.refusal_active(Instant::now()).then_some(None)
    };
    let make = || {
        let made = grow(device, kind, len)?;
        let ahead = one && kind == Kind::Upload && len >= MOST / 2 && heap_size_of(kind) - len < 2 * MOST;
        Some((made, ahead))
    };
    let (piece, ahead) = take_or_grow(kind, one, available, make)?;
    if ahead {
        request_growth(device);
    }
    Some(piece)
}

fn take_or_grow<T>(
    kind: Kind,
    one: bool,
    available: impl Fn() -> Option<Option<T>>,
    make: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if !one {
        available().unwrap_or_else(make)
    } else if kind == Kind::Upload {
        UPLOAD_GROWTH.get_or_grow(UPLOAD_WAIT, available, make)
    } else {
        available().unwrap_or_else(|| {
            let _growth = GROWTH[kind as usize].lock().unwrap_or_else(|e| e.into_inner());
            available().unwrap_or_else(make)
        })
    }
}

/// A zero reservation installs a whole spare. Failure to make a speculative
/// heap must never trigger the refusal cooldown for normal allocations.
#[track_caller]
fn grow(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let size = heap_size_of(kind);
    let base_desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Card | Kind::CardTilesFixed => {
                D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
            }
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let make_heap = || {
        create_buffer_heap_with(|flags| {
            let desc = D3D12_HEAP_DESC { Flags: flags, ..base_desc };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: plain creation.
            unsafe { device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
        })
    };
    let made = if len != 0 {
        crate::host::retry_on_oom("buffer heap", size, make_heap)
    } else {
        make_heap()
    };
    let Some(heap) = made.ok().flatten() else {
        if len == 0 {
            return None;
        }
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        if pool.record_refusal(Instant::now()) {
            tracing::warn!(
                kind = kind as usize,
                cooldown_s = REFUSE_COOLDOWN.as_secs(),
                "no heap for placed buffers: committing buffers temporarily until cooldown expires or a heap is released"
            );
        }
        return None;
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    crate::residency::set_heap(
        device,
        &heap,
        if kind.on_card() { crate::residency::Priority::Critical } else { crate::residency::Priority::Low },
    );
    crate::host::name(&heap, || "a heap of placed buffers".into());
    let made = Heap {
        heap: heap.clone(),
        size,
        free: Free::first_taken(size, len),
        empty_since: (len == 0).then(crate::host::now_ms),
    };
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
    if len != 0 {
        pool.clear_refusal();
    }
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: Kind, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// Idle threshold for releasing a cold spare `DEFAULT` card heap under tight VRAM.
const SPARE_IDLE_MS: u64 = 5_000;
/// Shorter idle threshold for empty card heaps once VRAM exceeds the OS budget.
const OVER_BUDGET_IDLE_MS: u64 = 1_000;

fn spare_idle_for(empty_since: Option<u64>, now: u64, idle_ms: u64) -> bool {
    empty_since.is_some_and(|since| now.saturating_sub(since) >= idle_ms)
}

#[cfg(test)]
fn spare_idle(empty_since: Option<u64>, now: u64) -> bool {
    spare_idle_for(empty_since, now, SPARE_IDLE_MS)
}

fn release_accounting(kind: Kind, size: u64) -> (crate::hostmem::Place, u64) {
    (kind.place(), size)
}

fn release_card_heap(kind: Kind, released: Option<Heap>) {
    if let Some(h) = released {
        let (place, size) = release_accounting(kind, h.size);
        crate::hostmem::heap_of_pieces_gone(place, size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
        // Memory was just returned to the host: lift any OOM cooldown immediately.
        pools()[kind as usize].clear_refusal();
    }
}

/// Releases every completely empty spare heap across all [`Kind`] pools
/// synchronously (called during F10 / frame reset right after `bury_inner`
/// returns settled pieces so no empty 64–128 MiB spare heaps inflate VRAM
/// across target/upscaler rebuilds).
pub(crate) fn release_empty_spares() {
    let mut released: Vec<(Kind, Heap)> = Vec::new();
    {
        let mut pools = pools();
        for kind in [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::CardTilesFixed] {
            for slot in &mut pools[kind as usize].heaps {
                if slot.as_ref().is_some_and(Heap::empty)
                    && let Some(h) = slot.take()
                {
                    released.push((kind, h));
                }
            }
        }
    }
    for (kind, h) in released {
        release_card_heap(kind, Some(h));
    }
}

/// Releases cold, fully empty `DEFAULT` card heaps:
/// - `1 s` idle whenever VRAM exceeds the OS budget (reclaims all empty heaps);
/// - `5 s` idle on `< 10 GiB` cards at/past target (reclaims 1 per call);
/// - `10 s` idle on `>= 10 GiB` cards whenever > 1 empty spare is retained
///   (keeps 1 warm spare for zero-stall reuse while returning excess 128 MiB spares).
pub(crate) fn trim_idle_card_spare() {
    let Some(f) = crate::cardmem::figures() else { return };
    let over_budget = f.used > f.budget;
    let tight_over_target = crate::cardmem::tight_budget() && f.used >= f.target();
    let now = crate::host::now_ms();
    let idle_ms = if over_budget {
        OVER_BUDGET_IDLE_MS
    } else if tight_over_target {
        SPARE_IDLE_MS
    } else {
        SPARE_IDLE_MS * 2
    };
    let keep_warm = if over_budget || tight_over_target { 0usize } else { 1usize };
    let mut released: Vec<Heap> = Vec::new();
    {
        let mut pools = pools();
        let mut kept = 0usize;
        for slot in &mut pools[Kind::Card as usize].heaps {
            if slot.as_ref().is_some_and(|h| spare_idle_for(h.empty_since, now, idle_ms)) {
                if kept < keep_warm {
                    kept += 1;
                    continue;
                }
                if let Some(h) = slot.take() {
                    released.push(h);
                    if !over_budget {
                        break;
                    }
                }
            }
        }
    }
    if !released.is_empty() {
        if over_budget {
            for h in released {
                release_card_heap(Kind::Card, Some(h));
            }
        } else {
            retire_heaps_async(Kind::Card, released);
        }
    }
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: Kind, heap: usize, at: u64, len: u64) {
    let retain = kind == Kind::Upload && crate::perf_flags::upload_heap_retain();
    let released = {
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free.give_back(at, len);
        if !h.empty() {
            return;
        }
        if kind == Kind::Card || retain {
            h.empty_since = Some(crate::host::now_ms());
        }
        if retain && pool.heaps.iter().flatten().filter(|h| h.empty()).count() <= UPLOAD_LIMIT {
            return;
        }
        let other_empty = pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty));
        if other_empty {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    // Dropped outside the lock on `larp-heap-release` (bounded by 256 MiB cap
    // with synchronous fallback under cap/pressure so world-streaming frees
    // never cause 15-40 ms frame-thread stutters).
    if let Some(h) = released {
        retire_heaps_async(kind, vec![h]);
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = piece_len(size)?;
    let (heap, number, at) = take(device, kind, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let kind = fixed_kind(kind, pool, len);
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// The kind a chunk of `len` bytes for `pool` asked of `kind` is taken from: the card's
/// chunks of ray tracing (the structures' and positions' pool's, `crate::sparse`, which never
/// move) go to heaps of their own of [`FIXED_TILE_HEAP`] (upstream project #5692, `15e0c686`); the
/// rest as asked.
fn fixed_kind(kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Kind {
    match kind {
        Kind::Card if matches!(pool, crate::hostmem::Pool::RayTracing) && len <= FIXED_TILE_HEAP => {
            Kind::CardTilesFixed
        }
        kind => kind,
    }
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_is_whole_steps_up_to_the_largest() {
        assert_eq!(piece_len(0), Some(STEP));
        assert_eq!(piece_len(STEP + 1), Some(2 * STEP));
        assert_eq!(piece_len(MOST - 1), Some(MOST));
        assert_eq!(piece_len(MOST), Some(MOST));
        // Larger buffers are committed, not placed.
        assert_eq!(piece_len(MOST + 1), None);
    }

    /// A heap as large as its largest piece: that piece fills it and
    /// leaves no free piece behind.
    #[test]
    fn a_heap_filled_by_one_piece_is_empty_once_it_is_back() {
        let mut free = Free::first_taken(MOST, MOST);
        assert!(free.pieces.is_empty());
        assert!(!free.empty(MOST));
        assert_eq!(free.fit(STEP), None);
        free.give_back(0, MOST);
        assert!(free.empty(MOST));
        assert_eq!(free.pieces.iter().collect::<Vec<_>>(), [(&0, &MOST)]);
    }

    #[test]
    fn a_heap_is_empty_only_after_its_last_piece_is_back() {
        let mut free = Free::first_taken(HEAP, STEP);
        let mut taken = vec![(0, STEP)];
        for len in [3 * STEP, 8 * STEP, 100 * STEP] {
            let (at, n) = free.fit(len).expect("room");
            free.take(at, n, len);
            taken.push((at, len));
        }
        // The rest of the heap, so that no byte is free.
        let (at, n) = free.fit(STEP).expect("room");
        free.take(at, n, n);
        taken.push((at, n));
        assert_eq!(free.bytes, 0);
        // Back out of order, the last one between two free pieces.
        for &i in &[0, 2, 4, 1] {
            let (at, len) = taken[i];
            free.give_back(at, len);
            assert!(!free.empty(HEAP));
        }
        let (at, len) = taken[3];
        free.give_back(at, len);
        assert!(free.empty(HEAP));
        assert_eq!(free.pieces.iter().collect::<Vec<_>>(), [(&0, &HEAP)]);
    }

    #[test]
    fn oom_refusal_cools_down_and_resets_immediately_when_a_heap_is_released() {
        let mut pool = Pool::default();
        let t0 = Instant::now();
        assert!(!pool.refusal_active(t0));

        // First CreateHeap failure triggers the cooldown and warns once.
        assert!(pool.record_refusal(t0));
        assert!(pool.refusal_active(t0));
        assert!(pool.refusal_active(t0 + REFUSE_COOLDOWN - Duration::from_millis(1)));

        // Once the cooldown elapses, CreateHeap may be retried.
        let t1 = t0 + REFUSE_COOLDOWN;
        assert!(!pool.refusal_active(t1));

        // A second failure re-arms the cooldown without repeating the one-time warning.
        assert!(!pool.record_refusal(t1));
        assert!(pool.refusal_active(t1 + Duration::from_millis(100)));

        // Releasing a heap clears the cooldown immediately without waiting out the window.
        pool.clear_refusal();
        assert!(!pool.refusal_active(t1 + Duration::from_millis(100)));
    }

    #[test]
    fn create_buffer_heap_prefers_not_zeroed_and_retries_only_on_invalidarg() {
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};

        let expected_primary = D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED;

        // Happy path: single call with CREATE_NOT_ZEROED.
        let mut seen = Vec::new();
        let ok = create_buffer_heap_with(|flags| {
            seen.push(flags);
            Ok(42u32)
        });
        assert_eq!(ok.unwrap(), 42);
        assert_eq!(seen, vec![expected_primary]);

        // Older driver rejecting CREATE_NOT_ZEROED with E_INVALIDARG falls back cleanly.
        let mut seen = Vec::new();
        let fallback = create_buffer_heap_with(|flags| {
            seen.push(flags);
            if flags == expected_primary {
                Err(windows::core::Error::from(E_INVALIDARG))
            } else {
                Ok(7u32)
            }
        });
        assert_eq!(fallback.unwrap(), 7);
        assert_eq!(seen, vec![expected_primary, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]);

        // OOM fails immediately without a redundant second CreateHeap attempt.
        let mut seen = Vec::new();
        let oom: windows::core::Result<u32> = create_buffer_heap_with(|flags| {
            seen.push(flags);
            Err(windows::core::Error::from(E_OUTOFMEMORY))
        });
        assert_eq!(oom.unwrap_err().code(), E_OUTOFMEMORY);
        assert_eq!(seen, vec![expected_primary]);
    }

    #[test]
    fn spare_idle_thresholds_honor_normal_and_over_budget_windows() {
        assert!(!spare_idle(None, 10_000));
        assert!(!spare_idle(Some(1_000), 1_000 + SPARE_IDLE_MS - 1));
        assert!(spare_idle(Some(1_000), 1_000 + SPARE_IDLE_MS));
        assert!(!spare_idle(Some(6_001), 6_001));
        assert!(!spare_idle_for(Some(1_000), 1_000 + OVER_BUDGET_IDLE_MS - 1, OVER_BUDGET_IDLE_MS));
        assert!(spare_idle_for(Some(1_000), 1_000 + OVER_BUDGET_IDLE_MS, OVER_BUDGET_IDLE_MS));
    }

    #[test]
    fn fixed_chunks_have_small_card_heaps_of_their_own() {
        assert!(Kind::CardTilesFixed.on_card() && Kind::Card.on_card());
        assert!(!Kind::Upload.on_card() && !Kind::ReadBack.on_card() && !Kind::Shared.on_card());
        assert!(matches!(Kind::CardTilesFixed.place(), crate::hostmem::Place::Card));
        assert_eq!(Kind::CardTilesFixed as usize, KINDS - 1);
        assert_eq!(heap_size_of(Kind::CardTilesFixed), FIXED_TILE_HEAP);
        assert_eq!(heap_size_of(Kind::Card), heap_size());
        assert!(heap_size() == HEAP || heap_size() == SMALL_CARD_HEAP);
        assert!(FIXED_TILE_HEAP < HEAP && FIXED_TILE_HEAP.is_multiple_of(STEP));
        assert!(FIXED_TILE_HEAP >= 4 * (1 << 20));
        assert_eq!(fixed_kind(Kind::Card, crate::hostmem::Pool::RayTracing, 1 << 20), Kind::CardTilesFixed);
        assert_eq!(fixed_kind(Kind::Card, crate::hostmem::Pool::RayTracing, 64 << 10), Kind::CardTilesFixed);
        assert_eq!(fixed_kind(Kind::Card, crate::hostmem::Pool::Geometry, 4 << 20), Kind::Card);
        assert_eq!(fixed_kind(Kind::Card, crate::hostmem::Pool::RayTracing, 8 << 20), Kind::Card);
        assert_eq!(fixed_kind(Kind::Upload, crate::hostmem::Pool::RayTracing, 1 << 20), Kind::Upload);

        // Verify release_card_heap accounting uses the heap's own size and `kind.place()`
        // (never hardcoded `HEAP` or `kind == Kind::Card`).
        let (place_fixed, size_fixed) = release_accounting(Kind::CardTilesFixed, FIXED_TILE_HEAP);
        assert!(matches!(place_fixed, crate::hostmem::Place::Card));
        assert_eq!(size_fixed, FIXED_TILE_HEAP);
        let (place_small, size_small) = release_accounting(Kind::Card, SMALL_CARD_HEAP);
        assert!(matches!(place_small, crate::hostmem::Place::Card));
        assert_eq!(size_small, SMALL_CARD_HEAP);
        let (place_upload, size_upload) = release_accounting(Kind::Upload, SMALL_CARD_HEAP);
        assert!(matches!(place_upload, crate::hostmem::Place::Pc));
        assert_eq!(size_upload, SMALL_CARD_HEAP);

        // Verify `Free::empty` honors per-heap `size` for 4 MiB fixed tile heaps and 64 MiB small heaps.
        let mut free_fixed = Free::first_taken(FIXED_TILE_HEAP, STEP);
        assert!(!free_fixed.empty(FIXED_TILE_HEAP));
        free_fixed.give_back(0, STEP);
        assert!(free_fixed.empty(FIXED_TILE_HEAP));
        assert!(!free_fixed.empty(HEAP));
    }

    #[test]
    fn small_cards_get_smaller_buffer_heaps_that_still_hold_the_largest_buffer() {
        // (upstream project PR #5691.)
        assert_eq!(heap_size_for(6 << 30), SMALL_CARD_HEAP);
        assert_eq!(heap_size_for(12 << 30), HEAP);
        assert_eq!(heap_size_for(0), HEAP);
        assert!(SMALL_CARD_HEAP >= 2 * MOST);
        assert_eq!(SMALL_CARD_HEAP % STEP, 0);
    }

    #[test]
    fn upload_growth_does_not_gate_other_heap_kinds_or_uncoordinated_requests() {
        let result = take_or_grow(Kind::Upload, true, || None, || {
            // Simulate a driver callback while the upload heap is being created.
            assert_eq!(take_or_grow(Kind::Upload, true, || None, || Some(0)), None);
            assert_eq!(take_or_grow(Kind::Upload, false, || None, || Some(1)), Some(1));
            for kind in [Kind::ReadBack, Kind::Card, Kind::Shared, Kind::CardTilesFixed] {
                assert_eq!(take_or_grow(kind, true, || None, || Some(2)), Some(2));
            }
            Some(3)
        });
        assert_eq!(result, Some(3));
    }

    #[test]
    fn upload_bursts_hold_spares_only_while_useful() {
        assert!(!trim_upload(3, Some(20), UPLOAD_IDLE_MS + 19, false));
        assert!(trim_upload(3, Some(20), UPLOAD_IDLE_MS + 20, false));
        assert!(!trim_upload(2, Some(20), UPLOAD_IDLE_MS + 20, false));
        assert!(trim_upload(1, Some(20), 20, true));
    }

    #[test]
    fn upload_pressure_checks_own_memory_on_uma_and_shared_only_on_discrete() {
        let gib = 1u64 << 30;
        // UMA handheld where shared_budget == 0 (all memory reported in local/own):
        assert!(upload_pressure(true, [16 * gib, 13 * gib, 0, 0]));
        assert!(!upload_pressure(true, [16 * gib, 12 * gib, 0, 0]));
        // UMA with shared memory over 75% also triggers pressure:
        assert!(upload_pressure(true, [8 * gib, 2 * gib, 8 * gib, 7 * gib]));
        // Discrete GPU ignores local/own VRAM usage and checks shared system memory only:
        assert!(!upload_pressure(false, [16 * gib, 15 * gib, 0, 0]));
        assert!(!upload_pressure(false, [16 * gib, 15 * gib, 16 * gib, 12 * gib]));
        assert!(upload_pressure(false, [16 * gib, 2 * gib, 16 * gib, 13 * gib]));
    }

    #[test]
    fn async_heap_release_honors_256_mib_cap_pressure_and_shutdown_bypass() {
        assert_eq!(ASYNC_RELEASE_CAP_BYTES, 256 << 20);
        // Up to 256 MiB total pending+active offloads to background thread.
        assert!(should_release_async(128 << 20, 0, ASYNC_RELEASE_CAP_BYTES, false, false));
        assert!(should_release_async(128 << 20, 128 << 20, ASYNC_RELEASE_CAP_BYTES, false, false));
        // Exceeding 256 MiB cap bypasses cleanly to synchronous drop.
        assert!(!should_release_async(128 << 20, 129 << 20, ASYNC_RELEASE_CAP_BYTES, false, false));
        assert!(!should_release_async(64 << 20, 256 << 20, ASYNC_RELEASE_CAP_BYTES, false, false));
        // Memory pressure or shutdown immediately bypasses to synchronous drop.
        assert!(!should_release_async(4 << 20, 0, ASYNC_RELEASE_CAP_BYTES, true, false));
        assert!(!should_release_async(4 << 20, 0, ASYNC_RELEASE_CAP_BYTES, false, true));
    }

    #[test]
    fn shutdown_drain_closes_queue_without_spawning_worker_and_forces_sync_fallback() {
        let closed = AtomicBool::new(false);
        let queue: Mutex<ReleaseQueue<u32>> = Mutex::new(ReleaseQueue::new());
        let wake = Condvar::new();
        let drained = Condvar::new();

        // Calling shutdown_drain BEFORE any worker was ever spawned must still
        // unconditionally mark `closed = true` and return immediately.
        shutdown_drain_in(&closed, &queue, &wake, &drained, Duration::from_secs(1));
        assert!(closed.load(Ordering::Acquire));
        assert!(queue.lock().unwrap().closed);

        // Subsequent retire_heaps_async must fall back to synchronous release
        // WITHOUT spawning a worker or enqueueing anything.
        let mut spawned = false;
        let mut dropped_sync = Vec::new();
        retire_items_in(
            &closed,
            &queue,
            &wake,
            false,
            ASYNC_RELEASE_CAP_BYTES,
            || {
                spawned = true;
                true
            },
            vec![(64 << 20, 7u32), (64 << 20, 9u32)],
            |id| dropped_sync.push(id),
        );
        assert!(!spawned, "worker must never spawn after shutdown_drain");
        assert_eq!(dropped_sync, vec![7, 9]);
        assert!(queue.lock().unwrap().items.is_empty());

        // Even if a racing thread passed the fast atomic check right before
        // shutdown_drain locked `RELEASE_QUEUE`, the locked `q.closed` check
        // forces synchronous drop and never enqueues behind shutdown.
        let race_flag = AtomicBool::new(false);
        let mut race_dropped = Vec::new();
        retire_items_in(
            &race_flag,
            &queue,
            &wake,
            false,
            ASYNC_RELEASE_CAP_BYTES,
            || true,
            vec![(64 << 20, 11u32)],
            |id| race_dropped.push(id),
        );
        assert_eq!(race_dropped, vec![11]);
        assert!(queue.lock().unwrap().items.is_empty());
    }

    #[test]
    fn release_empty_spares_is_safe_on_empty_pools() {
        let before = counts();
        release_empty_spares();
        let after = counts();
        assert_eq!(after[3], before[3]);
    }

    #[test]
    fn parse_heap_release_thread_defaults_on_and_honors_kill_switch() {
        assert!(parse_heap_release_thread(None));
        assert!(parse_heap_release_thread(Some("")));
        assert!(parse_heap_release_thread(Some("1")));
        assert!(parse_heap_release_thread(Some("on")));
        assert!(!parse_heap_release_thread(Some("0")));
        assert!(!parse_heap_release_thread(Some(" 0 ")));
        assert!(!parse_heap_release_thread(Some("off")));
        assert!(!parse_heap_release_thread(Some("false")));
        assert!(!parse_heap_release_thread(Some("no")));
    }
}
