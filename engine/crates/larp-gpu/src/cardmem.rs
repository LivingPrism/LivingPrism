//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`larp run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), and the
//!   streaming pressure ([`Pressure`]) thins far textures first while the
//!   pool refuses or the card is past its target, which the title then
//!   streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

pub(crate) mod placeline;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::RayReconstruction
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`larp run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a thirty-second
    /// of it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 32).max(MARGIN_LEAST))
    }

    /// Whether reported card VRAM usage exceeds the effective budget.
    pub(crate) fn over_budget(&self) -> bool {
        self.budget != 0 && self.used > self.budget
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`], or a fixed
    /// 128 MiB on an AMD UMA APU.
    pub(crate) fn reserve(&self) -> u64 {
        reserve_for(self.budget, crate::host::uma_opt())
    }
}

/// [`Figures::reserve`] for a `budget`: on an AMD APU (`uma`) the card's
/// memory is the PC's, so a fixed 128 MiB is kept free; elsewhere a sixteenth
/// of the budget.
fn reserve_for(budget: u64, uma: bool) -> u64 {
    if uma {
        return 128 << 20;
    }
    (budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
}

/// The budget cap on an AMD APU, from its dedicated (carved-out) memory and
/// the shared memory the system reports, 0 (no cap) when it reports no shared
/// memory.
pub(crate) fn uma_budget_cap(dedicated: u64, shared: u64) -> u64 {
    if shared == 0 {
        return 0;
    }
    dedicated
        .max(12 << 30)
        .min(dedicated.saturating_add(shared / 2))
}

/// The system's budget and the card's use, from the four figures of
/// `video_memory`. Not `uma` (or `cap == 0`): the card's own figures alone.
/// `uma` with a cap: own budget + half shared bounded by `cap`, and use counts
/// shared memory too.
fn uma_figures(
    uma: bool,
    own_budget: u64,
    own_used: u64,
    shared_budget: u64,
    shared_used: u64,
    cap: u64,
) -> (u64, u64) {
    if !uma || cap == 0 {
        return (own_budget, own_used);
    }
    let combined = own_budget.saturating_add(shared_budget / 2);
    (combined.min(cap), own_used.saturating_add(shared_used))
}

/// The least margin between the budget and the target. (A sixteenth of the
/// budget, at least 256 MB, held a 6 GB card at 4.7-4.8 GB of a budget of
/// 5226 MB that never moved, with streamed textures thinned for want of
/// room.)
const MARGIN_LEAST: u64 = 160 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0 });

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none,
/// or no host is made yet (the frame line's telemetry asks too, and must
/// not make one).
fn look() -> (Option<Figures>, u64) {
    // Before the look is kept: a later caller with a host gets its own.
    let Some(host) = crate::host::host_if_initialized() else {
        return (None, 0);
    };
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps);
    }
    let asked = ASKED.load(Relaxed);
    let uma = crate::host::uma_opt();
    let cap = if uma { uma_budget_cap(host.adapter_memory(), host.adapter_shared_memory()) } else { 0 };
    l.figures = host.video_memory().map(|[own_budget, own_used, shared_budget, shared_used]| {
        let (system, used) = uma_figures(uma, own_budget, own_used, shared_budget, shared_used, cap);
        Figures {
            budget: if asked == 0 { system } else { system.min(asked) },
            system,
            used,
        }
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    PLACED_SINCE.store(0, Relaxed);
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    (l.figures, l.heaps)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// Last available sample for logging. Calling look here could refresh the
/// budget and reset the allocation counters just to produce a report.
pub(crate) fn last_figures() -> Option<Figures> {
    LOOK.try_lock().ok()?.figures
}

/// Invalidates the cached per-frame DXGI memory sample so the very next
/// [`figures`] call immediately re-queries `QueryVideoMemoryInfo`.
pub(crate) fn invalidate_look() {
    LOOK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .at = None;
}

static BUDGET_EVENTS: AtomicU64 = AtomicU64::new(0);
static BUDGET_WATCH_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BUDGET_WATCH_EVENT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static BUDGET_WATCH_COOKIE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static BUDGET_WATCH_REGISTERED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static BUDGET_WATCH_THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

fn parse_budget_event(val: Option<&str>) -> bool {
    let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    !matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

/// Whether instant DXGI video-memory budget change notifications are enabled
/// (`LARP_BUDGET_EVENT`, default ON).
pub(crate) fn budget_event_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_budget_event(std::env::var("LARP_BUDGET_EVENT").ok().as_deref());
        if !on {
            tracing::info!("card memory: DXGI budget change event watch disabled (LARP_BUDGET_EVENT=0)");
        }
        on
    })
}

/// Called when DXGI signals `RegisterVideoMemoryBudgetChangeNotificationEvent`:
/// invalidates the cached sample, reads the new budget immediately, and trims
/// idle VRAM caches right away if usage now exceeds target/budget.
pub(crate) fn on_budget_changed() {
    BUDGET_EVENTS.fetch_add(1, Relaxed);
    invalidate_look();
    let Some(fig) = figures() else {
        return;
    };
    let over_target = fig.used > fig.target();
    let over_budget = fig.over_budget();
    if over_target || over_budget {
        tracing::debug!(
            used_mb = fig.used >> 20,
            budget_mb = fig.budget >> 20,
            target_mb = fig.target() >> 20,
            over_budget,
            "card memory: DXGI budget shrunk; triggering immediate VRAM trim"
        );
        crate::heaps::trim_idle_card_spare();
        crate::heaps::second();
        if over_budget {
            crate::heaps::release_empty_spares();
            crate::detile_gpu::trim_idle();
            crate::rt::trim_transient_pool();
        }
    }
}

/// Starts a zero-polling background watcher blocking on DXGI's
/// `RegisterVideoMemoryBudgetChangeNotificationEvent` handle so VRAM trims
/// wake instantaneously when WDDM shrinks the process budget.
///
/// Takes ownership of `(event, cookie)` on `true`; returns `false` without
/// taking ownership if the watcher is disabled, invalid, already running, or
/// failed to spawn.
pub(crate) fn start_budget_watch(event: windows::Win32::Foundation::HANDLE, cookie: u32) -> bool {
    use std::sync::atomic::Ordering::{AcqRel, Acquire, Release, SeqCst};
    let event_handle = event.0 as usize;
    if event.is_invalid() || event_handle == 0 || !budget_event_enabled() {
        return false;
    }
    let mut slot = BUDGET_WATCH_THREAD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some()
        || BUDGET_WATCH_EVENT
            .compare_exchange(0, event_handle, AcqRel, Acquire)
            .is_err()
    {
        return false;
    }
    BUDGET_WATCH_STOP.store(false, SeqCst);
    BUDGET_WATCH_COOKIE.store(cookie, Release);
    BUDGET_WATCH_REGISTERED.store(true, Release);
    let spawned = std::thread::Builder::new()
        .name("larp-budget-watch".into())
        .spawn(move || {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, INFINITE, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                WaitForSingleObject,
            };
            // SAFETY: `GetCurrentThread` returns a valid pseudo-handle.
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let handle = event_handle as *mut std::ffi::c_void;
            loop {
                if BUDGET_WATCH_STOP.load(SeqCst) {
                    break;
                }
                // SAFETY: `handle` is an auto-reset Win32 event registered with DXGI
                // and remains open until `stop_budget_watch` joins this thread.
                let res = unsafe { WaitForSingleObject(handle, INFINITE) };
                if BUDGET_WATCH_STOP.load(SeqCst) || res != 0 {
                    break;
                }
                on_budget_changed();
            }
        });
    match spawned {
        Ok(join) => {
            *slot = Some(join);
            tracing::info!("card memory: DXGI budget change event watch active (LARP_BUDGET_EVENT)");
            true
        }
        Err(e) => {
            BUDGET_WATCH_REGISTERED.store(false, Release);
            BUDGET_WATCH_EVENT.store(0, Release);
            tracing::warn!(error = %e, "card memory: failed to spawn larp-budget-watch thread");
            false
        }
    }
}

/// Unregisters the DXGI budget-change cookie, wakes and joins the
/// `larp-budget-watch` thread cleanly so `on_budget_changed()` can never race
/// shutdown drains, and closes the Win32 event handle only after join.
pub(crate) fn stop_budget_watch() {
    use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
    let join = BUDGET_WATCH_THREAD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if BUDGET_WATCH_REGISTERED.swap(false, AcqRel)
        && let Some(host) = crate::host::host_if_initialized()
    {
        host.unregister_budget_event(BUDGET_WATCH_COOKIE.load(Acquire));
    }
    BUDGET_WATCH_STOP.store(true, SeqCst);
    let handle = BUDGET_WATCH_EVENT.swap(0, AcqRel);
    if handle != 0 {
        // SAFETY: valid event handle stored by `start_budget_watch`, kept open
        // until after `join` completes below.
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(handle as *mut std::ffi::c_void);
        }
    }
    if let Some(join) = join {
        let _ = join.join();
    }
    if handle != 0 {
        // SAFETY: DXGI notification was unregistered and the watcher thread has
        // exited, so no thread can wait on or signal this handle anymore.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(handle as *mut std::ffi::c_void);
        }
    }
}

/// The texture detail the player asked for (`larp_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/larp` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// Optional Low-VRAM maximum dimension cap for streamed BCn 2D textures
/// (`LARP_MAX_TEXTURE_DIM=1024|512`, `0` = off / 100% bit-exact default).
/// Implemented as zero-cost mip-skip in `crate::mips` (never CPU/GPU downscaling)
/// and strictly restricted to mipmapped block-compressed 2D world textures so
/// UI, render targets, depth/shadow maps, LUTs, and CPU-read textures are never
/// altered.
static MAX_TEXTURE_DIM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

fn parse_max_texture_dim(value: Option<&str>) -> u32 {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "none" | "false" | "full" | "unlimited") {
        return 0;
    }
    match lower.parse::<u32>() {
        Ok(v) if v >= 256 => v.min(4096),
        _ => 0,
    }
}

/// Sets the Low-VRAM maximum streamed texture dimension (`0` disables).
pub fn ask_max_texture_dim(dim: u32) {
    let clamped = if dim == 0 { 0 } else { dim.clamp(256, 4096) };
    let prev = MAX_TEXTURE_DIM.swap(clamped, Relaxed);
    if clamped != 0 && prev != clamped {
        tracing::info!(
            max_dim = clamped,
            "card memory: Low-VRAM mip-skip active — BCn 2D streamed textures capped to <= {clamped} px (LARP_MAX_TEXTURE_DIM)"
        );
    }
}

/// Returns the active Low-VRAM maximum streamed texture dimension (`0` = off).
pub fn max_texture_dim() -> u32 {
    let cur = MAX_TEXTURE_DIM.load(Relaxed);
    if cur != u32::MAX {
        return cur;
    }
    let parsed = parse_max_texture_dim(std::env::var("LARP_MAX_TEXTURE_DIM").ok().as_deref());
    let _ = MAX_TEXTURE_DIM.compare_exchange(u32::MAX, parsed, Relaxed, Relaxed);
    let active = MAX_TEXTURE_DIM.load(Relaxed);
    if active != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                max_dim = active,
                "card memory: Low-VRAM mip-skip active — BCn 2D streamed textures capped to <= {active} px (LARP_MAX_TEXTURE_DIM)"
            );
        });
    }
    active
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The levels below the title's choice for a texture the title put in
/// `band` (0 the coarsest, 3 the finest and nearest): the player's texture
/// detail, or the streaming pressure's where that asks for more
/// ([`Pressure`]). Called at every band the title chooses; the pressure is
/// stepped by the frame ([`pressure_tick`]), not here: the title chooses
/// bands only when it looks at a texture again, which may be seldom.
pub fn band_drop(band: u32) -> u32 {
    BAND_CALLS.fetch_add(1, Relaxed);
    texture_drop().max(adaptive_drop(PRESSURE_LEVEL.load(Relaxed) as u32, band))
}

/// Bands chosen since the start, for the pressure's periodic line.
static BAND_CALLS: AtomicU64 = AtomicU64::new(0);

/// The levels the streaming pressure `level` takes off a texture in `band`:
/// the farthest bands first, the nearest last, so what is in front of the
/// camera keeps its detail longest.
///
/// | level | bands 0-1 (far) | band 2 | band 3 (near) |
/// |-------|-----------------|--------|---------------|
/// | 0     | 0               | 0      | 0             |
/// | 1     | 1               | 0      | 0             |
/// | 2     | 1               | 1      | 0             |
/// | 3     | 2               | 1      | 1             |
/// | 4     | 2               | 2      | 2             |
pub(crate) fn adaptive_drop(level: u32, band: u32) -> u32 {
    let far = band <= 1;
    match level {
        0 => 0,
        1 => u32::from(far),
        2 => u32::from(band <= 2),
        3 => 1 + u32::from(far),
        _ => MOST_TEXTURE_DROP,
    }
}

/// The streaming pressure: how far the streamed textures are thinned below
/// the title's choice, by distance ([`adaptive_drop`]), so the title's
/// streamed pool and the card hold what is near and needed now.
///
/// The title's streaming is sized for a console's memory. On a small card
/// its pool fills, and the title then retries the loads refused at the
/// pool's budget without end: tens of millions of refusals a minute, each
/// under its pager's lock, the CPU spent on them and the refused models
/// (roads, faces) and their lighting left out (#3080). Thinning far textures
/// gives that room back to what is near, which the title then streams by its
/// own jobs; its own priorities and prefetch by motion stay its own.
///
/// Stepped once a frame: up one level after [`RAISE_FRAMES`] frames in a row
/// with refusals at the pool's budget or the card's use past its target;
/// down one after a calm of [`LOWER_FRAMES`] frames (no refusals and the card
/// under its target — a full streamed pool with zero refusals counts as calm
/// so thinning recovers after load bursts, `larpcity/larp` #6865), the calm
/// asked for doubling each time a lowering is undone soon after
/// ([`BOUNCE_FRAMES`]), up to [`MOST_BOUNCES`] doublings. A card with room
/// stays at level 0: nothing changes there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    pub(crate) level: u32,
    /// Frames in a row under pressure, and calm.
    hot: u32,
    calm: u32,
    /// Lowerings undone soon after, which lengthen the calm asked for.
    bounces: u32,
    /// Frames since the last lowering (saturating).
    since_lower: u32,
}

/// Whether this card has a tight VRAM budget (`< 10 GiB`), used to keep
/// owned-copy slab slack and idle card-heap retention tight on 6–8 GB cards.
pub(crate) fn tight_budget() -> bool {
    figures().is_some_and(|f| f.budget < (10 << 30))
}

/// Early VRAM-pressure threshold below [`Figures::target`] on tight (`< 10 GiB`)
/// cards so burst scratch pools start trimming before paging begins.
pub(crate) fn compaction_threshold_for(f: Figures, tight: bool) -> u64 {
    if tight {
        (f.budget.saturating_mul(85) / 100).min(f.target())
    } else {
        f.target()
    }
}

pub(crate) fn compaction_threshold(f: Figures) -> u64 {
    compaction_threshold_for(f, tight_budget())
}

/// One frame's figures for [`Pressure::step`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    /// Hand-outs refused at the pool's budget or for room since the last step.
    pub(crate) refused: u64,
    /// The card's use is past the layer's target.
    pub(crate) card_over: bool,
    /// The card's use is past the system's VRAM budget (Windows paging risk).
    pub(crate) card_over_budget: bool,
}

pub(crate) const MOST_PRESSURE: u32 = 4;
/// The most the card past its target (but still within the OS budget) raises
/// the pressure to (far and middle bands thinned, the nearest whole).
const CARD_OVER_MOST: u32 = 2;
const RAISE_FRAMES: u32 = 8;
const LOWER_FRAMES: u32 = 450;
const BOUNCE_FRAMES: u32 = 300;
const MOST_BOUNCES: u32 = 3;

impl Default for Pressure {
    fn default() -> Self {
        Self::NEW
    }
}

impl Pressure {
    /// At level 0, with no lowering behind it.
    const NEW: Pressure = Pressure { level: 0, hot: 0, calm: 0, bounces: 0, since_lower: u32::MAX };

    /// Steps by one frame's figures; the new level if it changed.
    pub(crate) fn step(&mut self, s: Sample) -> Option<u32> {
        self.since_lower = self.since_lower.saturating_add(1);
        // The card past its target (but under the OS budget) raises only to
        // CARD_OVER_MOST and holds there so near textures stay sharp. Once
        // VRAM use actually exceeds the OS budget (`card_over_budget`), paging
        // into system RAM causes multi-second hitches, so allow stepping all
        // the way to MOST_PRESSURE (even when the user already set 1 level down).
        let card_cap = if s.card_over_budget { MOST_PRESSURE } else { CARD_OVER_MOST };
        let card_pressed = (s.card_over || s.card_over_budget) && self.level < card_cap;
        let pressed = s.refused > 0 || card_pressed;
        if pressed {
            self.calm = 0;
            self.hot += 1;
            if self.hot >= RAISE_FRAMES && self.level < MOST_PRESSURE {
                self.hot = 0;
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                self.level += 1;
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if (s.card_over || s.card_over_budget) && self.level <= card_cap {
            // Card is still past its target/budget at its cap: hold.
            self.calm = 0;
            return None;
        }
        self.calm += 1;
        if self.level > 0 && self.calm >= LOWER_FRAMES << self.bounces {
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            if self.level == 0 {
                self.bounces = self.bounces.saturating_sub(1);
            }
            return Some(self.level);
        }
        None
    }
}

/// [`Pressure::level`], read at every band.
static PRESSURE_LEVEL: AtomicU64 = AtomicU64::new(0);
/// The frame the pressure was last stepped in.
static PRESSURE_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
/// The pressure and the refusal count at its last step.
static PRESSURE: Mutex<(Pressure, u64)> = Mutex::new((Pressure::NEW, 0));

/// Steps the pressure once for the title's frame `frame`; called as the
/// frame begins (`crate::frame`). A second call for the same frame does
/// nothing.
pub(crate) fn pressure_tick(frame: u64) {
    let last = PRESSURE_FRAME.load(Relaxed);
    if last == frame || PRESSURE_FRAME.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let Some((refused_total, used, budget)) = crate::pager::pressure_sample() else { return };
    let Ok(mut g) = PRESSURE.try_lock() else { return };
    let (p, seen) = &mut *g;
    let refused = refused_total.saturating_sub(*seen);
    *seen = refused_total;
    let card = figures();
    let card_over = card.is_some_and(|f| f.used > f.target());
    let card_over_budget = card.is_some_and(|f| f.used > f.budget);
    if frame % 600 == 0 {
        tracing::debug!(
            level = p.level,
            pool_mb = used >> 20,
            budget_mb = budget >> 20,
            refused,
            card_over,
            card_over_budget,
            bands = BAND_CALLS.load(Relaxed),
            "streaming pressure"
        );
    }
    let summary_due = frame % SUMMARY_FRAMES == 0;
    let summary_level = p.level;
    if let Some(level) = p.step(Sample { refused, card_over, card_over_budget }) {
        PRESSURE_LEVEL.store(u64::from(level), Relaxed);
        tracing::info!(
            level,
            pool_mb = used >> 20,
            budget_mb = budget >> 20,
            refused,
            card_over,
            card_over_budget,
            "streaming pressure: far streamed textures thinned to level {level} of {MOST_PRESSURE} (0: as the title \
             chooses); the nearest keep their detail longest"
        );
    }
    drop(g);
    if summary_due {
        summary(summary_level, used, budget, refused);
    }
    // The pool's budget follows a new scene's demand while the card has room
    // (`crate::pager` "The elastic budget"), strictly outside the pressure lock.
    if let Some(f) = card {
        crate::pager::elastic_tick(f.used, texture_heap_room(), f.target());
    }
}

/// Free space in the texture heaps the pool's next textures are placed in,
/// less one heap (the allocator keeps one empty): room under the card's
/// target for the elastic budget (`crate::pager`).
/// (upstream project PR #5691.)
fn texture_heap_room() -> u64 {
    crate::texheap::bytes().map_or(0, |[heaps, taken]| {
        heaps.saturating_sub(taken).saturating_sub(crate::texheap::block())
    })
}

/// Frames between two [`summary`] lines (about half a minute at 30).
const SUMMARY_FRAMES: u64 = 900;

/// The card's memory in one line, in every build: the use against the
/// budget and target, the streamed textures' heaps and what they hold, the
/// compaction (`crate::mips` `compact`), the pool and the pressure.
/// (upstream project PR #5691.)
fn summary(level: u32, pool: u64, pool_budget: u64, refused: u64) {
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else { return };
    let (heaps, taken) = crate::texheap::blocks()
        .zip(crate::texheap::bytes())
        .map_or((0, 0), |([_, pooled, all], [_, taken])| (pooled, taken.saturating_sub(all.saturating_sub(pooled))));
    let [moved, moved_bytes, dropped, no_room] = crate::mips::compacted();
    let a = crate::hostmem::now();
    let pools = a
        .largest(crate::hostmem::Place::Card)
        .iter()
        .map(|(pool, bytes)| format!("{pool:?} {}", mb(*bytes)))
        .collect::<Vec<_>>()
        .join(", ");
    let free = mb(a.free[crate::hostmem::Place::Card as usize]);
    tracing::info!(
        pools = %pools,
        free_in_layer_heaps_mb = free,
        card_mb = mb(f.used),
        budget_mb = mb(f.budget),
        target_mb = mb(f.target()),
        heaps_mb = mb(heaps),
        taken_mb = mb(taken),
        kept_mb = mb(crate::mips::kept_bytes()),
        moved,
        moved_mb = mb(moved_bytes),
        dropped,
        no_room,
        pool_mb = mb(pool),
        pool_budget_mb = mb(pool_budget),
        refused,
        level,
        pipelines = { let [made, loaded, ..] = crate::pipeline::host_counts(); made + loaded },
        "card memory summary"
    );
}

/// The streaming pressure's level now, for the menu and the panel.
pub fn pressure_level() -> u32 {
    PRESSURE_LEVEL.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        larp_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget. Copies are made as the world loads,
/// before its textures and targets are on the card: the fifth is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    let Some(f) = figures() else { return true };
    let may = f.used + PLACED_SINCE.load(Relaxed) + bytes <= place_limit(&f, crate::host::uma_opt());
    if may {
        PLACED_SINCE.fetch_add(bytes, Relaxed);
    }
    may
}

/// What the use may come to by placing copies in the card's memory: on an
/// AMD APU the target, elsewhere four fifths of the budget.
fn place_limit(f: &Figures, uma: bool) -> u64 {
    if uma { f.target() } else { f.budget / 10 * 8 }
}

/// Bytes still available under the VRAM placement line for promoting
/// previously spilled read-only shadows ([`placeline::mover`]).
fn placement_room() -> u64 {
    let Some(f) = figures() else { return 0 };
    place_limit(&f, crate::host::uma_opt()).saturating_sub(f.used.saturating_add(PLACED_SINCE.load(Relaxed)))
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`], or on an AMD UMA APU whose effective
/// memory is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `LARP_ALIAS_SHARE=1` or `0` (also `true`/`on`/`yes` or `false`/`off`/`no`)
/// says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| parse_alias_share_override(std::env::var_os("LARP_ALIAS_SHARE").as_deref()));
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => {
            let uma = crate::host::uma_opt();
            figures().is_some_and(|f| {
                *BY_BUDGET.get_or_init(|| {
                    let effective = if uma {
                        crate::host::host_if_initialized()
                            .map_or(f.budget, |h| h.effective_gpu_memory().max(f.budget))
                    } else {
                        f.budget
                    };
                    shares_under(effective)
                })
            })
        }
    })
}

/// Whether the small host copies are packed into heaps they share
/// (`crate::copyheaps`): on an AMD card whose budget is under
/// [`SHARE_UNDER`], on Windows ([`packs_on`]), where a committed buffer of
/// 64 KiB takes 256 KiB, or on an AMD UMA APU (`uma_opt`). Packing saves
/// memory and nothing else, so other cards make each copy committed.
/// `LARP_PACK_COPIES=1` or `0` says it for the run, whatever the card.
pub(crate) fn pack_copies() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("LARP_PACK_COPIES").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run, as
    // [`share_pool`].
    static BY_CARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_CARD.get() {
        Some(&pack) => pack,
        None => figures().is_some_and(|f| {
            *BY_CARD.get_or_init(|| {
                packs_on(
                    crate::host::host().is_some_and(|h| h.is_amd()),
                    crate::host::on_wine(),
                    f.budget,
                    crate::host::uma_opt(),
                )
            })
        }),
    })
}

fn shares_under(budget: u64) -> bool {
    budget < SHARE_UNDER
}

/// [`pack_copies`]' rule by the card: an AMD UMA APU (`uma`) or any native
/// Windows AMD card (`amd && !wine`) packs small buffers into shared
/// `DEFAULT` heaps (`crate::copyheaps`), eliminating AMD's 4x 256 KiB
/// per-committed-resource alignment bloat (`~1 GB` saved on 16 GB RX 9070 XT)
/// and mid-frame `CreateCommittedResource` stalls. Under Wine each copy stays
/// committed unless `LARP_PACK_COPIES=1`.
fn packs_on(amd: bool, wine: bool, _budget: u64, uma: bool) -> bool {
    uma || (amd && !wine)
}

/// Parses `LARP_ALIAS_SHARE` using the shared switch words (case-insensitive,
/// surrounding whitespace ignored). Blank or unrecognised values return `None`
/// so the automatic `< 12 GiB` budget rule applies.
fn parse_alias_share_override(value: Option<&std::ffi::OsStr>) -> Option<bool> {
    match larp_core::switch::word_in("LARP_ALIAS_SHARE", value, &["1", "true", "on", "yes", "0", "false", "off", "no"]) {
        Some("1" | "true" | "on" | "yes") => Some(true),
        Some("0" | "false" | "off" | "no") => Some(false),
        _ => None,
    }
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]) and AMD Windows small copies pack ([`packs_on`]): as a
/// Series S, with a host copy each, the layer held 9.4 to 9.7 GB on the card.
/// A 12 GB card's DXGI process budget is typically 10.5 to 11.2 GiB, while a
/// 16 GB card reports ~14.5 to 15.2 GiB, so 12 GiB covers 8–12 GB cards
/// without affecting 16+ GB cards.
pub(crate) const SHARE_UNDER: u64 = 12 << 30;

/// The bytes [`may_place`] allowed since the last look at the system.
static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        let taken = crate::texheap::bytes().map_or(0, |[_, taken]| taken.saturating_sub(all.saturating_sub(pooled)));
        let [moved, moved_bytes, dropped, no_room] = crate::mips::compacted();
        format!(
            "; the streamed textures' heaps: {blocks} blocks ({} MB pooled, {} MB of them taken), {} MB in heaps of one \
             texture; compacted since the start: {moved} textures moved ({} MB), {dropped} kept ones dropped from \
             sparse heaps, {no_room} moves with no room",
            mb(pooled),
            mb(taken),
            mb(all.saturating_sub(pooled)),
            mb(moved_bytes)
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn alias_pool_shares_on_8_to_12_gb_budgets_only() {
        let gb = |n: u64| n << 30;
        // 8 GB card (~6.5–7.4 GiB budget) and 12 GB card (~10.5–11.2 GiB budget): shared.
        assert!(shares_under(gb(6) + (512 << 20)));
        assert!(shares_under(gb(11)));
        assert!(shares_under(gb(12) - 1));
        // 12 GiB budget and 16+ GB cards (~14.5+ GiB budget): unshared.
        assert!(!shares_under(gb(12)));
        assert!(!shares_under(gb(14) + (512 << 20)));
        assert!(!shares_under(gb(23)));
    }

    #[test]
    fn copies_are_packed_only_on_an_amd_card_short_of_memory() {
        let gb = |n: u64| n << 30;
        // Native Windows AMD cards (8/12/16+ GB) pack small copies to avoid 4x 256 KiB bloat.
        assert!(packs_on(true, false, gb(6) + (512 << 20), false));
        assert!(packs_on(true, false, gb(11), false));
        assert!(packs_on(true, false, gb(12) - 1, false));
        assert!(packs_on(true, false, gb(12), false));
        assert!(packs_on(true, false, gb(15), false));
        // Non-AMD discrete cards stay committed unless LARP_PACK_COPIES=1.
        assert!(!packs_on(false, false, gb(6), false));
        assert!(!packs_on(false, false, gb(11), false));
        assert!(!packs_on(false, false, gb(23), false));
        // Native AMD UMA APU packs regardless of budget.
        assert!(packs_on(true, false, gb(20), true));
    }

    #[test]
    fn copies_are_not_packed_by_default_under_wine() {
        let gb = |n: u64| n << 30;
        // The same 8–12 GB AMD cards under vkd3d-proton: not measured there,
        // so as before.
        assert!(!packs_on(true, true, gb(6) + (512 << 20), false));
        assert!(!packs_on(true, true, gb(12) - 1, false));
        assert!(!packs_on(false, true, gb(6), false));
    }

    #[test]
    fn uma_budget_cap_figures_reserve_and_place_limit() {
        const MB: u64 = 1 << 20;
        const GB: u64 = 1 << 30;
        assert_eq!(uma_budget_cap(8014 * MB, 12107 * MB), 12288 * MB);
        assert_eq!(uma_budget_cap(16384 * MB, 8192 * MB), 16384 * MB);
        assert_eq!(uma_budget_cap(4096 * MB, 6144 * MB), 7168 * MB);
        assert_eq!(uma_budget_cap(0, 0), 0);
        assert_eq!(uma_budget_cap(512 * MB, 0), 0);

        assert_eq!(uma_figures(false, 10 * GB, 3 * GB, 8 * GB, GB, 0), (10 * GB, 3 * GB));
        assert_eq!(uma_figures(true, 8014 * MB, 2 * GB, 12000 * MB, GB, 12288 * MB), (12288 * MB, 3 * GB));
        assert_eq!(uma_figures(true, 19 * GB, 2 * GB, 8 * GB, GB, 0), (19 * GB, 2 * GB));

        assert_eq!(reserve_for(16 * GB, true), 128 * MB);
        assert_eq!(reserve_for(16 * GB, false), GB);

        let f = Figures { budget: 16 * GB, system: 16 * GB, used: 0 };
        assert_eq!(place_limit(&f, true), f.target());
        assert_eq!(place_limit(&f, false), 16 * GB / 10 * 8);
    }

    #[test]
    fn alias_share_override_accepts_switch_words_and_whitespace() {
        for on in ["1", "true", "TRUE", "on", " yes ", " 1 "] {
            assert_eq!(parse_alias_share_override(Some(OsStr::new(on))), Some(true), "{on:?}");
        }
        for off in ["0", "false", "FALSE", "off", " no ", " 0 "] {
            assert_eq!(parse_alias_share_override(Some(OsStr::new(off))), Some(false), "{off:?}");
        }
        for auto in [None, Some(""), Some("   "), Some("auto"), Some("maybe")] {
            assert_eq!(parse_alias_share_override(auto.map(OsStr::new)), None, "{auto:?}");
        }
    }

    const PRESSED: Sample = Sample { refused: 1000, card_over: false, card_over_budget: false };
    const CALM: Sample = Sample { refused: 0, card_over: false, card_over_budget: false };

    fn run(p: &mut Pressure, s: Sample, frames: u32) -> Vec<u32> {
        (0..frames).filter_map(|_| p.step(s)).collect()
    }

    #[test]
    fn far_bands_are_thinned_first_and_the_nearest_last() {
        for level in 0..=MOST_PRESSURE {
            for band in 0..3 {
                assert!(adaptive_drop(level, band) >= adaptive_drop(level, band + 1), "level {level} band {band}");
            }
            if level < MOST_PRESSURE {
                for band in 0..=3 {
                    assert!(adaptive_drop(level, band) <= adaptive_drop(level + 1, band));
                }
            }
        }
        assert_eq!((0..=3).map(|b| adaptive_drop(0, b)).collect::<Vec<_>>(), [0, 0, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(1, b)).collect::<Vec<_>>(), [1, 1, 0, 0]);
        assert_eq!((0..=3).map(|b| adaptive_drop(MOST_PRESSURE, b)).collect::<Vec<_>>(), [2, 2, 2, 2]);
    }

    #[test]
    fn a_card_with_room_is_never_thinned() {
        let mut p = Pressure::default();
        assert!(run(&mut p, CALM, 10_000).is_empty());
        assert_eq!(p.level, 0);
    }

    #[test]
    fn refusals_raise_fast_and_calm_lowers_slowly() {
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        // Held at the most while refusals continue.
        assert!(run(&mut p, PRESSED, 1000).is_empty());
        // Zero refusals and VRAM under target counts as calm (even with a full
        // streamed pool, `#6865`) and steps thinning back down after LOWER_FRAMES.
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES - 1), Vec::<u32>::new());
        assert_eq!(run(&mut p, CALM, 1), [3]);
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES * 3), [2, 1, 0]);
        // The card past its target presses as refusals do.
        let mut q = Pressure::default();
        assert_eq!(run(&mut q, Sample { refused: 0, card_over: true, card_over_budget: false }, RAISE_FRAMES), [1]);
    }

    #[test]
    fn a_small_cards_target_leaves_a_thirty_second_of_its_budget() {
        let f = |budget: u64| Figures { budget, system: budget, used: 0 };
        // A 6 GB laptop's budget: 5226 MB, the target 163 MB under it.
        assert_eq!(f(5226 << 20).target() >> 20, 5226 - 5226 / 32 - 1);
        // A small budget keeps the least margin.
        assert_eq!(f(4096 << 20).target(), (4096 - 160) << 20);
        // A large one a thirty-second.
        assert_eq!(f(16 << 30).target(), (16 << 30) - (512 << 20));
    }

    #[test]
    fn the_card_past_its_target_thins_far_bands_only_and_holds() {
        const OVER: Sample = Sample { refused: 0, card_over: true, card_over_budget: false };
        let mut p = Pressure::default();
        // Raised to the card's most and held there, however long.
        assert_eq!(run(&mut p, OVER, 100_000), (1..=CARD_OVER_MOST).collect::<Vec<_>>());
        // Refusals raise past it; the card past its target alone then
        // lowers back to its most, not below.
        let hot = Sample { refused: 5, card_over: true, card_over_budget: false };
        assert_eq!(run(&mut p, hot, RAISE_FRAMES * 2), [3, 4]);
        let levels = run(&mut p, OVER, 1_000_000);
        assert_eq!(levels.last(), Some(&CARD_OVER_MOST));
        assert!(levels.iter().all(|&l| l >= CARD_OVER_MOST));
    }

    #[test]
    fn the_card_past_its_os_budget_steps_to_max_pressure_and_recovers() {
        const OVER_BUDGET: Sample = Sample { refused: 0, card_over: true, card_over_budget: true };
        const OVER_TARGET: Sample = Sample { refused: 0, card_over: true, card_over_budget: false };
        let mut p = Pressure::default();
        assert_eq!(run(&mut p, OVER_BUDGET, RAISE_FRAMES * MOST_PRESSURE), [1, 2, 3, 4]);
        assert!(run(&mut p, OVER_BUDGET, 10_000).is_empty());
        // Dropping back under the OS budget (still over target) relaxes to CARD_OVER_MOST.
        let levels = run(&mut p, OVER_TARGET, 1_000_000);
        assert_eq!(levels.last(), Some(&CARD_OVER_MOST));
        // Dropping under target relaxes all the way to 0.
        let levels = run(&mut p, CALM, 1_000_000);
        assert_eq!(levels.last(), Some(&0));
    }

    #[test]
    fn a_lowering_undone_soon_after_asks_for_a_longer_calm() {
        let mut p = Pressure::default();
        run(&mut p, PRESSED, RAISE_FRAMES * 2);
        assert_eq!(p.level, 2);
        assert_eq!(run(&mut p, CALM, LOWER_FRAMES), [1]);
        // Pressed again at once: a bounce.
        assert_eq!(run(&mut p, PRESSED, RAISE_FRAMES), [2]);
        assert_eq!(p.bounces, 1);
        assert!(run(&mut p, CALM, LOWER_FRAMES * 2 - 1).is_empty());
        assert_eq!(run(&mut p, CALM, 1), [1]);
        // Bounces are bounded.
        for _ in 0..10 {
            run(&mut p, PRESSED, RAISE_FRAMES);
            run(&mut p, CALM, LOWER_FRAMES << MOST_BOUNCES);
        }
        assert!(p.bounces <= MOST_BOUNCES);
    }

    #[test]
    fn parse_max_texture_dim_handles_off_defaults_and_bounds() {
        assert_eq!(parse_max_texture_dim(None), 0);
        assert_eq!(parse_max_texture_dim(Some("")), 0);
        assert_eq!(parse_max_texture_dim(Some("0")), 0);
        assert_eq!(parse_max_texture_dim(Some("off")), 0);
        assert_eq!(parse_max_texture_dim(Some("full")), 0);
        assert_eq!(parse_max_texture_dim(Some("128")), 0);
        assert_eq!(parse_max_texture_dim(Some("512")), 512);
        assert_eq!(parse_max_texture_dim(Some("1024")), 1024);
        assert_eq!(parse_max_texture_dim(Some("8192")), 4096);
    }

    #[test]
    fn budget_event_parser_and_invalidate_look_work_cleanly() {
        assert!(parse_budget_event(None));
        assert!(parse_budget_event(Some("")));
        assert!(parse_budget_event(Some("1")));
        assert!(parse_budget_event(Some("on")));
        assert!(!parse_budget_event(Some("0")));
        assert!(!parse_budget_event(Some("off")));
        assert!(!parse_budget_event(Some("false")));
        assert!(!parse_budget_event(Some("no")));

        {
            let mut l = LOOK.lock().unwrap();
            l.at = Some(Instant::now());
        }
        invalidate_look();
        assert!(LOOK.lock().unwrap().at.is_none());

        // Start, join, and clean up a real Win32 event watcher without leaking handles.
        assert!(!start_budget_watch(windows::Win32::Foundation::HANDLE::default(), 0));
        if budget_event_enabled() {
            // SAFETY: private auto-reset Win32 event created for this test.
            let event = unsafe {
                windows::Win32::System::Threading::CreateEventW(None, false, false, None)
                    .expect("CreateEventW")
            };
            assert!(start_budget_watch(event, 42));
            assert_eq!(BUDGET_WATCH_COOKIE.load(std::sync::atomic::Ordering::Acquire), 42);
            assert!(BUDGET_WATCH_REGISTERED.load(std::sync::atomic::Ordering::Acquire));
            stop_budget_watch();
            assert_eq!(BUDGET_WATCH_EVENT.load(std::sync::atomic::Ordering::Acquire), 0);
            assert!(!BUDGET_WATCH_REGISTERED.load(std::sync::atomic::Ordering::Acquire));
            assert!(BUDGET_WATCH_THREAD.lock().unwrap().is_none());
            // Idempotent second stop.
            stop_budget_watch();
        }
    }
}
