//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! By default, a graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with. Set `keep_graphics_pipelines = on` or
//! `LARP_KEEP_GRAPHICS_PIPELINES=1` to retain those pipelines through first use.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]). With `LARP_DEFER_CACHED_COMPUTE=1`
//! and a supported title watchdog, an existing cached compute pipeline is
//! loaded on first dispatch. Newly compiled compute pipelines stay resident.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// Atomic slot holding `Option<HostPipeline>` with zero-cost lock-free reads
/// (`Acquire` load) like `OnceLock`, plus optional LRU eviction back to unset
/// (`MADE_UNSET`) when `LARP_MAX_RESIDENT_MB` is set.
struct MadeSlot(AtomicUsize);

const MADE_UNSET: usize = 0;
const MADE_NONE: usize = 1;

impl MadeSlot {
    const fn new() -> Self {
        Self(AtomicUsize::new(MADE_UNSET))
    }

    #[inline]
    fn get(&self) -> Option<Option<&HostPipeline>> {
        match self.0.load(Ordering::Acquire) {
            MADE_UNSET => None,
            MADE_NONE => Some(None),
            ptr => {
                // SAFETY: `ptr` was allocated via `Box::into_raw` and remains
                // valid for at least the current frame (uncapped: until `Pending`
                // drops; capped: held as a raw pointer through a 16-frame CPU
                // quarantine and GPU fence retirement before `Box::from_raw`).
                Some(Some(unsafe { &*(ptr as *const HostPipeline) }))
            }
        }
    }

    #[inline]
    fn get_seq_cst(&self) -> Option<Option<&HostPipeline>> {
        match self.0.load(Ordering::SeqCst) {
            MADE_UNSET => None,
            MADE_NONE => Some(None),
            ptr => {
                // SAFETY: see [`Self::get`].
                Some(Some(unsafe { &*(ptr as *const HostPipeline) }))
            }
        }
    }

    fn set(&self, value: Option<HostPipeline>) -> bool {
        const { assert!(std::mem::align_of::<HostPipeline>() >= 2) };
        let encoded = match value {
            None => MADE_NONE,
            Some(p) => Box::into_raw(Box::new(p)) as usize,
        };
        if self
            .0
            .compare_exchange(MADE_UNSET, encoded, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            true
        } else {
            if encoded > MADE_NONE {
                // SAFETY: we created `encoded` via `Box::into_raw` and failed to publish it.
                unsafe { drop(Box::from_raw(encoded as *mut HostPipeline)) };
            }
            false
        }
    }

    /// Atomically removes a materialized pipeline pointer back to `MADE_UNSET`,
    /// returning it as a raw `*mut HostPipeline` (never re-boxing while a
    /// recording thread could still hold a shared `&HostPipeline` borrow).
    fn take_evictable(&self) -> Option<*mut HostPipeline> {
        let mut cur = self.0.load(Ordering::SeqCst);
        loop {
            if cur <= MADE_NONE {
                return None;
            }
            match self.0.compare_exchange_weak(cur, MADE_UNSET, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(cur as *mut HostPipeline),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for MadeSlot {
    fn drop(&mut self) {
        let raw = *self.0.get_mut();
        if raw > MADE_NONE {
            // SAFETY: sole owner in Drop; `raw` came from `Box::into_raw`.
            unsafe { drop(Box::from_raw(raw as *mut HostPipeline)) };
        }
    }
}

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    queue_state: AtomicU8,
    /// The worker making it now, as its index plus one; 0 while no worker
    /// is ([`Queue::pop`] sets it, the worker clears it when done): whose
    /// priority a thread that waits for it raises ([`boost_maker`]).
    maker: AtomicU32,
    made: MadeSlot,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// Last frame a draw asked for this pipeline (updated only when
    /// `LARP_MAX_RESIDENT_MB > 0` for LRU eviction ordering).
    last_used_frame: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Created by the title during its world's load (after the menu's hold,
    /// before the render phases): made and kept, since the world draws it
    /// within seconds ([`created`]).
    world: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// A budgeted wait already dropped a draw or dispatch with this
    /// pipeline: never budget-drop it again (`ready` waits in full), so a
    /// one-time draw unknown to [`Pending::lasting`] can only be lost once
    /// per pipeline, not forever (#335).
    dropped_once: AtomicBool,
    /// First steady-3D frame where an uncached non-lasting graphics pipeline
    /// was offloaded to background workers (`u64::MAX` = not offloaded yet),
    /// bounding async compile deferral to [`ASYNC_COMPILE_MAX_SKIP_FRAMES`].
    first_async_skip_frame: AtomicU64,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    /// Whether this pipeline is currently accounted for in [`ESSENTIAL_WAITING`].
    /// Mutated only under [`QUEUE`]'s lock (`Queue::push` sets it, `Queue::pop`
    /// and `claim` swap it to `false` and pass the ownership token to the
    /// completion path so `ESSENTIAL_WAITING` stays in a strict 1-to-1 bijection).
    essential_queued: AtomicBool,
    /// Whether this pipeline has already been counted once in [`SMART_DEFERRED`].
    deferred_counted: AtomicBool,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>) -> Pending {
        let described = graphics.as_deref().map(GraphicsState::describe);
        Self::new_described(shaders, graphics, described.as_deref().unwrap_or(""))
    }

    pub(crate) fn new_described(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Arc<GraphicsState>>,
        described: &str,
    ) -> Pending {
        let key = key_of_described(shaders.iter().map(|s| (s.stage, s.hash.as_str())), described);
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: MadeSlot::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            last_used_frame: AtomicU64::new(0),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            first_async_skip_frame: AtomicU64::new(u64::MAX),
            base: None,
            essential_queued: AtomicBool::new(false),
            deferred_counted: AtomicBool::new(false),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            maker: AtomicU32::new(0),
            made: MadeSlot::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            last_used_frame: AtomicU64::new(0),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_once: AtomicBool::new(false),
            first_async_skip_frame: AtomicU64::new(u64::MAX),
            base: Some(base.clone()),
            essential_queued: AtomicBool::new(false),
            deferred_counted: AtomicBool::new(false),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Publishes `made` into `self.made`, monotonically stamping
    /// `last_used_frame` BEFORE publication when `touch_frame` is true, and
    /// transitions `queue_state` from `MAKING` -> `MADE` so resident LRU
    /// eviction can distinguish completed pipelines from in-flight makers.
    fn finish_made(&self, made: Option<HostPipeline>, frame: u64, touch_frame: bool) -> bool {
        if touch_frame {
            self.last_used_frame.fetch_max(frame, Ordering::SeqCst);
        }
        let stored = self.made.set(made);
        self.queue_state.store(MADE, Ordering::Release);
        std::sync::atomic::fence(Ordering::SeqCst);
        stored
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(self: &Arc<Self>) {
        if self.made.get().is_some() {
            return;
        }
        // The driver's compiler crashed on this pipeline before: never made,
        // without waking a worker. Ported from RedHex, from eikkapine/jaxe
        // amd 09023980 (larp #208: amdxc64.dll+0x861b9f).
        if is_bad_key(&self.key) {
            SKIPPED_BAD.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(pipeline = %self.key, shaders = ?self.shaders, "pipeline: not made, the driver's compiler crashed on it before (LARP_WARM_BAD=0: the list is unread)");
            let _ = self.finish_made(None, 0, false);
            notify_done();
            return;
        }
        if let Some(why) = left_out(&self.shaders) {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            let _ = self.finish_made(None, 0, false);
            notify_done();
            return;
        }
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        };
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // Only defer a cached compute pipeline when dispatch is guaranteed to wait.
        // The heartbeat may not yet be installed when the first warm-up workers start.
        // In resident mode an existing blob must still become a live D3D12
        // object during warmup, including for a quad-mask variant. Graphics
        // pipelines that draws asked for in earlier runs (`drawn-pipelines.txt`)
        // are also kept resident unless opted out or Windows commit headroom is low.
        let compute = self.computes();
        let watchdog_ready = HEARTBEAT.load(Ordering::Relaxed) != 0 && waits_for_all();
        let defer_compute = compute
            && !self.shaders.iter().any(|s| s.cull)
            && !early_pipeline(&self.key)
            && should_defer_compute(
                defer_compute_policy(),
                has_dispatched_compute_history(),
                dispatched_compute_before(&self.key),
                watchdog_ready,
                manifest_blob_on_disk(&self.key),
            );
        let resident_cap = max_resident_bytes();
        let resident_prewarm_full =
            !compute && resident_cap > 0 && RESIDENT_BYTES.load(Ordering::Relaxed) >= resident_cap / 2;
        let keep_drawn = !compute && !resident_prewarm_full && keep_drawn_pipeline(&self.key);
        // Loading draw history for the first time can publish a commit pause.
        let commit_low = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
        // A quad mask variant is kept once made, under the same commit
        // guard as the drawn ones: the runs list a few hundred
        // (`super::created::note_quad`) and make them while the title is
        // held; released there, each was made again at its first draw, and
        // drawn whole with its base pipeline until then ([`ready`]), which
        // shows (dithered clouds flickering).
        let keep_quad = !compute && !resident_prewarm_full && keeps_quad_variant(self.base.is_some(), commit_low);
        // One the title created during its world's load (`LARP_KEEP_WORLD_LOAD`)
        // is made and kept too, as if a draw had asked for it, under the same
        // commit guard as the drawn ones and the quad mask variants.
        let world = !compute
            && !resident_prewarm_full
            && kept_under_commit_guard(self.world.load(Ordering::Relaxed), commit_low);
        let always_keep = (compute && !defer_compute) || (!resident_prewarm_full && keep_graphics_pipelines());
        let guarded = keep_drawn || keep_quad || world;
        let keep_resident = always_keep || kept_under_commit_guard(guarded, commit_low);
        let warming = self.needs_blob_only(keep_resident);
        // A pipeline made only for its blob, whose blob the warm manifest
        // names and is on disk, is passed over without being described
        // (`super::manifest`): no translation, no root signature.
        let expected = if warming { super::manifest::expected(&self.key) } else { None };
        let decision = super::manifest::warm_decision(
            super::manifest::mode(),
            warming,
            expected.is_some(),
            expected.as_deref().is_some_and(super::blobs::on_disk),
        );
        let skip = decision == super::manifest::Warm::Skip;
        let warmed = warm_or_make(
            skip,
            || {
                forget_described();
                let (made, passed) = super::blobs::unless_on_disk(warming, host);
                let name = super::blobs::take_last_name();
                let checked = match (decision, expected.as_deref()) {
                    (super::manifest::Warm::Verify, Some(expected)) => {
                        super::manifest::verified(&self.key, expected, name.as_deref())
                    }
                    _ => true,
                };
                if made.is_some() || passed {
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                } else if !checked {
                    super::manifest::forget(&self.key);
                }
                (made, passed)
            },
            || self.release_if_unasked(keep_resident),
            || {
                forget_described();
                let made = host();
                if made.is_some() {
                    let name = super::blobs::take_last_name();
                    super::manifest::note(&self.key, name, super::samplers::take_run_own());
                }
                made
            },
        );
        // Passed over and released: only now is it not made.
        let (passed_over, skipped) = passed_over_counted(skip, warmed.is_none());
        if passed_over {
            super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
        }
        if skipped {
            super::manifest::SKIPPED.fetch_add(1, Ordering::Relaxed);
        }
        let Some(made) = warmed else {
            std::sync::atomic::fence(Ordering::SeqCst);
            notify_done();
            return;
        };
        // A worker or the progress thread can pause retention while the driver builds.
        // A draw that asked meanwhile still wins under the queue lock in release_if_unasked.
        let keep_finished = always_keep
            || (made.is_some()
                && retain_built_graphics(guarded, &GUARDED_BUILDS, &DRAWN_COMMIT_LOW, refresh_drawn_commit_guard));
        if made.is_none() || !self.release_if_unasked(keep_finished) {
            if world && keep_finished && made.is_some() {
                WORLD_LOAD_KEPT.fetch_add(1, Ordering::Relaxed);
            }
            let has_pso = made.is_some();
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(has_pso), Ordering::Relaxed);
            let track_resident = !compute && has_pso && resident_cap > 0;
            let blob_bytes = if track_resident {
                let b = super::blobs::take_last_blob_bytes();
                if b > 0 { b } else { DEFAULT_RESIDENT_PIPELINE_BYTES }
            } else {
                0
            };
            let frame = if track_resident { crate::frame::current() } else { 0 };
            let stored = self.finish_made(made, frame, track_resident);
            if stored && track_resident {
                register_resident_graphics(self, blob_bytes, frame, resident_cap);
            }
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            if let Some(pso) = made {
                // Never drop a warmed/COLD_BG driver PSO inline while GPU flights
                // are active: `host::retire` drops immediately when the GPU is idle
                // (startup prewarm) and defers past in-flight fences during active
                // rendering so `amdxc64` never tears down PSO state concurrently
                // with live submissions.
                crate::host::retire(ReleasedPipeline(pso));
            }
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        notify_done();
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Leaves a disk-warmed pipeline available to be queued by its first
    /// draw. An ask racing the warmup observes this change under QUEUE.
    pub(super) fn release_if_unasked(&self, keep_resident: bool) -> bool {
        if keep_resident {
            return false;
        }
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.load(Ordering::Relaxed) != u64::MAX {
            return false;
        }
        self.warmed.store(true, Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        true
    }

    pub(super) fn needs_blob_only(&self, keep_resident: bool) -> bool {
        !keep_resident && self.asked.load(Ordering::Relaxed) == u64::MAX
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// What the host driver compiles for it, one key per shader ([`Queue::pop`]):
    /// the shared container (never freed), and the low bit for a quad mask
    /// variant's pixel stage, which is a program of its own.
    fn stage_keys(&self) -> impl Iterator<Item = usize> + '_ {
        let quad = self.base.is_some();
        self.shaders
            .iter()
            .map(move |s| Arc::as_ptr(s) as usize | usize::from(quad && s.stage == "pixel"))
    }


    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and a preformatted `GraphicsState::describe()` string.
pub(crate) fn key_of_described<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    described: &str,
) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(described.as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let described = graphics.map(GraphicsState::describe);
    key_of_described(shaders, described.as_deref().unwrap_or(""))
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

static KEEP_GRAPHICS_PIPELINES: OnceLock<bool> = OnceLock::new();

// The resident gameplay run reached about 65 GiB of process private commit.
// Warn about comparable workloads at startup without imposing a hard limit.
const STARTUP_COMMIT_HEADROOM_BYTES: u64 = 64 << 30;
const LOW_COMMIT_HEADROOM_BYTES: u64 = 8 << 30;
/// Stop retaining additional previously-drawn graphics pipelines once Windows
/// commit headroom drops below 4 GiB so 16-32 GiB PCs cannot OOM.
const DRAWN_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
/// Resume that retention once the headroom is back to 6 GiB or more: 2 GiB
/// above the floor, so a reading near it does not switch the pause on and
/// off every sample (#2446).
const DRAWN_RESUME_COMMIT_HEADROOM_BYTES: u64 = 6 << 30;
const DRAWN_COMMIT_CHECK_STRIDE: u64 = 64;
const COMMIT_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

static GUARDED_BUILDS: AtomicU64 = AtomicU64::new(0);
static DRAWN_COMMIT_LOW: AtomicBool = AtomicBool::new(false);
static DRAWN_COMMIT_WARNED: AtomicBool = AtomicBool::new(false);

fn parse_keep_drawn_pipelines(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn keep_drawn_pipelines_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        // The same reading as the preload run's own check (`preload_asked`),
        // so `LARP_PRELOAD=0 ` (cmd keeps the space) is a normal run here too.
        let preload = preload_asked(std::env::var("LARP_PRELOAD").ok().as_deref());
        !preload && parse_keep_drawn_pipelines(std::env::var("LARP_KEEP_DRAWN_PIPELINES").ok().as_deref())
    })
}

fn drawn_commit_headroom_low(headroom_bytes: u64) -> bool {
    headroom_bytes < DRAWN_LOW_COMMIT_HEADROOM_BYTES
}

/// Count only candidates subject to the commit guard. An ordinary draw on every
/// stride boundary of the overall graphics counter used to suppress every sample.
fn retain_built_graphics(
    guarded: bool,
    builds: &AtomicU64,
    low: &AtomicBool,
    refresh: impl FnOnce(),
) -> bool {
    if !guarded || low.load(Ordering::Relaxed) {
        return false;
    }
    let previous = builds.fetch_add(1, Ordering::Relaxed);
    if previous % DRAWN_COMMIT_CHECK_STRIDE == DRAWN_COMMIT_CHECK_STRIDE - 1 {
        refresh();
    }
    !low.load(Ordering::Relaxed)
}

/// Whether the progress thread samples the system commit: for the
/// warnings of full graphics retention, for drawn-pipeline retention's
/// guard, and while the guard is paused whatever the settings (a quad mask
/// variant's worker pauses it with both off, and only a sample resumes it).
fn commit_sample_wanted(keep_graphics: bool, keep_drawn: bool, paused: bool) -> bool {
    keep_graphics || keep_drawn || paused
}

/// Whether the drawn-pipeline retention is paused after a reading of
/// `headroom_bytes`, given whether it was (`paused`): it pauses below the
/// floor, and resumes only from [`DRAWN_RESUME_COMMIT_HEADROOM_BYTES`] up.
/// A pause used to last the rest of the run, so one low reading (a browser
/// opening, or a page file Windows had not grown yet) stopped retention for
/// the whole session (#2446).
fn drawn_commit_paused(paused: bool, headroom_bytes: u64) -> bool {
    match paused {
        true => headroom_bytes < DRAWN_RESUME_COMMIT_HEADROOM_BYTES,
        false => drawn_commit_headroom_low(headroom_bytes),
    }
}

/// Reads the system commit and pauses or resumes the drawn-pipeline and
/// quad mask variant retention ([`drawn_commit_paused`]).
fn refresh_drawn_commit_guard() {
    // One refresh at a time, the sample taken under the lock: two callers
    // (workers, the progress thread) could otherwise store readings of
    // different moments out of order, and an older one clear a newer pause.
    let _one = GUARD_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(commit) = SystemCommit::sample() else {
        return;
    };
    apply_drawn_commit_guard(&commit);
}

/// Serializes [`refresh_drawn_commit_guard`].
static GUARD_REFRESH: Mutex<()> = Mutex::new(());

/// The pause or resume [`drawn_commit_paused`] gives for `commit`, said in
/// the log when it changes. Called with [`GUARD_REFRESH`] held.
fn apply_drawn_commit_guard(commit: &SystemCommit) {
    let was = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
    let paused = drawn_commit_paused(was, commit.headroom());
    if paused == was {
        return;
    }
    DRAWN_COMMIT_LOW.store(paused, Ordering::Relaxed);
    if paused && !DRAWN_COMMIT_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            used_mib = commit.used >> 20,
            limit_mib = commit.limit >> 20,
            page_file_can_grow_mib = commit.growable() >> 20,
            headroom_mib = commit.headroom() >> 20,
            floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
            resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
            "pipelines: Windows commit headroom fell below 4 GiB; pausing drawn-pipeline and quad mask variant retention to avoid OOM until it is back to 6 GiB"
        );
    } else {
        tracing::info!(
            used_mib = commit.used >> 20,
            limit_mib = commit.limit >> 20,
            headroom_mib = commit.headroom() >> 20,
            "pipelines: drawn-pipeline and quad mask variant retention {}",
            if paused {
                "paused again (Windows commit headroom below 4 GiB)"
            } else {
                "resumed (Windows commit headroom back to 6 GiB or more)"
            }
        );
    }
}

/// Fallback per-pipeline memory estimate when `GetCachedBlob()` / blob length
/// is unavailable (e.g. `LARP_PIPELINE_BLOBS=0`).
const DEFAULT_RESIDENT_PIPELINE_BYTES: u64 = 256 << 10;
/// Idle grace frames before LRU evicts a resident graphics pipeline under cap.
const EVICT_IDLE_FRAMES: u64 = 60;
/// Tighter idle floor used only if the 60-frame pass still exceeds `cap`.
const EVICT_PRESSURE_IDLE_FRAMES: u64 = 30;
/// Frames an evicted raw `*mut HostPipeline` waits in CPU quarantine before GPU
/// fence retirement (`crate::host::retire`), guaranteeing no recording thread
/// (even if preempted across several frames) still holds a `&HostPipeline`
/// borrow before `Box::from_raw` runs in [`RetiredPipeline::drop`].
const EVICT_QUARANTINE_FRAMES: u64 = 16;

/// Parses `LARP_MAX_RESIDENT_MB` into bytes (`0` = disabled: zero eviction and
/// zero LRU overhead on AMD and on NVIDIA with the 2048 MiB shader-heap profile).
fn parse_max_resident_bytes(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
        .saturating_mul(1 << 20)
}

fn max_resident_bytes() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        let bytes = parse_max_resident_bytes(std::env::var("LARP_MAX_RESIDENT_MB").ok().as_deref());
        if bytes > 0 {
            tracing::info!(
                cap_mb = bytes >> 20,
                "pipelines: resident graphics pipeline LRU cap active (LARP_MAX_RESIDENT_MB)"
            );
        }
        bytes
    })
}

struct ResidentEntry {
    pending: Weak<Pending>,
    bytes: u64,
}

/// Released warmup/`COLD_BG` [`HostPipeline`] passed to `crate::host::retire`
/// so driver PSO teardown never runs inline while GPU submissions are in flight.
struct ReleasedPipeline(#[allow(dead_code)] HostPipeline);
// SAFETY: D3D12 PSO and root-signature COM interfaces are free-threaded.
unsafe impl Send for ReleasedPipeline {}

/// Evicted [`HostPipeline`] held as a raw pointer in quarantine and then passed
/// to `crate::host::retire` for post-fence GPU release.
///
/// Keeping the allocation as a raw `*mut HostPipeline` (never constructing a
/// `Box<HostPipeline>` until `Drop`) prevents Stacked Borrows / `noalias` UB if
/// a recording thread still holds a shared `&HostPipeline` borrow during the
/// quarantine window.
struct RetiredPipeline {
    ptr: *mut HostPipeline,
}
// SAFETY: D3D12 PSO and root-signature COM interfaces are free-threaded, and
// `ptr` is uniquely owned once `MadeSlot::take_evictable` clears the slot.
unsafe impl Send for RetiredPipeline {}

impl Drop for RetiredPipeline {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` came from `Box::into_raw` in `MadeSlot::set`, was
        // removed by `take_evictable`, waited out the 16-frame CPU quarantine,
        // and waited for in-flight GPU fences in `host::retire`.
        unsafe { drop(Box::from_raw(self.ptr)) };
    }
}

struct ResidentLru {
    entries: Vec<ResidentEntry>,
    bytes: u64,
    quarantine: VecDeque<(u64, RetiredPipeline)>,
}

static RESIDENT_LRU: Mutex<ResidentLru> = Mutex::new(ResidentLru {
    entries: Vec::new(),
    bytes: 0,
    quarantine: VecDeque::new(),
});
static RESIDENT_BYTES: AtomicU64 = AtomicU64::new(0);
static EVICTED_PIPELINES: AtomicU64 = AtomicU64::new(0);
static QUARANTINE_NEXT_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

/// Pure LRU eviction selector: picks oldest-used candidate indices until
/// remaining resident bytes drop to `85%` of `cap_bytes` (first honoring
/// [`EVICT_IDLE_FRAMES`], then [`EVICT_PRESSURE_IDLE_FRAMES`] if still above
/// `cap_bytes`). Returns empty when `cap_bytes == 0` or `total_bytes <= cap_bytes`.
fn select_lru_eviction_indices(
    candidates: &[(u64, u64)],
    total_bytes: u64,
    cap_bytes: u64,
    current_frame: u64,
) -> Vec<usize> {
    if cap_bytes == 0 || total_bytes <= cap_bytes || candidates.is_empty() {
        return Vec::new();
    }
    let target = (cap_bytes.saturating_mul(85)) / 100;
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by_key(|&i| (candidates[i].0, i));

    let mut picked = Vec::new();
    let mut picked_mask = vec![false; candidates.len()];
    let mut remaining = total_bytes;

    for &i in &order {
        if remaining <= target {
            break;
        }
        let (last_used, bytes) = candidates[i];
        if current_frame.saturating_sub(last_used) >= EVICT_IDLE_FRAMES {
            picked_mask[i] = true;
            picked.push(i);
            remaining = remaining.saturating_sub(bytes);
        }
    }
    if remaining > cap_bytes {
        for &i in &order {
            if remaining <= target {
                break;
            }
            if picked_mask[i] {
                continue;
            }
            let (last_used, bytes) = candidates[i];
            if current_frame.saturating_sub(last_used) >= EVICT_PRESSURE_IDLE_FRAMES {
                picked_mask[i] = true;
                picked.push(i);
                remaining = remaining.saturating_sub(bytes);
            }
        }
    }
    picked
}

fn drain_quarantine_locked(lru: &mut ResidentLru, current_frame: u64) -> Vec<RetiredPipeline> {
    let mut ready = Vec::new();
    while let Some(&(evicted_at, _)) = lru.quarantine.front() {
        if current_frame.saturating_sub(evicted_at) < EVICT_QUARANTINE_FRAMES {
            break;
        }
        if let Some((_, boxed)) = lru.quarantine.pop_front() {
            ready.push(boxed);
        }
    }
    let next = lru
        .quarantine
        .front()
        .map_or(u64::MAX, |&(at, _)| at.saturating_add(EVICT_QUARANTINE_FRAMES));
    QUARANTINE_NEXT_FRAME.store(next, Ordering::Relaxed);
    ready
}

fn drain_evicted_quarantine(current_frame: u64) {
    let to_retire = {
        let mut lru = RESIDENT_LRU.lock().unwrap_or_else(|e| e.into_inner());
        drain_quarantine_locked(&mut lru, current_frame)
    };
    for old in to_retire {
        crate::host::retire(old);
    }
}

/// Registers a newly resident graphics pipeline under `LARP_MAX_RESIDENT_MB`
/// and evicts least-recently-used idle graphics pipelines when over cap.
/// Never nests `lru_lock` and `queue_lock`.
fn register_resident_graphics_in(
    lru_lock: &Mutex<ResidentLru>,
    queue_lock: &Mutex<Queue>,
    p: &Arc<Pending>,
    bytes: u64,
    current_frame: u64,
    cap: u64,
    update_globals: bool,
) -> Vec<RetiredPipeline> {
    let (to_retire, victims) = {
        let mut lru = lru_lock.lock().unwrap_or_else(|e| e.into_inner());
        let to_retire = drain_quarantine_locked(&mut lru, current_frame);
        lru.entries.push(ResidentEntry {
            pending: Arc::downgrade(p),
            bytes,
        });
        lru.bytes = lru.bytes.saturating_add(bytes);
        let mut victims: Vec<(Arc<Pending>, u64)> = Vec::new();
        if lru.bytes > cap {
            // Reclaim dropped weak refs first so `lru.bytes` stays exact.
            // Keep non-`MADE` (e.g. `MAKING`) entries resident and counted in
            // `live_bytes`, but offer ONLY `MADE` entries to LRU eviction so a
            // non-evictable entry can never starve an idle `MADE` victim.
            let mut evictable: Vec<(ResidentEntry, Arc<Pending>)> = Vec::with_capacity(lru.entries.len());
            let mut pinned: Vec<ResidentEntry> = Vec::new();
            let mut live_bytes = 0u64;
            let mut pinned_bytes = 0u64;
            for entry in lru.entries.drain(..) {
                if let Some(arc) = entry.pending.upgrade()
                    && arc.made.get().is_some_and(|o| o.is_some())
                {
                    live_bytes = live_bytes.saturating_add(entry.bytes);
                    if arc.queue_state.load(Ordering::Acquire) == MADE {
                        evictable.push((entry, arc));
                    } else {
                        pinned_bytes = pinned_bytes.saturating_add(entry.bytes);
                        pinned.push(entry);
                    }
                }
            }
            let candidates: Vec<(u64, u64)> = evictable
                .iter()
                .map(|(e, arc)| (arc.last_used_frame.load(Ordering::Relaxed), e.bytes))
                .collect();
            let chosen = select_lru_eviction_indices(&candidates, live_bytes, cap, current_frame);
            if chosen.is_empty() {
                lru.entries = pinned;
                lru.entries.extend(evictable.into_iter().map(|(e, _)| e));
                lru.bytes = live_bytes;
            } else {
                let mut mask = vec![false; evictable.len()];
                for idx in chosen {
                    mask[idx] = true;
                }
                let mut kept_bytes = pinned_bytes;
                lru.entries = pinned;
                for (i, (entry, arc)) in evictable.into_iter().enumerate() {
                    if mask[i] {
                        victims.push((arc, entry.bytes));
                    } else {
                        kept_bytes = kept_bytes.saturating_add(entry.bytes);
                        lru.entries.push(entry);
                    }
                }
                lru.bytes = kept_bytes;
            }
        }
        if update_globals {
            RESIDENT_BYTES.store(lru.bytes, Ordering::Relaxed);
        }
        (to_retire, victims)
    };

    let mut newly_evicted: Vec<RetiredPipeline> = Vec::new();
    let mut put_back: Vec<ResidentEntry> = Vec::new();
    for (victim, victim_bytes) in victims {
        let evicted = {
            let _queue = queue_lock.lock().unwrap_or_else(|e| e.into_inner());
            let idle = current_frame.saturating_sub(victim.last_used_frame.load(Ordering::SeqCst));
            if victim.queue_state.load(Ordering::Acquire) == MADE && idle >= EVICT_PRESSURE_IDLE_FRAMES {
                if let Some(ptr) = victim.made.take_evictable() {
                    victim.warmed.store(true, Ordering::Relaxed);
                    victim.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                    Some(RetiredPipeline { ptr })
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(retired) = evicted {
            newly_evicted.push(retired);
        } else if victim.made.get().is_some_and(|o| o.is_some()) {
            put_back.push(ResidentEntry {
                pending: Arc::downgrade(&victim),
                bytes: victim_bytes,
            });
        }
    }

    if !newly_evicted.is_empty() || !put_back.is_empty() {
        let count = newly_evicted.len() as u64;
        if update_globals && count > 0 {
            let total = EVICTED_PIPELINES.fetch_add(count, Ordering::Relaxed) + count;
            if total == count || total.is_power_of_two() {
                tracing::debug!(
                    evicted_now = count,
                    evicted_total = total,
                    resident_mb = RESIDENT_BYTES.load(Ordering::Relaxed) >> 20,
                    cap_mb = cap >> 20,
                    "pipelines: evicted idle graphics pipelines to honor LARP_MAX_RESIDENT_MB"
                );
            }
        }
        let mut lru = lru_lock.lock().unwrap_or_else(|e| e.into_inner());
        for entry in put_back {
            lru.bytes = lru.bytes.saturating_add(entry.bytes);
            lru.entries.push(entry);
        }
        for retired in newly_evicted {
            lru.quarantine.push_back((current_frame, retired));
        }
        if update_globals {
            let next = lru
                .quarantine
                .front()
                .map_or(u64::MAX, |&(at, _)| at.saturating_add(EVICT_QUARANTINE_FRAMES));
            QUARANTINE_NEXT_FRAME.store(next, Ordering::Relaxed);
            RESIDENT_BYTES.store(lru.bytes, Ordering::Relaxed);
        }
    }

    to_retire
}

fn register_resident_graphics(p: &Arc<Pending>, bytes: u64, current_frame: u64, cap: u64) {
    let to_retire =
        register_resident_graphics_in(&RESIDENT_LRU, &QUEUE, p, bytes, current_frame, cap, true);
    for old in to_retire {
        crate::host::retire(old);
    }
}

/// VRAM-tiered startup pre-retention cap for `drawn-pipelines.txt`.
/// Keeps 8/12 GB cards safely inside shader-heap and commit limits while
/// letting 16+ GB cards keep a full open-world route resident without waits.
fn drawn_resident_cap(dedicated_vram_bytes: u64) -> usize {
    const GIB_8: u64 = 8 << 30;
    const GIB_12: u64 = 12 << 30;
    if dedicated_vram_bytes == 0 {
        4_500
    } else if dedicated_vram_bytes <= GIB_8 {
        2_500
    } else if dedicated_vram_bytes <= GIB_12 {
        4_500
    } else {
        8_000
    }
}

/// Combines VRAM tiering with optional `LARP_MAX_RESIDENT_MB` so startup
/// pre-retention leaves half the resident budget open for live gameplay.
fn drawn_resident_cap_for(dedicated_vram_bytes: u64, resident_cap_bytes: u64) -> usize {
    let base = drawn_resident_cap(dedicated_vram_bytes);
    if resident_cap_bytes == 0 {
        return base;
    }
    let from_cap = ((resident_cap_bytes / 2) / DEFAULT_RESIDENT_PIPELINE_BYTES).max(64) as usize;
    base.min(from_cap)
}

fn drawn_keys() -> &'static HashSet<String> {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN.get_or_init(|| {
        let vram = crate::host::host_if_initialized().map_or(0, |h| h.adapter_memory());
        let cap = drawn_resident_cap_for(vram, max_resident_bytes());
        let (drawn, total) = super::created::drawn_bounded(cap);
        tracing::debug!(count = drawn.len(), total, cap, vram_mb = vram >> 20, "pipelines: bounded drawn-pipelines resident set");
        drawn
    })
}

fn drawn_before(key: &str) -> bool {
    drawn_keys().contains(key)
}

/// Unbounded historical drawn-pipeline set for Tier-1 disk prewarming
/// (`warming = true`, dropped immediately after `GetCachedBlob()` when outside
/// the VRAM-bounded resident set [`drawn_keys`]).
fn drawn_all_keys() -> &'static HashSet<String> {
    static DRAWN_ALL: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN_ALL.get_or_init(super::created::drawn_all)
}

fn drawn_ever(key: &str) -> bool {
    drawn_all_keys().contains(key)
}

fn note_drawn_residency_once() {
    static NOTED: std::sync::Once = std::sync::Once::new();
    NOTED.call_once(|| {
        refresh_drawn_commit_guard();
        let vram = crate::host::host_if_initialized().map_or(0, |h| h.adapter_memory());
        let cap = drawn_resident_cap(vram);
        tracing::info!(
            count = drawn_keys().len(),
            cap,
            vram_mb = vram >> 20,
            "pipelines: graphics pipelines draws asked for in earlier runs are kept resident (LARP_KEEP_DRAWN_PIPELINES=0 to disable)"
        );
    });
}

/// The host pipeline [`Pending::make`] ends with for a pipeline, or `None`
/// if it was passed over for its blob and released ([`Pending::release_if_unasked`]).
///
/// `skip`: the warm manifest passes it over (`super::manifest::Warm::Skip`)
/// without describing it; otherwise `describe` makes it, loads it or passes
/// it over for its blob on disk (`super::blobs::unless_on_disk`), returning
/// what it made and whether it passed it over. Passed over either way, it is
/// released only if nothing asked for it meanwhile: the warming decision was
/// taken before (`Pending::needs_blob_only`), and a draw that asked since
/// then, under the queue's lock, makes `release` refuse, so the pipeline is
/// made here (`host`) rather than left unmade for a draw waiting for it.
fn warm_or_make<T>(
    skip: bool,
    describe: impl FnOnce() -> (Option<T>, bool),
    release: impl FnOnce() -> bool,
    host: impl FnOnce() -> Option<T>,
) -> Option<Option<T>> {
    let (made, passed) = if skip { (None, true) } else { describe() };
    if !passed {
        return Some(made);
    }
    if release() {
        return None;
    }
    Some(host())
}

/// Which counters a pipeline [`warm_or_make`] passed over adds to:
/// `super::blobs::PASSED_OVER`, and `super::manifest::SKIPPED` when the warm
/// manifest passed it over (`skip`). Neither unless it was `released`: one a
/// draw asked for meanwhile is made after all, and is counted as made.
fn passed_over_counted(skip: bool, released: bool) -> (bool, bool) {
    (released, released && skip)
}

/// Forgets what this thread's last description left for the warm manifest
/// (`super::blobs::take_last_name`, `super::samplers::take_run_own`), before
/// [`Pending::make`] describes a pipeline: what it notes is that pipeline's.
fn forget_described() {
    let _ = super::blobs::take_last_name();
    let _ = super::blobs::take_last_blob_bytes();
    let _ = super::samplers::take_run_own();
}

/// Whether a quad mask variant is kept resident once made: yes, unless the
/// Windows commit headroom fell below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]), which pauses this retention as it does
/// the drawn pipelines'.
fn keeps_quad_variant(is_quad_variant: bool, commit_low: bool) -> bool {
    kept_under_commit_guard(is_quad_variant, commit_low)
}

/// Whether a pipeline `wanted` resident is kept: not while the Windows
/// commit headroom is below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]). The one guard of the quad mask variants
/// ([`keeps_quad_variant`]) and of the world's load (`LARP_KEEP_WORLD_LOAD`,
/// [`world_load_may_mark`]).
fn kept_under_commit_guard(wanted: bool, commit_low: bool) -> bool {
    wanted && !commit_low
}

fn keep_drawn_pipeline(key: &str) -> bool {
    if !keep_drawn_pipelines_enabled() {
        return false;
    }
    note_drawn_residency_once();
    !DRAWN_COMMIT_LOW.load(Ordering::Relaxed)
        && (drawn_before(key) || early_pipeline(key))
}

/// Pure 32-hex blake3 keys of opening/cutscene/gameplay early pipelines so even
/// a brand-new PC without `drawn-pipelines.txt` prewarms the essential set.
const BUNDLED_EARLY_PIPELINES: &str =
    include_str!("../../assets/early_pipelines/b99f876b74d4a77f.txt");

fn parse_key_list(text: &str) -> HashSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && is_hex(l, 32))
        .map(str::to_ascii_lowercase)
        .collect()
}

fn early_pipeline(key: &str) -> bool {
    static EARLY: OnceLock<HashSet<String>> = OnceLock::new();
    EARLY
        .get_or_init(|| parse_key_list(BUNDLED_EARLY_PIPELINES))
        .contains(key)
}

fn quad_before(key: &str) -> bool {
    static QUADS: OnceLock<HashSet<String>> = OnceLock::new();
    QUADS.get_or_init(super::created::quads).contains(key)
}

/// Startup prewarm scope (`LARP_PREWARM_MODE=smart|full`, default `smart`).
/// `LARP_PRELOAD=1` always uses `Full`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrewarmMode {
    /// Prewarms 100% of compute, drawn, quad-mask, depth-only shadow caster,
    /// and bundled early pipelines upfront; defers cold never-drawn graphics
    /// permutations to on-demand compilation (`ready`) with zero background
    /// compile threads during live gameplay.
    Smart,
    /// Prewarms every listed/created pipeline upfront (including cold graphics).
    Full,
}

fn parse_prewarm_mode(value: Option<&str>, preload: bool, keep_graphics: bool) -> PrewarmMode {
    if preload {
        return PrewarmMode::Full;
    }
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("full" | "all") => PrewarmMode::Full,
        Some("smart") => PrewarmMode::Smart,
        None | Some("") => {
            if keep_graphics {
                PrewarmMode::Full
            } else {
                PrewarmMode::Smart
            }
        }
        Some(other) => {
            let fallback = if keep_graphics { PrewarmMode::Full } else { PrewarmMode::Smart };
            tracing::warn!(value = other, ?fallback, "pipelines: unknown LARP_PREWARM_MODE, using default");
            fallback
        }
    }
}

fn prewarm_mode() -> PrewarmMode {
    static MODE: OnceLock<PrewarmMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let preload = preload_asked(std::env::var("LARP_PRELOAD").ok().as_deref());
        let keep_graphics = keep_graphics_pipelines();
        let mode = parse_prewarm_mode(
            std::env::var("LARP_PREWARM_MODE").ok().as_deref(),
            preload,
            keep_graphics,
        );
        tracing::info!(
            ?mode,
            preload,
            keep_graphics,
            "pipelines: prewarm mode (LARP_PREWARM_MODE=smart|full)"
        );
        mode
    })
}

/// Policy for deferring cached compute pipelines (`LARP_DEFER_CACHED_COMPUTE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeferComputePolicy {
    /// Explicitly enabled (`1`/`on`/`true`/`yes`): defer cached compute PSOs
    /// to first dispatch (still protected synchronously by `waits_for_all()`).
    Always,
    /// Explicitly disabled (`0`/`off`/`false`/`no`): keep all compute PSOs resident.
    Never,
    /// Default (unset): when `dispatched-compute.txt` has recorded history from
    /// an earlier run, keep previously dispatched compute PSOs resident and defer
    /// unvisited cached compute PSOs; on cold runs without history, keep all
    /// compute PSOs resident.
    Auto,
}

fn parse_defer_compute_policy(value: Option<&str>) -> DeferComputePolicy {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => DeferComputePolicy::Always,
        Some("0" | "off" | "false" | "no") => DeferComputePolicy::Never,
        _ => DeferComputePolicy::Auto,
    }
}

fn defer_compute_policy() -> DeferComputePolicy {
    static POLICY: OnceLock<DeferComputePolicy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let policy = parse_defer_compute_policy(std::env::var("LARP_DEFER_CACHED_COMPUTE").ok().as_deref());
        tracing::info!(
            ?policy,
            "pipelines: cached compute deferral policy (LARP_DEFER_CACHED_COMPUTE=auto|1|0)"
        );
        policy
    })
}

/// Whether a compute pipeline may be deferred to on-demand blob load on first
/// dispatch. NEVER defers unless the title watchdog + `waits_for_all()` are
/// active AND (in `Auto` mode) its compiled blob is ALREADY on disk — deferring
/// an uncompiled compute PSO to paused `COLD_BG` causes 2-5 second cold-compile
/// freezes during gameplay.
fn should_defer_compute(
    policy: DeferComputePolicy,
    has_dispatched_history: bool,
    was_dispatched: bool,
    watchdog_ready: bool,
    blob_on_disk: bool,
) -> bool {
    if !watchdog_ready {
        return false;
    }
    match policy {
        DeferComputePolicy::Always => true,
        DeferComputePolicy::Never => false,
        DeferComputePolicy::Auto => has_dispatched_history && !was_dispatched && blob_on_disk,
    }
}

/// Whether a compute pipeline belongs in the blocking essential hold set.
fn is_compute_essential(
    policy: DeferComputePolicy,
    has_dispatched_history: bool,
    was_dispatched: bool,
    watchdog_ready: bool,
    blob_on_disk: bool,
) -> bool {
    !should_defer_compute(policy, has_dispatched_history, was_dispatched, watchdog_ready, blob_on_disk)
}

/// Companion history file beside `drawn-pipelines.txt` recording compute PSO
/// keys that actually dispatched during gameplay.
const DISPATCHED_COMPUTE_FILE: &str = "dispatched-compute.txt";

#[derive(Default)]
struct DispatchedComputeNoted {
    seen: HashSet<String>,
    fresh: Vec<String>,
}

static DISPATCHED_COMPUTE_NOTED: Mutex<Option<DispatchedComputeNoted>> = Mutex::new(None);
static DISPATCHED_COMPUTE_DISK: Mutex<Option<(HashSet<String>, u64)>> = Mutex::new(None);

fn parse_dispatched_compute(bytes: &[u8]) -> (HashSet<String>, usize) {
    let start = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let tail = &bytes[start..];
    let partial = !tail.is_empty() && tail.len() < 32 && tail.iter().all(u8::is_ascii_hexdigit);
    let whole = if partial { start } else { bytes.len() };
    let mut keys = HashSet::new();
    for line in bytes[..whole].split(|&b| b == b'\n') {
        let Ok(s) = std::str::from_utf8(line) else { continue };
        let key = s.trim();
        if key.is_empty() || key.starts_with('#') {
            continue;
        }
        keys.insert(key.to_owned());
    }
    (keys, whole)
}

fn dispatched_compute_keys() -> &'static HashSet<String> {
    static DISPATCHED: OnceLock<HashSet<String>> = OnceLock::new();
    DISPATCHED.get_or_init(|| {
        let keys = super::blobs::dir()
            .and_then(|dir| std::fs::read(dir.join(DISPATCHED_COMPUTE_FILE)).ok())
            .map_or_else(HashSet::new, |bytes| parse_dispatched_compute(&bytes).0);
        if !keys.is_empty() {
            tracing::info!(
                count = keys.len(),
                "pipelines: loaded dispatched compute history (unvisited cached compute PSOs deferred)"
            );
        }
        keys
    })
}

fn has_dispatched_compute_history() -> bool {
    !dispatched_compute_keys().is_empty()
}

fn dispatched_compute_before(key: &str) -> bool {
    dispatched_compute_keys().contains(key)
}

fn note_dispatched_compute(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    note_dispatched_compute_in(&DISPATCHED_COMPUTE_NOTED, key);
}

fn note_dispatched_compute_in(noted: &Mutex<Option<DispatchedComputeNoted>>, key: &str) {
    let mut guard = noted.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(DispatchedComputeNoted::default);
    if state.seen.insert(key.to_owned()) {
        state.fresh.push(key.to_owned());
    }
}

/// Whether newly dispatched compute keys are waiting to be appended to
/// `dispatched-compute.txt` (checked by `super::blobs::save_soon`).
pub(super) fn waiting_dispatched_compute() -> bool {
    DISPATCHED_COMPUTE_NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|n| !n.fresh.is_empty())
}

/// Appends newly dispatched compute PSO keys to `dispatched-compute.txt`.
pub(super) fn save_dispatched_compute() -> Option<std::io::Result<usize>> {
    let dir = super::blobs::dir()?;
    let mut disk = DISPATCHED_COMPUTE_DISK.lock().unwrap_or_else(|e| e.into_inner());
    save_dispatched_compute_to(dir, &mut disk, &DISPATCHED_COMPUTE_NOTED)
}

fn save_dispatched_compute_to(
    dir: &std::path::Path,
    disk: &mut Option<(HashSet<String>, u64)>,
    noted: &Mutex<Option<DispatchedComputeNoted>>,
) -> Option<std::io::Result<usize>> {
    use std::fs::OpenOptions;
    use std::io::Write;

    let mut fresh = {
        let mut guard = noted.lock().unwrap_or_else(|e| e.into_inner());
        let state = guard.as_mut()?;
        std::mem::take(&mut state.fresh)
    };
    if fresh.is_empty() {
        return None;
    }
    let path = dir.join(DISPATCHED_COMPUTE_FILE);
    let result = (|| -> std::io::Result<usize> {
        let (known, whole) = disk.get_or_insert_with(|| (HashSet::new(), 0));
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        if file.metadata()?.len() != *whole {
            let bytes = std::fs::read(&path)?;
            let (parsed, parsed_whole) = parse_dispatched_compute(&bytes);
            let mut end = parsed_whole as u64;
            if parsed_whole != bytes.len() {
                let repair = OpenOptions::new().write(true).open(&path)?;
                if repair.metadata()?.len() != bytes.len() as u64 {
                    return Err(std::io::Error::other(
                        "dispatched compute history changed during recovery",
                    ));
                }
                repair.set_len(end)?;
            } else if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                file.write_all(b"\n")?;
                end += 1;
            }
            *known = parsed;
            *whole = end;
        }
        fresh.retain(|k| !known.contains(k));
        if fresh.is_empty() {
            return Ok(0);
        }
        let batch: String = fresh.iter().map(|k| format!("{k}\n")).collect();
        file.write_all(batch.as_bytes())?;
        *whole += batch.len() as u64;
        let written = fresh.len();
        known.extend(fresh.drain(..));
        Ok(written)
    })();
    if result.is_err()
        && !fresh.is_empty()
        && let Some(state) = noted.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        state.fresh.extend(fresh);
    }
    Some(result)
}

/// Legacy escape hatch (`LARP_SMART_TIER1_REPS=1`, default OFF): when enabled,
/// promotes one unvisited representative per unique graphics shader pair into
/// the blocking `Smart` hold. Disabled by default so unvisited shader-pair
/// permutations compile in idle `COLD_BG` and cold prewarm completes in <= 60s.
fn parse_smart_tier1_reps(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

fn smart_tier1_reps_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_smart_tier1_reps(std::env::var("LARP_SMART_TIER1_REPS").ok().as_deref());
        if on {
            tracing::info!(
                "pipelines (LARP_SMART_TIER1_REPS=1): promoting unvisited shader-pair representatives to blocking Tier-1 hold"
            );
        }
        on
    })
}

/// Pure essential-gate predicate for `PrewarmMode::Smart` (unit-tested directly).
/// Unvisited `NumRenderTargets == 0` depth-only permutations are intentionally
/// NOT essential: visited depth-only pipelines are covered by `early_pipeline`,
/// `drawn_ever`, and `quad_before`, while unvisited ones warm in `COLD_BG`.
#[allow(clippy::too_many_arguments)]
fn is_essential_for(
    computes: bool,
    compute_essential: bool,
    is_quad_variant: bool,
    asked: bool,
    world: bool,
    has_cull: bool,
    drawn: bool,
    early: bool,
    quad_hist: bool,
) -> bool {
    (computes && compute_essential)
        || is_quad_variant
        || asked
        || world
        || has_cull
        || drawn
        || early
        || quad_hist
}

/// Whether `p` belongs to the blocking essential prewarm set:
/// 1. Essential compute pipelines (all on cold start; dispatched-history compute on warm start),
/// 2. 100% of quad-mask variants,
/// 3. 100% of historically drawn (unbounded for disk prewarm), bundled early, and quad-base gameplay pipelines,
/// 4. Any pipeline already asked for, marked for world load, or containing a cull shader.
/// Unvisited `NumRenderTargets == 0` depth-only permutations are demoted to `COLD_BG`.
fn is_essential(p: &Pending) -> bool {
    let computes = p.computes();
    let compute_essential = if computes {
        is_compute_essential(
            defer_compute_policy(),
            has_dispatched_compute_history(),
            dispatched_compute_before(&p.key),
            HEARTBEAT.load(Ordering::Relaxed) != 0 && waits_for_all(),
            manifest_blob_on_disk(&p.key),
        )
    } else {
        false
    };
    is_essential_for(
        computes,
        compute_essential,
        p.base.is_some(),
        p.asked.load(Ordering::Relaxed) != u64::MAX,
        p.world.load(Ordering::Relaxed),
        p.shaders.iter().any(|s| s.cull),
        drawn_ever(&p.key),
        early_pipeline(&p.key),
        quad_before(&p.key),
    )
}

/// Deterministic 64-bit FNV-1a signature over a pipeline's ordered
/// `(stage, shader.hash)` sequence for Tier-1 shader-pair deduplication.
fn shader_pair_sig(shaders: &[Arc<Shader>]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for s in shaders {
        for &b in s.stage.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        for &b in s.hash.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xfe;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Graphics shader-pair signatures already covered by a Tier-1 pipeline or an
/// on-disk warm-manifest blob in `PrewarmMode::Smart`.
static PREWARMED_SHADER_PAIRS: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
/// Tier-1 shader-representative graphics pipelines promoted in `PrewarmMode::Smart`
/// strictly for disk/shader warming (`keep_resident = false`, 0 extra VRAM).
static SMART_TIER1_REPS: AtomicU64 = AtomicU64::new(0);

fn claim_shader_pair_in(set: &mut HashSet<u64>, sig: u64) -> bool {
    set.insert(sig)
}

fn note_shader_pair(sig: u64) {
    PREWARMED_SHADER_PAIRS.lock().unwrap_or_else(|e| e.into_inner()).insert(sig);
}

fn claim_shader_pair(sig: u64) -> bool {
    let mut pairs = PREWARMED_SHADER_PAIRS.lock().unwrap_or_else(|e| e.into_inner());
    claim_shader_pair_in(&mut pairs, sig)
}

/// True when the warm manifest is in `Mode::On` and already records a present
/// on-disk blob for `key` (so Launch #2+ never re-picks a different Tier-1
/// representative or re-queues an already-warmed `COLD_BG` permutation).
fn manifest_blob_on_disk(key: &str) -> bool {
    super::manifest::mode() == super::manifest::Mode::On
        && super::manifest::expected(key).is_some_and(|name| super::blobs::on_disk(&name))
}

/// Tier-2 `COLD_BG` background blob-warming policy (`LARP_BG_PREWARM`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BgPrewarmMode {
    /// Disabled (`LARP_BG_PREWARM=0`/`off`/`false`/`no`).
    Off,
    /// Warm deferred blobs only during menus, pause, or loading screens
    /// (`draws/frame < 250`), pausing automatically during active 3D gameplay
    /// (`draws/frame >= 400`) so background shader compilation never steals
    /// CPU/L3/PSO-lock time or causes 100 ms frame spikes (default).
    IdleOnly,
    /// Warm continuously even during active 3D gameplay (`LARP_BG_PREWARM=always`).
    Always,
}

fn parse_bg_prewarm_mode(value: Option<&str>) -> BgPrewarmMode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => BgPrewarmMode::Off,
        Some("always" | "gameplay") => BgPrewarmMode::Always,
        _ => BgPrewarmMode::IdleOnly,
    }
}

/// `LARP_BG_PREWARM`: enables Tier-2 idle background disk-blob warming for
/// non-Tier-1 graphics permutations in `PrewarmMode::Smart` (default `IdleOnly`;
/// `always` also warms during active 3D gameplay; `0`/`off` disables).
#[cfg(test)]
fn parse_bg_prewarm(value: Option<&str>) -> bool {
    parse_bg_prewarm_mode(value) != BgPrewarmMode::Off
}

fn bg_prewarm_mode() -> BgPrewarmMode {
    static MODE: OnceLock<BgPrewarmMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_bg_prewarm_mode(std::env::var("LARP_BG_PREWARM").ok().as_deref());
        match mode {
            BgPrewarmMode::Off => {
                tracing::info!("pipelines (LARP_BG_PREWARM=0): Tier-2 idle background blob warming disabled");
            }
            BgPrewarmMode::IdleOnly => {
                tracing::info!("pipelines (LARP_BG_PREWARM=idle): Tier-2 background blob warming active in menus/loading, paused during active 3D gameplay");
            }
            BgPrewarmMode::Always => {
                tracing::info!("pipelines (LARP_BG_PREWARM=always): Tier-2 background blob warming active continuously including 3D gameplay");
            }
        }
        mode
    })
}

fn bg_prewarm_enabled() -> bool {
    bg_prewarm_mode() != BgPrewarmMode::Off
}

/// Packed 3D-gameplay activity state for `BgPrewarmMode::IdleOnly`:
/// - `STATE_IDLE (0)`: menus/pause; `COLD_BG` may warm deferred blobs.
/// - `STATE_ACTIVE_3D (1)`: active 3D gameplay (or initial loading-to-world transition),
///   0 consecutive low-draw windows.
/// - `STATE_ACTIVE_3D_LOW1 (2)`: active 3D gameplay with 1 low-draw (`< 100` draws/frame)
///   meter window; requires a 2nd consecutive low-draw window before resuming `COLD_BG`.
///
/// Packing the active flag and low-draw streak into one atomic lets the `2 -> 0`
/// idle transition use a single CAS so a concurrent [`note_3d_activity`] store of `1`
/// can never be overwritten back to `STATE_IDLE`.
static ACTIVE_3D_STATE: AtomicU8 = AtomicU8::new(STATE_IDLE);
/// First frame observed in `STATE_ACTIVE_3D` for the current gameplay stretch
/// (`u64::MAX` while in menus/loading), used to keep world-entry initial setup
/// draws synchronous before enabling hitch-free async graphics PSO compiles.
static STEADY_3D_START_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
/// Frames of continuous 3D rendering after world entry before uncached
/// non-lasting graphics PSOs offload to background workers (~3–4 s).
const ASYNC_COMPILE_SETTLE_FRAMES: u64 = 180;
/// Maximum frames an offloaded uncached non-lasting graphics PSO may wait
/// asynchronously before falling back to a synchronous wait (~1.5–2 s).
const ASYNC_COMPILE_MAX_SKIP_FRAMES: u64 = 90;
const STATE_IDLE: u8 = 0;
const STATE_ACTIVE_3D: u8 = 1;
const STATE_ACTIVE_3D_LOW1: u8 = 2;
const COLD_BG_PAUSE_DRAWS: f64 = 400.0;
const COLD_BG_IDLE_DRAWS: f64 = 100.0;

#[inline]
fn active_3d_gameplay() -> bool {
    ACTIVE_3D_STATE.load(Ordering::Acquire) != STATE_IDLE
}

/// Lock-free check whether 3D gameplay is already active (`STATE_ACTIVE_3D`).
/// Allows hot per-list draw counters to bypass cross-core `FRAME_DRAWS_COUNT`
/// atomics during steady-state 3D rendering.
#[inline]
pub(crate) fn is_active_3d() -> bool {
    ACTIVE_3D_STATE.load(Ordering::Relaxed) == STATE_ACTIVE_3D
}

/// Fast lock-free signal that 3D world rendering (an RT build, high-draw 3D frame,
/// or render-phase completion entering the 3D world) is active. Immediately pauses
/// `BgPrewarmMode::IdleOnly` `COLD_BG` with zero 5-second `Meter::second` blind window.
/// Resets the steady-3D settle window on frame resets / zone reloads so
/// post-reload setup draws wait synchronously for [`ASYNC_COMPILE_SETTLE_FRAMES`].
pub(crate) fn reset_steady_3d_settle() {
    STEADY_3D_START_FRAME.store(u64::MAX, Ordering::Release);
}

pub(crate) fn note_3d_activity() {
    if ACTIVE_3D_STATE.load(Ordering::Relaxed) != STATE_ACTIVE_3D {
        ACTIVE_3D_STATE.store(STATE_ACTIVE_3D, Ordering::Release);
    }
    if STEADY_3D_START_FRAME.load(Ordering::Relaxed) == u64::MAX {
        let now = crate::frame::current();
        let _ = STEADY_3D_START_FRAME.compare_exchange(u64::MAX, now, Ordering::AcqRel, Ordering::Relaxed);
    }
}

/// Updates active-3D-gameplay detection from the host's draw-rate meter (or an
/// immediate `note_3d_activity` trigger with `draws_per_frame >= 400.0`) so
/// `BgPrewarmMode::IdleOnly` pauses `COLD_BG` immediately on 3D activity and
/// only resumes after 2 consecutive low-draw (`< 100` draws/frame) windows.
pub(crate) fn note_frame_draws(draws_per_frame: f64) {
    if draws_per_frame >= COLD_BG_PAUSE_DRAWS {
        note_3d_activity();
    } else if draws_per_frame < COLD_BG_IDLE_DRAWS {
        let cur = ACTIVE_3D_STATE.load(Ordering::Acquire);
        if cur == STATE_ACTIVE_3D {
            // Reset settle window immediately on the first low-draw window so
            // 5–9s fast-travel / loading transitions never bypass the settle guard.
            STEADY_3D_START_FRAME.store(u64::MAX, Ordering::Release);
            let _ = ACTIVE_3D_STATE.compare_exchange(
                STATE_ACTIVE_3D,
                STATE_ACTIVE_3D_LOW1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        } else if cur >= STATE_ACTIVE_3D_LOW1 {
            // Clear settle frame strictly BEFORE transitioning to STATE_IDLE so
            // a concurrent `note_3d_activity()` stamp can never be clobbered.
            STEADY_3D_START_FRAME.store(u64::MAX, Ordering::Release);
            if ACTIVE_3D_STATE
                .compare_exchange(cur, STATE_IDLE, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                InWorldWork::Any.signal().notify_all();
            }
        }
    } else if ACTIVE_3D_STATE.load(Ordering::Acquire) == STATE_ACTIVE_3D_LOW1 {
        // Mid-range draw rate [100, 400): stay paused and reset any partial idle streak.
        let _ = ACTIVE_3D_STATE.compare_exchange(
            STATE_ACTIVE_3D_LOW1,
            STATE_ACTIVE_3D,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
    }
}

/// Maximum workers allowed to run Tier-2 `COLD_BG` disk warming simultaneously:
/// 0 when disabled, 1 on AMD or `<= 12` logical CPUs, at most 2 on non-AMD `>= 16` CPUs.
fn bg_cold_worker_limit_for(enabled: bool, is_amd: bool, logical_cpus: usize) -> usize {
    if !enabled {
        return 0;
    }
    if is_amd || logical_cpus <= 12 {
        1
    } else if logical_cpus >= 16 {
        2
    } else {
        1
    }
}

fn bg_cold_worker_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let enabled = bg_prewarm_enabled();
        let is_amd = amd_host();
        let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
        bg_cold_worker_limit_for(enabled, is_amd, cpus)
    })
}

/// Memory and writer-backlog floors below which Tier-2 `COLD_BG` workers pause.
const BG_COLD_MIN_COMMIT_BYTES: u64 = 6 << 30;
const BG_COLD_MIN_PHYS_BYTES: u64 = 4 << 30;
const BG_COLD_MAX_QUEUED_BLOBS: u64 = 128;

fn bg_cold_live_gameplay_ready(bulk: bool, phases_hooked: bool, phases_done: bool) -> bool {
    !bulk && (!phases_hooked || phases_done)
}

/// Sets the startup policy before any host pipelines are created.
pub fn configure_graphics_pipeline_residency(keep: bool) {
    if KEEP_GRAPHICS_PIPELINES.set(keep).is_ok() {
        tracing::info!(keep_graphics_pipelines = keep, "pipelines: graphics pipeline residency");
        if keep {
            if let Some(commit) = SystemCommit::sample() {
                commit.report(STARTUP_COMMIT_HEADROOM_BYTES, "startup");
            } else {
                tracing::warn!("resident graphics pipelines: could not read Windows system commit");
            }
        }
    }
}

fn keep_graphics_pipelines() -> bool {
    KEEP_GRAPHICS_PIPELINES.get().copied().unwrap_or(false)
}

struct SystemCommit {
    used: u64,
    limit: u64,
    /// The commit limit the page files can grow to: the limit and what
    /// they can still grow ([`page_file_growth`]), read at one moment.
    /// Windows extends a page file below its maximum on demand, so part of
    /// it is commit the limit does not show yet (#2446); and as a file
    /// grows, the limit takes what the growth gives up, so the sum stays
    /// what it was and an older reading of it holds against a fresh limit.
    ceiling: u64,
}

/// One page file: its size now, the most Windows may grow it to, and the
/// free space on its volume (all bytes).
#[derive(Clone, Copy, Debug)]
struct PageFile {
    size: u64,
    most: u64,
    volume_free: u64,
}

/// How much `files` can still grow: per file, its maximum less its size
/// now, never more than its volume's free space (a volume shared by two
/// files is counted once).
fn growth_of(files: &[(PageFile, char)]) -> u64 {
    let mut per_volume: Vec<(char, u64, u64)> = Vec::new();
    for &(f, volume) in files {
        let grows = f.most.saturating_sub(f.size);
        match per_volume.iter_mut().find(|v| v.0 == volume) {
            Some(v) => v.1 = v.1.saturating_add(grows),
            None => per_volume.push((volume, grows, f.volume_free)),
        }
    }
    per_volume.iter().fold(0u64, |sum, &(_, grows, free)| {
        sum.saturating_add(grows.min(free))
    })
}

/// The drive letter of a page file named as the system names it
/// (`\??\C:\pagefile.sys`).
fn page_file_volume(name: &str) -> Option<char> {
    let path = name.strip_prefix("\\??\\").unwrap_or(name);
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => {
            Some(letter.to_ascii_uppercase())
        }
        _ => None,
    }
}

/// [`SystemCommit::ceiling`], `limit` (read now) and [`page_file_growth`]
/// added, read at most once every [`COMMIT_SAMPLE_INTERVAL`]: the guard is
/// refreshed from pipeline workers every [`DRAWN_COMMIT_CHECK_STRIDE`]
/// pipelines kept, and the page files' query with a free-space query per
/// volume is not for every one of those. The sum, not the growth, is kept:
/// a page file that grows after the reading moves commit from the growth
/// to the limit, and a kept growth added to the fresh limit would count it
/// twice.
fn commit_ceiling_cached(limit: u64) -> u64 {
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    cached(&LAST, Instant::now(), COMMIT_SAMPLE_INTERVAL, || {
        limit.saturating_add(page_file_growth())
    })
}

/// The value in `cell` if it was read less than `every` before `now`, else
/// `read()`, kept with `now`. Readers that find it due at once wait on the
/// lock and take the one fresh reading.
fn cached<T: Copy>(
    cell: &Mutex<Option<(Instant, T)>>,
    now: Instant,
    every: Duration,
    read: impl FnOnce() -> T,
) -> T {
    let mut last = cell.lock().unwrap_or_else(|e| e.into_inner());
    match *last {
        Some((at, value)) if now.saturating_duration_since(at) < every => value,
        _ => {
            let value = read();
            *last = Some((now, value));
            value
        }
    }
}

/// How much the system's page files can still grow (`SystemPageFileInformationEx`:
/// each file's size now and maximum, a system-managed one's included),
/// capped by its volume's free space. 0 if it cannot be read: the reading
/// without it, the safe side.
fn page_file_growth() -> u64 {
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }
    #[repr(C)]
    struct PageFileInformationEx {
        next_entry_offset: u32,
        total_size: u32,
        total_in_use: u32,
        peak_usage: u32,
        page_file_name: UnicodeString,
        minimum_size: u32,
        maximum_size: u32,
    }
    const SYSTEM_PAGE_FILE_INFORMATION_EX: u32 = 144;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            class: u32,
            info: *mut std::ffi::c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            root: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    // SAFETY: a plain query into a local.
    let page = unsafe {
        let mut info: SYSTEM_INFO = std::mem::zeroed();
        GetSystemInfo(&mut info);
        u64::from(info.dwPageSize)
    };
    /// `STATUS_INFO_LENGTH_MISMATCH`: the buffer is too small for the list.
    const LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    // u64s keep the entries (pointers inside) aligned. 4 KiB holds about a
    // hundred files; a longer list is asked for again in a buffer its size.
    let mut buffer = vec![0u64; 512];
    let mut returned = 0u32;
    let mut status = 0;
    for _ in 0..3 {
        // SAFETY: the buffer and its byte length describe writable memory.
        status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PAGE_FILE_INFORMATION_EX,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
                &mut returned,
            )
        };
        if status != LENGTH_MISMATCH {
            break;
        }
        let wanted = (returned as usize).div_ceil(8).max(buffer.len() * 2);
        buffer = vec![0u64; wanted];
    }
    if status < 0 || returned == 0 || page == 0 {
        tracing::debug!(
            status = format_args!("{status:#x}"),
            returned,
            "pipelines: the page files' sizes are not read; the commit guard counts no growth"
        );
        return 0;
    }
    let bytes = (returned as usize).min(buffer.len() * 8);
    let base = buffer.as_ptr().cast::<u8>();
    let mut files = Vec::new();
    let entries = entry_offsets(bytes, size_of::<PageFileInformationEx>(), |at| {
        // SAFETY: inside the buffer: `entry_offsets` asks only where a whole
        // entry fits; its first field, 8-aligned.
        unsafe { base.add(at).cast::<u32>().read() }
    });
    for at in entries {
        // SAFETY: an entry the system wrote inside the buffer, 8-aligned.
        let entry = unsafe { &*base.add(at).cast::<PageFileInformationEx>() };
        // SAFETY: the name the system points the entry at, `length` bytes.
        let name = unsafe {
            String::from_utf16_lossy(std::slice::from_raw_parts(
                entry.page_file_name.buffer,
                usize::from(entry.page_file_name.length) / 2,
            ))
        };
        if let Some(volume) = page_file_volume(&name) {
            let root: Vec<u16> = format!("{volume}:\\").encode_utf16().chain([0]).collect();
            let mut free = 0u64;
            // SAFETY: a NUL-terminated root and a local to write.
            let known = unsafe {
                GetDiskFreeSpaceExW(
                    root.as_ptr(),
                    &mut free,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            } != 0;
            let file = PageFile {
                size: u64::from(entry.total_size) * page,
                most: u64::from(entry.maximum_size) * page,
                volume_free: if known { free } else { 0 },
            };
            files.push((file, volume));
        } else if !UNNAMED_SAID.swap(true, Ordering::Relaxed) {
            // The system names page files `\??\X:\...`; one named another
            // way (a volume device path) has its growth not counted.
            tracing::debug!(name = %name, "pipelines: a page file named without a drive letter; its growth is not counted");
        }
    }
    growth_of(&files)
}

static UNNAMED_SAID: AtomicBool = AtomicBool::new(false);

/// Where the entries of a list the system wrote lie: `bytes` long, entries
/// of `entry` bytes, each giving (`next`, from its place) how far on the
/// next one begins (0: the last). Only entries that fit whole are given;
/// an offset that would not move past the entry (a loop or an overlap)
/// ends the walk.
fn entry_offsets(bytes: usize, entry: usize, next: impl Fn(usize) -> u32) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at.checked_add(entry).is_some_and(|end| end <= bytes) {
        out.push(at);
        let step = next(at) as usize;
        if step < entry {
            break;
        }
        at += step;
    }
    out
}

impl SystemCommit {
    fn sample() -> Option<Self> {
        let (used, limit) = crate::host::system_commit()?;
        Some(Self {
            used,
            limit,
            ceiling: commit_ceiling_cached(limit),
        })
    }

    /// What the page files can still grow by, as of [`Self::ceiling`].
    fn growable(&self) -> u64 {
        self.ceiling.saturating_sub(self.limit)
    }

    /// The commit still to be had: up to the limit the page files can grow
    /// to (Windows grows them as commit nears the limit); never less than
    /// up to the limit now.
    fn headroom(&self) -> u64 {
        self.ceiling.max(self.limit).saturating_sub(self.used)
    }

    fn report(&self, threshold: u64, phase: &str) {
        let used_mib = self.used >> 20;
        let limit_mib = self.limit >> 20;
        let page_file_can_grow_mib = self.growable() >> 20;
        let headroom_mib = self.headroom() >> 20;
        if self.headroom() < threshold {
            tracing::warn!(
                phase,
                used_mib,
                limit_mib,
                page_file_can_grow_mib,
                headroom_mib,
                warning_below_mib = threshold >> 20,
                "resident graphics pipelines: Windows commit headroom is low. Close other apps, check the Windows page file, or disable pipeline retention and restart."
            );
        } else {
            tracing::info!(
                phase,
                used_mib,
                limit_mib,
                page_file_can_grow_mib,
                headroom_mib,
                "resident graphics pipelines: Windows system commit"
            );
        }
    }
}

/// Graphics pipelines kept for draws, including those retained at warmup, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
/// Active waiters sleeping on [`DONE`], updated with `SeqCst` so
/// [`notify_done`] skips locking [`DONE`] when 0 without losing a wakeup (`#4037`).
static DONE_WAITERS: AtomicUsize = AtomicUsize::new(0);

struct DoneWaiter;
impl DoneWaiter {
    fn enter() -> Self {
        DONE_WAITERS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}
impl Drop for DoneWaiter {
    fn drop(&mut self) {
        DONE_WAITERS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn notify_done() {
    if DONE_WAITERS.load(Ordering::SeqCst) != 0 {
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);
/// Essential pipelines queued and not made yet (`PrewarmMode::Smart` gate).
static ESSENTIAL_WAITING: AtomicU64 = AtomicU64::new(0);
/// Essential pipelines finished (for `Smart` progress banner).
static ESSENTIAL_FINISHED: AtomicU64 = AtomicU64::new(0);
/// Cold graphics permutations deferred to Tier-2 idle background warming in `Smart` mode.
static SMART_DEFERRED: AtomicU64 = AtomicU64::new(0);
/// Tier-2 `COLD_BG` pipelines currently queued or being warmed (isolated from `WAITING`/`HOLD`).
static COLD_BG_WAITING: AtomicU64 = AtomicU64::new(0);
/// Tier-2 `COLD_BG` pipelines finished warming.
static COLD_BG_FINISHED: AtomicU64 = AtomicU64::new(0);

fn pending_for_gate() -> u64 {
    match prewarm_mode() {
        PrewarmMode::Smart => ESSENTIAL_WAITING.load(Ordering::Relaxed),
        PrewarmMode::Full => WAITING.load(Ordering::Relaxed),
    }
}

fn finished_for_banner() -> u64 {
    match prewarm_mode() {
        PrewarmMode::Smart => ESSENTIAL_FINISHED.load(Ordering::Relaxed),
        PrewarmMode::Full => FINISHED.load(Ordering::Relaxed),
    }
}

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let capped = max_resident_bytes() != 0;
    if !capped
        && let Some(existing) = p.made.get()
        && p.asked.load(Ordering::Relaxed) != u64::MAX
    {
        return existing;
    }
    let frame = crate::frame::current();
    if capped {
        p.last_used_frame.fetch_max(frame, Ordering::SeqCst);
        if frame >= QUARANTINE_NEXT_FRAME.load(Ordering::Relaxed) {
            drain_evicted_quarantine(frame);
        }
    }
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        if let Some(base) = &p.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
        }
        if p.computes() {
            // The next start keeps dispatched compute pipelines resident ([`dispatched_compute_before`]).
            note_dispatched_compute(&p.key);
        } else {
            // The next start keeps it resident once made ([`drawn_before`]).
            super::created::note_drawn(&p.key);
        }
    }
    let current = if capped { p.made.get_seq_cst() } else { p.made.get() };
    if let Some(existing) = current {
        return existing;
    }
    if p.made.get().is_none() {
        start(p, REQUESTED, true);
        // When `!workers()` (synchronous inline build inside `start`) or a worker
        // finished concurrently, return the already-compiled PSO immediately!
        let current = if capped { p.made.get_seq_cst() } else { p.made.get() };
        if let Some(existing) = current {
            return existing;
        }
        let is_cull = p.shaders.iter().any(|shader| shader.cull);
        if is_cull {
            wait_for(p, frame);
        } else {
            let explicit_budget = pipeline_wait_budget();
            let blob_on_disk = p.warmed.load(Ordering::Relaxed) || manifest_blob_on_disk(&p.key);
            let steady_3d = in_steady_3d_play(frame);
            let first_skip = p.first_async_skip_frame.load(Ordering::Relaxed);
            if should_async_compile_graphics(
                async_graphics_compile_enabled(),
                workers(),
                p.lasting(),
                is_cull,
                p.base.is_some(),
                explicit_budget.is_some(),
                steady_3d,
                blob_on_disk,
                first_skip,
                frame,
            ) {
                if first_skip == u64::MAX
                    && p.first_async_skip_frame
                        .compare_exchange(u64::MAX, frame, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                {
                    static OFFLOADED: AtomicU64 = AtomicU64::new(0);
                    let nth = OFFLOADED.fetch_add(1, Ordering::Relaxed) + 1;
                    if nth <= 8 || nth.is_power_of_two() {
                        tracing::info!(
                            nth,
                            frame,
                            pso = %p.key(),
                            shaders = ?p.shaders,
                            "pipeline: compiling uncached graphics pipeline asynchronously in background (LARP_ASYNC_GRAPHICS_COMPILE=1)"
                        );
                    }
                }
                boost_maker(p);
                return None;
            }
            match budgeted_wait(
                p.lasting(),
                p.base.is_some(),
                p.dropped_once.load(Ordering::Relaxed),
                explicit_budget,
                quad_variant_waits(),
            ) {
                BudgetedWait::SkipQuadVariant => {
                    // `quad_mask` variant: `draw::State::quad_pipeline` seamlessly falls
                    // back to the already-compiled `base` pipeline while workers compile
                    // this variant in the background. Spend 0 ms of the frame's wait
                    // budget so normal pipelines keep the full budget.
                }
                BudgetedWait::Wait(budget) => {
                    wait_budgeted(p, frame, budget);
                    if p.made.get().is_none() {
                        // This pipeline has now lost a draw to the budget once;
                        // the next ask waits in full (below), so an unknown
                        // one-time draw can only be lost once, never forever.
                        p.dropped_once.store(true, Ordering::Relaxed);
                    }
                }
                BudgetedWait::DefaultPath => {
                    if waits_for_all() {
                        wait_for(p, frame);
                    } else {
                        wait(p, frame);
                        if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                            wait_lasting(p, frame);
                        }
                    }
                }
            }
        }
    }
    if capped {
        p.made.get_seq_cst()?
    } else {
        p.made.get()?
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetedWait {
    SkipQuadVariant,
    Wait(Duration),
    DefaultPath,
}

/// A quad mask variant that is not lasting is never waited for unless
/// `LARP_QUAD_VARIANT_WAIT=1` ([`quad_variant_waits`]), with or without a
/// wait budget: its draw has the base pipeline meanwhile
/// (`draw::State::quad_pipeline`). A lasting one (its pixel program bakes
/// into a target kept across frames) keeps the default wait: drawn whole
/// there, the pixels the mask leaves out would stay.
fn budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_once: bool,
    budget: Option<Duration>,
    quad_variant_waits: bool,
) -> BudgetedWait {
    if lasting {
        return BudgetedWait::DefaultPath;
    }
    if is_quad_variant && !quad_variant_waits {
        return BudgetedWait::SkipQuadVariant;
    }
    match budget {
        Some(_) if !lasting && is_quad_variant => BudgetedWait::SkipQuadVariant,
        Some(d) if !lasting && !dropped_once => BudgetedWait::Wait(d),
        _ => BudgetedWait::DefaultPath,
    }
}

/// Whether a draw waits for its quad mask variant (`Pending::quad_of`)
/// being made, `LARP_QUAD_VARIANT_WAIT=1` (the earlier behaviour). By
/// default it does not: a variant not made yet is made on the thread that
/// waits for it, the title's, a graphics compile of up to 2.7 s in one run
/// at sea with the whole frame held. Drawn with its base pipeline meanwhile,
/// the draw covers the pixels the mask would leave out, for the frames until
/// the workers have made the variant.
fn quad_variant_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_QUAD_VARIANT_WAIT").as_deref() == Ok("1");
        if on {
            tracing::info!("pipelines: draws wait for their quad mask variant being made (LARP_QUAD_VARIANT_WAIT)");
        }
        on
    })
}

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

fn parse_async_graphics_compile(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether uncached non-lasting graphics pipelines discovered during steady 3D
/// gameplay compile asynchronously on background workers (`LARP_ASYNC_GRAPHICS_COMPILE`,
/// default ON; `0`/`off`/`false`/`no` restores blocking synchronous compiles).
/// Eliminates 250–550 ms shader-compile frame hitches while keeping 100% of compute,
/// bake (`BAKE_PIXEL_SHADERS`), cull, world-entry, and fast cached-blob loads synchronous.
fn async_graphics_compile_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_async_graphics_compile(std::env::var("LARP_ASYNC_GRAPHICS_COMPILE").ok().as_deref());
        tracing::info!(
            on,
            "pipelines: hitch-free async compilation for uncached steady-3D graphics PSOs (LARP_ASYNC_GRAPHICS_COMPILE)"
        );
        on
    })
}

fn in_steady_3d_play(frame: u64) -> bool {
    if holding_input() || !is_active_3d() {
        return false;
    }
    let start = STEADY_3D_START_FRAME.load(Ordering::Acquire);
    start != u64::MAX && frame.saturating_sub(start) >= ASYNC_COMPILE_SETTLE_FRAMES
}

#[allow(clippy::too_many_arguments)]
fn should_async_compile_graphics(
    enabled: bool,
    has_workers: bool,
    lasting: bool,
    is_cull: bool,
    is_quad_variant: bool,
    has_explicit_wait_budget: bool,
    in_steady_3d: bool,
    blob_on_disk: bool,
    first_skip_frame: u64,
    current_frame: u64,
) -> bool {
    if !enabled
        || !has_workers
        || lasting
        || is_cull
        || is_quad_variant
        || has_explicit_wait_budget
        || !in_steady_3d
        || blob_on_disk
    {
        return false;
    }
    first_skip_frame == u64::MAX
        || current_frame.saturating_sub(first_skip_frame) < ASYNC_COMPILE_MAX_SKIP_FRAMES
}

/// Opt-in per-frame wait budget (`LARP_PIPELINE_WAIT_MS=<ms>`) for
/// non-lasting graphics pipelines. Unset or 0 keeps the default wait path.
fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let budget = parse_wait_budget(std::env::var("LARP_PIPELINE_WAIT_MS").ok().as_deref());
        if let Some(d) = budget {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use opt-in per-frame wait budget (LARP_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`larp_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`LARP_D3D12_GBV` with the debug layer; [`crate::host::d3d12_gbv_on`]). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    crate::host::d3d12_gbv_on()
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Every microsecond a title thread spent in a pipeline wait scope, sampled
/// or not, including time in a compile past the frame's budget. Sequential
/// waits for one draw add up; the scopes do not nest.
static BLOCKED_US: AtomicU64 = AtomicU64::new(0);

/// [`BLOCKED_US`] in ms, for the log.
fn blocked_ms() -> f64 {
    BLOCKED_US.load(Ordering::Relaxed) as f64 / 1e3
}

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let claimed = claim(p);
    let here = claimed.is_some();
    if let Some(essential) = claimed {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p, essential);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        // A worker took it ([`claim`] saw it taken, and [`Queue::pop`] set
        // its maker under the same lock): it runs below normal, this thread
        // does not, so it is raised for as long as it makes it.
        boost_maker(p);
        let _waiter = DoneWaiter::enter();
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    BLOCKED_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    if long_in_play(waited, holding_input()) {
        // Said for the first 16 and then at each power of two: which pipeline
        // a frame of the world stood for, and whether this thread made it.
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            let (from_blob, compiled) = super::blobs::in_play_counts();
            tracing::info!(
                ms = waited.as_millis() as u64,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                frame,
                pso = %p.key(),
                quad = p.base.is_some(),
                base_pso = p.base.as_ref().map(|base| base.key()),
                created_in_play = from_blob.n + compiled.n,
                created_in_play_from_blob = from_blob.n,
                from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
                from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
                created_in_play_compiled = compiled.n,
                compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
                compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
                blocked_ms_total = format_args!("{:.3}", blocked_ms()),
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait for a pipeline long enough to be seen as a hitch.
const LONG_WAIT: Duration = Duration::from_millis(250);

/// Whether a wait of `waited` is said in the log ([`wait_for`]): a long one
/// once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("larp-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (WAITING.load(Ordering::Relaxed) != 0
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || AT_PHASES.load(Ordering::Relaxed)
                        || feeds_always())
                {
                    // SAFETY: the heartbeat of this build of the title
                    // (`larp_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); returns
/// `Some(essential)` with the pipeline's [`ESSENTIAL_WAITING`] ownership token.
fn claim(p: &Pending) -> Option<bool> {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return None;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    Some(p.essential_queued.swap(false, Ordering::Relaxed))
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
///
/// Its creation is counted towards the in-play split
/// ([`super::blobs::in_play`]).
fn make_here(p: &Arc<Pending>, essential: bool) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    super::blobs::in_play(|| p.make());
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished(essential);
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `larp-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes()
        && let Some(essential) = claim(p)
    {
        make_here(p, essential);
    } else {
        bump(p);
        until_made(p, left);
    }
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed. At each wake the worker
/// making it, once one has taken it, is raised to normal priority
/// ([`boost_maker`]), outside `DONE`'s lock; `made` is looked at under the
/// lock before each wait, and set before the lock is taken to notify, so no
/// notification is missed. A pipeline still queued when the wait begins has
/// no maker to raise, and the next wake may be its own completion: the
/// worker that takes it raises itself then, the ask being made before
/// ([`boost_on_pop`]).
fn until_made(p: &Pending, left: Duration) {
    if p.made.get().is_some() {
        return;
    }
    let started = Instant::now();
    let _waiter = DoneWaiter::enter();
    let (lock, done) = &DONE;
    loop {
        boost_maker(p);
        let held = lock.lock().unwrap_or_else(|e| e.into_inner());
        if p.made.get().is_some() {
            break;
        }
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        let _ = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner());
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`LARP_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it,
    // unless the title created it during its world's load: a blob on disk
    // is not a live pipeline, so that one is made and kept now.
    if queue_skips_warmed(p.warmed.load(Ordering::Relaxed), p.world.load(Ordering::Relaxed)) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        let base_essential = is_essential(p);
        if prewarm_mode() == PrewarmMode::Smart {
            let tier1_reps = smart_tier1_reps_enabled();
            if base_essential {
                if tier1_reps && !p.computes() && p.base.is_none() {
                    note_shader_pair(shader_pair_sig(&p.shaders));
                }
                start(p, QUEUED, true);
                return;
            }
            if manifest_blob_on_disk(&p.key) {
                if tier1_reps && !p.computes() {
                    note_shader_pair(shader_pair_sig(&p.shaders));
                }
                return;
            }
            if tier1_reps && !p.computes() && claim_shader_pair(shader_pair_sig(&p.shaders)) {
                SMART_TIER1_REPS.fetch_add(1, Ordering::Relaxed);
                start(p, QUEUED, true);
            } else {
                start_cold_bg(p);
            }
            return;
        }
        start(p, QUEUED, base_essential);
    }
}

/// Whether [`queue`] leaves a pipeline to its first draw: one warmed from
/// its blob and released, unless it is kept for the world's load.
fn queue_skips_warmed(warmed: bool, world: bool) -> bool {
    warmed && !world
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    // The world's load (after the menu's hold, before the render phases):
    // kept once made (`LARP_KEEP_WORLD_LOAD=1`, opt-in). Otherwise these
    // are made and let go with nothing asking, and the world's first frames
    // make them again at their draws (139 in the first second of one run, a
    // 1.6 s frame).
    if keep_world_load()
        && !p.computes()
        && in_world_load(
            PHASES_HOOKED.load(Ordering::Relaxed),
            HOLD.load(Ordering::Relaxed),
            PHASES_DONE.load(Ordering::Relaxed),
            HOLD_ENDED_MS.load(Ordering::Relaxed),
            crate::host::now_ms(),
        )
        && world_load_admits(&p)
    {
        p.world.store(true, Ordering::Relaxed);
    }
    queue(&p);
    // `LARP_QUAD_PREWARM`: a creation before the render phases (the menu's
    // set, the world's load) has its quad mask variant queued with it, so
    // that the hold and the load make both, and keep it (`keeps_quad_variant`,
    // under the commit guard). Without it, on a start with no list of
    // variants (a new install) each variant's first draw finds none: drawn
    // whole with its base pipeline until the workers have made it
    // (`BudgetedWait::SkipQuadVariant`, the dithered fade-in flickering), or
    // made on the draw thread with `LARP_QUAD_VARIANT_WAIT=1`. `shared` and
    // the queue hand back the one already queued or made, so a variant is
    // never queued twice.
    if quad_prewarm()
        && !PHASES_DONE.load(Ordering::Relaxed)
        && let Some(g) = p.graphics.as_deref()
        && g.takes_quad_mask()
    {
        let q = shared(Pending::quad_of(&p));
        if q.made.get().is_none() {
            queue(&q);
            QUAD_AT_CREATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    p
}

/// Pipelines made and kept because the title created them during its
/// world's load ([`Pending::world`]).
static WORLD_LOAD_KEPT: AtomicU64 = AtomicU64::new(0);

/// The most creations the world's load marks to keep: the world's first
/// second made 139 at their draws in one run, so this covers the entry burst
/// while bounding what an 8-12 GB card or a 16-32 GB PC holds extra.
const WORLD_LOAD_MAX: u64 = 256;

/// Creations the world's load has marked ([`world_load_admits`]).
static WORLD_LOAD_MARKED: AtomicU64 = AtomicU64::new(0);

/// Whether one more creation in the world's load may be marked to keep: not
/// past [`WORLD_LOAD_MAX`], and not once Windows commit headroom is low (the
/// same 4 GiB floor that pauses drawn-pipeline retention).
fn world_load_admits(p: &Pending) -> bool {
    if p.world.load(Ordering::Relaxed) {
        return true;
    }
    let marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed);
    if world_load_reads_commit(marked, WORLD_LOAD_MAX) {
        refresh_drawn_commit_guard();
    }
    if !world_load_may_mark(marked, DRAWN_COMMIT_LOW.load(Ordering::Relaxed)) {
        return false;
    }
    WORLD_LOAD_MARKED.fetch_add(1, Ordering::Relaxed) < WORLD_LOAD_MAX
}

/// Whether [`world_load_admits`] should refresh the commit guard at `marked`
/// creations (`larpcity/larp` #6845): only below `cap` and on each
/// [`DRAWN_COMMIT_CHECK_STRIDE`] boundary, so once the world load reaches
/// `cap` subsequent pipeline creations never poll `system_commit()`.
fn world_load_reads_commit(marked: u64, cap: u64) -> bool {
    marked < cap && marked.is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE)
}

/// [`world_load_admits`] for `marked` creations so far and the commit guard.
fn world_load_may_mark(marked: u64, commit_low: bool) -> bool {
    kept_under_commit_guard(marked < WORLD_LOAD_MAX, commit_low)
}

/// Whether `LARP_KEEP_WORLD_LOAD` keeps the pipelines made for the world's
/// load: opt-in, only when it is `1`.
fn parse_keep_world_load(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

fn keep_world_load() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_keep_world_load(std::env::var("LARP_KEEP_WORLD_LOAD").ok().as_deref()))
}

/// The detour of the title's render-phase build is placed
/// ([`render_phases_hooked`]): only then does [`wait_until_all_made`] run,
/// so only then can [`PHASES_DONE`] close the world-load window.
static PHASES_HOOKED: AtomicBool = AtomicBool::new(false);

/// When (host ms) the menu's hold ended; 0 while it has not.
static HOLD_ENDED_MS: AtomicU64 = AtomicU64::new(0);

/// The longest the world-load window stays open after the hold, in case the
/// render phases are never built (a title left at its menu).
const WORLD_LOAD_WINDOW_MS: u64 = 600_000;

/// The menu's hold ended: opens the world-load window ([`in_world_load`]).
/// The clock is read only with `LARP_KEEP_WORLD_LOAD=1`.
fn note_hold_ended() {
    if keep_world_load() {
        HOLD_ENDED_MS.store(crate::host::now_ms().max(1), Ordering::Relaxed);
    }
}

/// The title's render phases are built ([`wait_until_all_made`] returned),
/// or their build is not hooked in this run and cannot be told: true from
/// then on.
pub(crate) fn render_phases_built() -> bool {
    !PHASES_HOOKED.load(Ordering::Acquire) || PHASES_DONE.load(Ordering::Acquire)
}

/// Called when the detour of the title's render-phase build is placed.
pub(crate) fn render_phases_hooked() {
    PHASES_HOOKED.store(true, Ordering::Release);
}

/// Whether a creation now falls in the world's load: the render-phase
/// detour is placed, the hold is over, the phases are not built yet, and
/// the hold ended less than [`WORLD_LOAD_WINDOW_MS`] ago. Without the
/// detour nothing would close the window, so it never opens.
fn in_world_load(hooked: bool, hold: bool, phases_done: bool, hold_ended_ms: u64, now_ms: u64) -> bool {
    hooked && !hold && !phases_done && hold_ended_ms != 0 && now_ms.saturating_sub(hold_ended_ms) < WORLD_LOAD_WINDOW_MS
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// Prewarm quad mask variants ([`Pending::quad_of`]) only for pipeline
/// keys a previous draw requested. Many pipelines share render targets
/// with fading draws but never use the mask. A first request for a new
/// variant is handled by [`ready`], including its usual cache lookup.
/// `LARP_QUAD_PREWARM=1` ([`quad_prewarm`]) adds the variant of every
/// pipeline that can take the mask.
fn listed() {
    set_worker_phase(&HOLD, true);
    let spawned = std::thread::Builder::new().name("larp-pipelines-listed".into()).spawn(|| {
        let began = Instant::now();
        // Before any listed pipeline is queued: those it names are then
        // passed over undescribed (`Pending::make`).
        super::manifest::load();
        let with_variant = super::created::quads();
        let [mut queued, mut variants] = [0u64; 2];
        let smart = prewarm_mode() == PrewarmMode::Smart;
        let mut smart_candidates: Vec<Arc<Pending>> = Vec::new();
        // What is read here is also what the first save of the list needs
        // of the files (`super::created::seed`), so that the blobs' writer
        // does not read and key them again; only when both read whole.
        let read = super::blobs::dir().map(|dir| super::created::read_listed(dir, |pending| {
            let p = shared(pending);
            if smart && !is_essential(&p) {
                smart_candidates.push(p.clone());
            } else {
                queue(&p);
            }
            queued += 1;
            // `LARP_QUAD_PREWARM=1`: also every pipeline that can take the
            // quad sample mask (the title's dithered fade-in), not only those
            // an earlier run's draw asked a variant of. An unseen variant is
            // not ready at its first fade-in draw: since v1.2.1 that draw is
            // drawn whole with the base pipeline until the workers have made
            // it (by default), or waits for it to be compiled on the draw
            // thread, 0.3-1.8 s each (83 of one run's 93 in-play compiles),
            // with `LARP_QUAD_VARIANT_WAIT=1`. Prewarmed, it is made here and
            // kept (`keeps_quad_variant`), so it is ready. Guessing is why it
            // is opt-in: #109 narrowed the startup prewarm to the variants
            // used before, as guessed ones caused real creations on warm
            // starts. `takes_quad_mask` keeps the guess to pipelines that can
            // take the mask at all.
            if let Some(g) = p.graphics.as_deref()
                && (with_variant.contains(p.key()) || (quad_prewarm() && g.takes_quad_mask()))
            {
                queue(&shared(Pending::quad_of(&p)));
                variants += 1;
            }
            p
        }));
        if smart && !smart_candidates.is_empty() {
            if smart_tier1_reps_enabled() {
                // Legacy opt-in (`LARP_SMART_TIER1_REPS=1`) manifest-deterministic
                // Tier-1 pre-pass: mark every shader pair whose representative
                // blob is already on disk BEFORE picking any uncovered representative.
                let mut on_disk_flags = Vec::with_capacity(smart_candidates.len());
                {
                    let mut pairs = PREWARMED_SHADER_PAIRS.lock().unwrap_or_else(|e| e.into_inner());
                    for p in &smart_candidates {
                        let present = manifest_blob_on_disk(&p.key);
                        if present && !p.computes() {
                            pairs.insert(shader_pair_sig(&p.shaders));
                        }
                        on_disk_flags.push(present);
                    }
                }
                for (p, present) in smart_candidates.into_iter().zip(on_disk_flags) {
                    if !present {
                        queue(&p);
                    }
                }
            } else {
                for p in smart_candidates {
                    if !manifest_blob_on_disk(&p.key) {
                        queue(&p);
                    }
                }
            }
        }
        let without_shader = match read {
            Some(Ok(read)) => {
                let n = read.without_shader;
                super::created::seed(read);
                n
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, "pipelines: the listed creations could not be read");
                0
            }
            None => 0,
        };
        tracing::info!(
            listed = queued + without_shader,
            queued,
            quad_mask_variants = variants,
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

/// `LARP_QUAD_PREWARM=1`: [`listed`] and [`created`] also prewarm the quad
/// mask variant of every pipeline that can take the mask
/// (`GraphicsState::takes_quad_mask`), not only those a draw asked for in an
/// earlier run. Opt-in: upstream's #109 narrowed the startup prewarm to
/// previously used variants because guessing caused real creations on warm
/// starts. Since v1.2.1 every quad mask variant made is kept resident while
/// the commit headroom holds (`keeps_quad_variant`), so the guessed ones cost
/// memory too; the drawn-pipeline commit guard pauses that.
fn quad_prewarm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_quad_prewarm(std::env::var("LARP_QUAD_PREWARM").ok().as_deref());
        if on {
            tracing::info!("pipelines (LARP_QUAD_PREWARM): quad mask variants of every depth-tested triangle pipeline are prewarmed");
        }
        on
    })
}

/// The value of `LARP_QUAD_PREWARM`: on only for `1`.
fn parse_quad_prewarm(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Quad mask variants queued with their pipeline's creation before the
/// render phases (`LARP_QUAD_PREWARM`).
static QUAD_AT_CREATION: AtomicU64 = AtomicU64::new(0);

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued. The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// The title's render phases are built ([`wait_until_all_made`] returned):
/// its creations from then are in play.
static PHASES_DONE: AtomicBool = AtomicBool::new(false);

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
/// Whether the title is currently blocked waiting for bulk pipeline
/// compilation (initial menu hold OR Phase-2 render-phase build). Workers and
/// blob writers run at normal priority during bulk compile and drop back to
/// below normal the instant gameplay starts.
pub(crate) fn bulk_compiling() -> bool {
    holding_input() || AT_PHASES.load(Ordering::Relaxed)
}

/// Whether the background blob writers should currently run at normal priority.
pub(super) fn writer_normal_priority() -> bool {
    raised_now(bulk_compiling(), raise_in_hold())
}

fn wake_workers() {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    for work in [InWorldWork::Any, InWorldWork::Requested, InWorldWork::Parked] {
        work.signal().notify_all();
    }
}

fn set_worker_phase(flag: &AtomicBool, active: bool) {
    // Reclassify sleepers under the same lock as the eligibility check and wait
    // (GPL-3.0-or-later, ported from Project-Kovak / MiniXS #501).
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    flag.store(active, Ordering::Relaxed);
    for work in [InWorldWork::Any, InWorldWork::Requested, InWorldWork::Parked] {
        work.signal().notify_all();
    }
}

pub fn wait_until_all_made() {
    let began = Instant::now();
    let waiting = pending_for_gate();
    feeder();
    set_worker_phase(&AT_PHASES, true);
    while pending_for_gate() > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    set_worker_phase(&AT_PHASES, false);
    // Pause `IdleOnly` `COLD_BG` BEFORE lifting the render-phase gate so the
    // initial loading-to-world transition never launches concurrent `amdxc64`
    // background PSO builds on top of the first 3D / RT frames; `COLD_BG` only
    // resumes once the player later sits in a genuine low-draw menu (`>= 2`
    // consecutive `< 100` draws/frame windows).
    note_3d_activity();
    PHASES_DONE.store(true, Ordering::Release);
    wake_workers();
    super::shed_dxil();
    tracing::info!(
        queued_at_its_start = waiting,
        prewarm_mode = ?prewarm_mode(),
        smart_deferred = SMART_DEFERRED.load(Ordering::Relaxed),
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
    if keep_world_load() {
        tracing::info!(
            world_load_kept = WORLD_LOAD_KEPT.load(Ordering::Relaxed),
            world_load_marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed),
            "pipelines (LARP_KEEP_WORLD_LOAD): the world's load is over"
        );
    }
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// One left the foreground queue made.
fn finished(essential: bool) {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if essential {
        ESSENTIAL_FINISHED.fetch_add(1, Ordering::Relaxed);
        ESSENTIAL_WAITING.fetch_sub(1, Ordering::Relaxed);
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Accounts for one completed (or compiler-crashed) worker job according to
/// the exact queue lane it was popped from.
fn finished_work(kind: WorkKind) {
    match kind {
        WorkKind::Queued { essential } => finished(essential),
        WorkKind::ColdBg => {
            COLD_BG_FINISHED.fetch_add(1, Ordering::Relaxed);
            COLD_BG_WAITING.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    let spawned = std::thread::Builder::new().name("larp-pipelines-progress".into()).spawn(|| {
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = finished_for_banner();
        let mut batch_made_from = super::blobs::MADE.load(Ordering::Relaxed);
        let mut batch_loaded_from = super::blobs::LOADED.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64, bool)> = None;
        let mut last_commit_sample = Instant::now();
        let mut commit_warning_active = false;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let paused = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
            if commit_sample_wanted(keep_graphics_pipelines(), keep_drawn_pipelines_enabled(), paused)
                && last_commit_sample.elapsed() >= COMMIT_SAMPLE_INTERVAL
            {
                last_commit_sample = Instant::now();
                let _one = GUARD_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(commit) = SystemCommit::sample() {
                    if keep_graphics_pipelines() {
                        let low = commit.headroom() < LOW_COMMIT_HEADROOM_BYTES;
                        if low && !commit_warning_active {
                            commit.report(LOW_COMMIT_HEADROOM_BYTES, "running");
                        }
                        commit_warning_active = low;
                    }
                    // Every sample, not only a low one: a pause ends once
                    // the headroom is back (#2446). A paused guard is
                    // looked at whatever the settings: a quad mask variant's
                    // worker pauses it with drawn-pipeline retention off.
                    if keep_drawn_pipelines_enabled() || DRAWN_COMMIT_LOW.load(Ordering::Relaxed) {
                        apply_drawn_commit_guard(&commit);
                    }
                }
            }
            let waiting = pending_for_gate();
            let made = finished_for_banner().saturating_sub(batch_from);
            let of = made + waiting;
            let compiled = super::blobs::MADE.load(Ordering::Relaxed).saturating_sub(batch_made_from);
            let loaded = super::blobs::LOADED.load(Ordering::Relaxed).saturating_sub(batch_loaded_from);
            let loading_cache = loaded > 0 && loaded >= compiled;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if hold && LISTED_QUEUED.load(Ordering::Relaxed) && since.elapsed() >= HOLD_EMPTY {
                    note_hold_ended();
                    set_worker_phase(&HOLD, false);
                    let (shader_cache_hits, shader_cache_misses) = crate::shader_cache::counts();
                    super::shed_dxil();
                    // The `_s` times are thread-seconds summed over every
                    // thread since the start, as in the "host pipelines: all
                    // made" line: they run past the wall time with workers
                    // side by side.
                    let secs = |ns: &AtomicU64| ns.load(Ordering::Relaxed) as f64 / 1e9;
                    tracing::info!(
                        made,
                        prewarm_mode = ?prewarm_mode(),
                        smart_tier1_reps = SMART_TIER1_REPS.load(Ordering::Relaxed),
                        smart_deferred = SMART_DEFERRED.load(Ordering::Relaxed),
                        cold_bg_waiting = COLD_BG_WAITING.load(Ordering::Relaxed),
                        cold_bg_finished = COLD_BG_FINISHED.load(Ordering::Relaxed),
                        resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                        loaded_with_blob = super::blobs::LOADED.load(Ordering::Relaxed),
                        skipped_with_blob = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                        created_without_blob = super::blobs::MADE.load(Ordering::Relaxed),
                        manifest_skipped = super::manifest::SKIPPED.load(Ordering::Relaxed),
                        translating_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[0])),
                        waiting_for_translations_s = format_args!("{:.1}", secs(&super::TRANSLATION_NS[1])),
                        workers_making_s = format_args!("{:.1}", secs(&WORKER_NS[1])),
                        pipeline_queue_peak = HOLD_PEAK.load(Ordering::Relaxed),
                        blob_writer_queue_peak = super::blobs::queue_peak(),
                        shader_cache_hits,
                        shader_cache_misses,
                        worker_priority_boosts = BOOSTS.load(Ordering::Relaxed),
                        "pipelines: every queued one is made, the title gets its input"
                    );
                    if quad_prewarm() {
                        tracing::info!(
                            quad_variants_at_creation = QUAD_AT_CREATION.load(Ordering::Relaxed),
                            "pipelines (LARP_QUAD_PREWARM): quad mask variants queued with their pipeline's creation"
                        );
                    }
                    if preload_asked(std::env::var("LARP_PRELOAD").ok().as_deref()) {
                        preload_done(made);
                    }
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = finished_for_banner();
                    batch_made_from = super::blobs::MADE.load(Ordering::Relaxed);
                    batch_loaded_from = super::blobs::LOADED.load(Ordering::Relaxed);
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            if (hold || of >= SHOWN_FROM) && shown != Some((made, of, loading_cache)) {
                shown = Some((made, of, loading_cache));
                if !hide_pipeline_banner() {
                    crate::overlay::show_painted_at_top(
                        crate::overlay::livingprism_pipeline_card(made, of, loading_cache),
                    );
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        note_hold_ended();
        set_worker_phase(&HOLD, false);
    }
}

/// Whether `LARP_HIDE_PIPELINE_BANNER` explicitly suppresses the top-center
/// `"Optimizing Shaders"` card (`1|true|yes|on`, default `false`).
fn parse_hide_pipeline_banner(raw: Option<&str>) -> bool {
    match raw.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) => matches!(v.as_str(), "1" | "true" | "yes" | "on"),
        None => false,
    }
}

fn hide_pipeline_banner() -> bool {
    static HIDDEN: OnceLock<bool> = OnceLock::new();
    *HIDDEN.get_or_init(|| {
        parse_hide_pipeline_banner(std::env::var("LARP_HIDE_PIPELINE_BANNER").ok().as_deref())
    })
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn run_with_frame_budget(
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::PipelineWaitUs, whole.as_micros() as u64);
}

fn wait(p: &Arc<Pending>, frame: u64) {
    let _zone = larp_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        if !p.computes()
            && let Some(essential) = claim(p)
        {
            make_here(p, essential);
        } else {
            until_made(p, left);
        }
    });
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    let _zone = larp_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Deferred cold graphics permutation queued for Tier-2 idle background blob warming (`Smart` mode).
const COLD_BG: u8 = 1;
/// Listed, or created by the title, and asked for by nothing yet (Tier-1 / Full).
const QUEUED: u8 = 2;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 3;
const MAKING: u8 = 4;
/// Materialized (or permanently refused): eligible for LRU eviction back to
/// `NOT_QUEUED` when `LARP_MAX_RESIDENT_MB > 0`, and ignored by `push_with_delta`.
const MADE: u8 = 5;

/// Which counter family owns an active worker job (used on completion and in `lost()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkKind {
    Queued { essential: bool },
    ColdBg,
}

/// Exact counter deltas emitted by [`Queue::push_with_delta`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct PushDelta {
    enqueued: bool,
    new_overall: bool,
    new_essential: bool,
    new_cold_bg: bool,
    promoted_from_cold_bg: bool,
}

impl PushDelta {
    fn changed(self) -> bool {
        self.enqueued
    }
}

/// How far into each graphics lane [`Queue::pop_foreground`] looks for a pipeline
/// whose new shaders no other worker is compiling: with O(1) hash lookups
/// (`compiling_counts`), scanning up to 2048 entries eliminates duplicate
/// material shader compiles even across wide material variant batches.
const GRAPHICS_SCAN: usize = 2048;

struct Queue {
    /// Draw/dispatch-requested pipelines: always first.
    requested: VecDeque<Arc<Pending>>,
    /// Compute pipelines, made ahead of graphics variants: the slowest
    /// to make start with every worker free, not as the last few.
    compute_queued: VecDeque<Arc<Pending>>,
    /// Essential graphics pipelines (drawn, quad variants, shadow casters,
    /// early pipelines, world-load, Tier-1 shader reps): compiled ahead of cold permutations.
    essential_graphics: VecDeque<Arc<Pending>>,
    /// Remaining cold graphics permutations queued in `PrewarmMode::Full` (foreground).
    cold_graphics: VecDeque<Arc<Pending>>,
    /// Non-Tier-1 cold graphics permutations queued for Tier-2 idle background
    /// blob warming in `PrewarmMode::Smart` (isolated from `WAITING`/`HOLD`).
    cold_bg: VecDeque<Arc<Pending>>,
    /// Every shader a popped pipeline had ([`Pending::stage_keys`]): the
    /// first pipeline with one has the driver compile it.
    started: HashSet<usize>,
    /// Shader keys currently being compiled for the first time, with active
    /// worker reference count for O(1) conflict lookup in `pop_graphics_lane`.
    compiling_counts: HashMap<usize, usize>,
    /// Shader keys each worker registered in [`compiling_counts`], cleared in
    /// O(stages) when that worker pops again or leaves ([`Queue::done`]).
    worker_compiling: HashMap<usize, Vec<usize>>,
}

impl Queue {
    fn new() -> Self {
        Self {
            requested: VecDeque::new(),
            compute_queued: VecDeque::new(),
            essential_graphics: VecDeque::new(),
            cold_graphics: VecDeque::new(),
            cold_bg: VecDeque::new(),
            started: HashSet::new(),
            compiling_counts: HashMap::new(),
            worker_compiling: HashMap::new(),
        }
    }

    /// Worker `worker` made what it popped last (or leaves).
    fn done(&mut self, worker: usize) {
        if let Some(keys) = self.worker_compiling.remove(&worker) {
            for key in keys {
                if let Some(count) = self.compiling_counts.get_mut(&key) {
                    *count -= 1;
                    if *count == 0 {
                        self.compiling_counts.remove(&key);
                    }
                }
            }
        }
    }

    fn register_worker_keys(&mut self, worker: usize, p: &Pending) {
        let mut worker_keys = Vec::new();
        for key in p.stage_keys() {
            if self.started.insert(key) {
                *self.compiling_counts.entry(key).or_insert(0) += 1;
                worker_keys.push(key);
            }
        }
        if !worker_keys.is_empty() {
            self.worker_compiling.insert(worker, worker_keys);
        }
    }

    /// Queues a pipeline, or promotes a queued/`COLD_BG` one to a higher priority lane.
    fn push_with_delta(&mut self, p: &Arc<Pending>, priority: u8, essential: bool) -> PushDelta {
        let prev = p.queue_state.load(Ordering::Relaxed);
        let want_essential = priority >= QUEUED && (essential || priority == REQUESTED);
        if prev >= priority {
            // Upgrade a queued cold graphics pipeline to essential if needed.
            if prev == QUEUED
                && priority == QUEUED
                && want_essential
                && !p.essential_queued.swap(true, Ordering::Relaxed)
            {
                if p.computes() {
                    self.compute_queued.push_back(p.clone());
                } else {
                    self.essential_graphics.push_back(p.clone());
                }
                return PushDelta { enqueued: true, new_essential: true, ..PushDelta::default() };
            }
            return PushDelta::default();
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == COLD_BG {
            self.cold_bg.push_back(p.clone());
            return PushDelta { enqueued: true, new_cold_bg: true, ..PushDelta::default() };
        }
        let promoted_from_cold_bg = prev == COLD_BG;
        let new_overall = prev == NOT_QUEUED || promoted_from_cold_bg;
        let new_essential = want_essential && !p.essential_queued.swap(true, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if p.computes() {
            self.compute_queued.push_back(p.clone());
        } else if want_essential {
            self.essential_graphics.push_back(p.clone());
        } else {
            self.cold_graphics.push_back(p.clone());
        }
        PushDelta {
            enqueued: true,
            new_overall,
            new_essential,
            new_cold_bg: false,
            promoted_from_cold_bg,
        }
    }

    #[cfg(test)]
    fn push(&mut self, p: &Arc<Pending>, priority: u8, essential: bool) -> Option<(bool, bool)> {
        let d = self.push_with_delta(p, priority, essential);
        d.changed().then_some((d.new_overall, d.new_essential))
    }

    /// The next foreground pipeline for worker `worker` to make, marked as being
    /// made by it ([`Pending::maker`]) under the queue's lock, along with its
    /// [`WorkKind::Queued`] ownership token.
    fn pop_foreground(&mut self, worker: usize) -> Option<(Arc<Pending>, WorkKind)> {
        self.done(worker);
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED);
        // A queued entry can have been asked for since, and claimed.
        let p = requested
            .or_else(|| {
                std::iter::from_fn(|| self.compute_queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })
            .or_else(|| Self::pop_graphics_lane(&mut self.essential_graphics, &self.compiling_counts))
            .or_else(|| Self::pop_graphics_lane(&mut self.cold_graphics, &self.compiling_counts))?;
        self.register_worker_keys(worker, &p);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.maker.store(worker_id(worker), Ordering::Release);
        let essential = p.essential_queued.swap(false, Ordering::Relaxed);
        Some((p, WorkKind::Queued { essential }))
    }

    /// Pops only draw/dispatch-requested pipelines for in-world overflow workers
    /// (`InWorldWork::Requested`, MiniXS #501).
    fn pop_requested(&mut self, worker: usize) -> Option<(Arc<Pending>, WorkKind)> {
        self.done(worker);
        let p = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)?;
        self.register_worker_keys(worker, &p);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.maker.store(worker_id(worker), Ordering::Release);
        let essential = p.essential_queued.swap(false, Ordering::Relaxed);
        Some((p, WorkKind::Queued { essential }))
    }

    /// The next Tier-2 `COLD_BG` pipeline for an idle background worker to warm.
    /// Skips stale entries that were promoted to `QUEUED`/`REQUESTED` since push.
    fn pop_cold_bg(&mut self, worker: usize) -> Option<(Arc<Pending>, WorkKind)> {
        self.done(worker);
        while self
            .cold_bg
            .front()
            .is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != COLD_BG)
        {
            self.cold_bg.pop_front();
        }
        let p = self.cold_bg.pop_front()?;
        self.register_worker_keys(worker, &p);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        p.maker.store(worker_id(worker), Ordering::Release);
        Some((p, WorkKind::ColdBg))
    }

    #[cfg(test)]
    fn pop(&mut self, worker: usize) -> Option<(Arc<Pending>, bool)> {
        self.pop_foreground(worker).map(|(p, kind)| match kind {
            WorkKind::Queued { essential } => (p, essential),
            WorkKind::ColdBg => unreachable!("pop_foreground never yields ColdBg"),
        })
    }

    /// The first queued graphics pipeline in `lane` none of whose shaders
    /// another worker is compiling for the first time, within [`GRAPHICS_SCAN`]
    /// of the front; else the front one. Uses O(1) hash lookups in
    /// `compiling_counts`.
    fn pop_graphics_lane(
        lane: &mut VecDeque<Arc<Pending>>,
        compiling_counts: &HashMap<usize, usize>,
    ) -> Option<Arc<Pending>> {
        // A queued entry can have been asked for since, and claimed.
        while lane.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != QUEUED) {
            lane.pop_front();
        }
        let at = if compiling_counts.is_empty() {
            0
        } else {
            lane.iter()
                .take(GRAPHICS_SCAN)
                .position(|p| {
                    p.queue_state.load(Ordering::Relaxed) == QUEUED
                        && !p.stage_keys().any(|k| compiling_counts.contains_key(&k))
                })
                .unwrap_or(0)
        };
        lane.remove(at)
    }
}
static QUEUE: LazyLock<Mutex<Queue>> = LazyLock::new(|| Mutex::new(Queue::new()));

// Per-eligibility condvars so `notify_one` never wakes a parked worker that
// cannot take the queued PSO (GPL-3.0-or-later, ported from Project-Kovak / MiniXS #501).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InWorldWork {
    Any,
    Requested,
    Parked,
}

impl InWorldWork {
    fn for_worker(worker: usize, cap: usize, requested_cap: usize, bulk: bool) -> Self {
        if bulk || worker < cap {
            Self::Any
        } else if worker < requested_cap {
            Self::Requested
        } else {
            Self::Parked
        }
    }

    fn wake_targets(priority: u8) -> &'static [Self] {
        if priority == REQUESTED {
            &[Self::Any, Self::Requested]
        } else {
            &[Self::Any]
        }
    }

    fn signal(self) -> &'static Condvar {
        static AVAILABLE: [Condvar; 3] = [const { Condvar::new() }; 3];
        &AVAILABLE[self as usize]
    }
}

/// How many pipeline workers may run concurrently on non-requested PSOs during
/// active gameplay (`!bulk_compiling()`): `(logical / 6).clamp(1, 3)`
/// (MiniXS #501 — 2 on 6C/12T, 3 on 18T+), overrideable via
/// `LARP_IN_WORLD_PIPELINE_WORKERS`.
fn in_world_worker_cap_for(logical: usize, env_val: Option<&str>) -> usize {
    let default = (logical / 6).clamp(1, 3);
    env_val
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.max(1))
        .unwrap_or(default)
}

fn in_world_worker_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        let env_val = std::env::var("LARP_IN_WORLD_PIPELINE_WORKERS").ok();
        let cap = in_world_worker_cap_for(logical, env_val.as_deref());
        tracing::info!(
            in_world_cap = cap,
            logical,
            "host pipeline workers: in-world concurrency cap"
        );
        cap
    })
}

fn in_world_requested_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        (logical / 3).clamp(2, 3).max(in_world_worker_cap())
    })
}

/// Enqueues a non-Tier-1 cold graphics permutation for Tier-2 idle background
/// disk-blob warming (`Smart` mode), isolated from `WAITING`/`ESSENTIAL_WAITING`/`HOLD`.
fn start_cold_bg(p: &Arc<Pending>) {
    if p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED {
        return;
    }
    if !p.deferred_counted.swap(true, Ordering::Relaxed) {
        SMART_DEFERRED.fetch_add(1, Ordering::Relaxed);
    }
    if bg_cold_worker_limit() == 0 || !workers() {
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let delta = queue.push_with_delta(p, COLD_BG, false);
    if delta.new_cold_bg {
        let prev = COLD_BG_WAITING.fetch_add(1, Ordering::Relaxed);
        if prev == 0
            && bg_cold_live_gameplay_ready(
                bulk_compiling(),
                PHASES_HOOKED.load(Ordering::Relaxed),
                PHASES_DONE.load(Ordering::Relaxed),
            )
        {
            InWorldWork::Any.signal().notify_all();
        }
    }
}

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8, essential: bool) {
    // An ask looks under the lock ([`Queue::push_with_delta`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED
        && p.queue_state.load(Ordering::Relaxed) >= priority
        && (!essential || p.essential_queued.load(Ordering::Relaxed))
    {
        return;
    }
    if !workers() {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev <= COLD_BG
            && p.queue_state
                .compare_exchange(prev, MAKING, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let delta = queue.push_with_delta(p, priority, essential);
    if delta.changed() {
        if delta.promoted_from_cold_bg {
            COLD_BG_WAITING.fetch_sub(1, Ordering::Relaxed);
        }
        if delta.new_overall {
            let waiting = WAITING.fetch_add(1, Ordering::Relaxed) + 1;
            PEAK.fetch_max(waiting, Ordering::Relaxed);
            HOLD_PEAK.fetch_max(waiting, Ordering::Relaxed);
        }
        if delta.new_essential {
            ESSENTIAL_WAITING.fetch_add(1, Ordering::Relaxed);
        }
        for work in InWorldWork::wake_targets(priority) {
            work.signal().notify_one();
        }
    }
}

fn worker_ordinal_for(worker: usize, hold_role: Option<(usize, usize)>) -> usize {
    hold_role.map_or(worker, |(i, _)| i)
}

fn next(worker: usize, hold_role: Option<(usize, usize)>) -> Option<(Arc<Pending>, WorkKind)> {
    let worker_ordinal = worker_ordinal_for(worker, hold_role);
    let can_cold_bg = worker_ordinal < bg_cold_worker_limit();
    let cap = in_world_worker_cap();
    let req_cap = in_world_requested_cap();
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some((i, steady)) = hold_role
            && leaves(i, steady, keep_hold_workers())
        {
            queue.done(worker);
            return None;
        }
        let mode = InWorldWork::for_worker(worker_ordinal, cap, req_cap, bulk_compiling());
        match mode {
            InWorldWork::Any => {
                if let Some(item) = queue.pop_foreground(worker) {
                    return Some(item);
                }
                if can_cold_bg && !queue.cold_bg.is_empty() {
                    let paused_for_3d =
                        bg_prewarm_mode() == BgPrewarmMode::IdleOnly && active_3d_gameplay();
                    let fast_pause = !bg_cold_live_gameplay_ready(
                        bulk_compiling(),
                        PHASES_HOOKED.load(Ordering::Relaxed),
                        PHASES_DONE.load(Ordering::Relaxed),
                    ) || paused_for_3d
                        || IN_WAIT.load(Ordering::Relaxed) > 0
                        || DRAWN_COMMIT_LOW.load(Ordering::Relaxed)
                        || super::blobs::queued_writes() >= BG_COLD_MAX_QUEUED_BLOBS;
                    if fast_pause {
                        queue.done(worker);
                        queue = mode
                            .signal()
                            .wait_timeout(queue, Duration::from_millis(250))
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                        continue;
                    }
                    // Check OS memory headroom outside QUEUE lock so title draw threads never block.
                    queue.done(worker);
                    drop(queue);
                    let mem_low = avail_memory_headroom().is_some_and(|(commit, phys)| {
                        commit < BG_COLD_MIN_COMMIT_BYTES || phys < BG_COLD_MIN_PHYS_BYTES
                    });
                    queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some((i, steady)) = hold_role
                        && leaves(i, steady, keep_hold_workers())
                    {
                        queue.done(worker);
                        return None;
                    }
                    if let Some(item) = queue.pop_foreground(worker) {
                        return Some(item);
                    }
                    let paused_now =
                        bg_prewarm_mode() == BgPrewarmMode::IdleOnly && active_3d_gameplay();
                    if mem_low || paused_now || IN_WAIT.load(Ordering::Relaxed) > 0 {
                        queue = mode
                            .signal()
                            .wait_timeout(queue, Duration::from_millis(250))
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                        continue;
                    }
                    if let Some(item) = queue.pop_cold_bg(worker) {
                        return Some(item);
                    }
                    continue;
                }
            }
            InWorldWork::Requested => {
                if let Some(item) = queue.pop_requested(worker) {
                    return Some(item);
                }
            }
            InWorldWork::Parked => {}
        }
        queue.done(worker);
        queue = mode.signal().wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
///
/// Fewer on a PC with less memory ([`default_workers_for`]), and more
/// while the title is held at its menu ([`hold_workers_for`]): the second
/// count, of which those past the first leave when the hold ends.
/// On AMD the default is capped at 8: the driver's compiler (amdxc64)
/// crashes under parallel load (larp #208). An explicit
/// `LARP_PRELOAD_THREADS` (or `LARP_PRELOAD_CPU`) value still wins:
/// `low`, `medium`, `high`, `max` or a number.
fn worker_count() -> (usize, usize) {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let ram_gib = total_ram_gib();
    let default = default_workers_for(logical, ram_gib);
    let env_val = std::env::var("LARP_PRELOAD_THREADS")
        .or_else(|_| std::env::var("LARP_PRELOAD_CPU"))
        .ok();
    let asked = match env_val.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => Some((logical / 4).max(1)),
        Some("medium" | "med") => Some((logical / 2).max(2)),
        Some("high") => Some((logical * 3 / 4).clamp(2, 24)),
        Some("max" | "full") => Some(logical.clamp(2, 32)),
        Some(n) => n.parse::<usize>().ok().map(|v| v.clamp(1, 32)),
        None => None,
    };
    let (mut workers, mut while_held) = match asked {
        Some(n) => (n, n),
        None => (default, hold_workers_for(logical, ram_gib)),
    };
    if asked.is_none() && amd_host() {
        let guard_active = super::host::compiler_guard::active();
        let hold_cap = amd_hold_worker_cap(logical, ram_gib, guard_active);
        workers = workers.min(8);
        while_held = while_held.min(hold_cap);
        tracing::info!(
            workers,
            while_held,
            hold_cap,
            guard_active,
            logical,
            ram_gib = ?ram_gib,
            "host pipeline workers: AMD steady capped at 8, blocking-hold capped at {hold_cap} (amdxc64 safety; LARP_PRELOAD_THREADS wins)"
        );
    }
    tracing::info!(workers, while_held, logical, ram_gib = ?ram_gib, "host pipeline workers: started");
    (workers, while_held)
}

/// Safe blocking-hold worker cap on AMD: `8` by default, scaling up to
/// `(logical * 3 / 4).clamp(8, 12)` (still capped at `12` to keep `amdxc64`
/// memory safe) when the narrow C SEH `compiler_guard` is active on systems
/// with `>= 24 GiB` RAM and `>= 12` logical cores.
fn amd_hold_worker_cap(logical: usize, ram_gib: Option<u64>, compiler_guard_active: bool) -> usize {
    if compiler_guard_active && ram_gib.is_some_and(|gb| gb >= 24) && logical >= 12 {
        (logical * 3 / 4).clamp(8, 12)
    } else {
        8
    }
}

/// Installed physical RAM in GiB (rounded down), or `None` if unavailable.
pub(super) fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `dwLength` is initialized to the struct's exact size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0 {
        Some(mem.ullTotalPhys >> 30)
    } else {
        None
    }
}

/// Default pipeline compiler worker count: scaled to CPU threads AND capped by
/// physical RAM so concurrent D3D12 driver compiles (~400–600 MB working set each)
/// do not exhaust system memory or thrash the pagefile on 16–32 GiB PCs.
///
/// Measured on 12 threads with 32 GiB, the whole set made anew (83,961
/// pipelines, the driver's own cache empty): 8 workers 2,104 s and 9.9 GB
/// private at most, 9 workers 1,854 s and 9.5 GB, 12 workers 1,723 s and
/// 11.5 GB with 13 GB of the PC's memory still free.
fn default_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    let cpu_target = (logical * 3 / 4).clamp(2, 24);
    cpu_target.min(memory_cap(ram_gib)).max(2)
}

/// The most workers a PC's memory lets compile at once.
fn memory_cap(ram_gib: Option<u64>) -> usize {
    // (A PC sold with n GiB reports a little under it: 31 for 32.)
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

/// How many workers make pipelines while the title is held at its menu
/// ([`holding_input`]): one for each logical processor, up to 24 and to what
/// the memory lets ([`memory_cap`]). The title draws its menu and nothing
/// else then, and the workers stay below its threads' priority.
fn hold_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    logical.clamp(2, 24).min(memory_cap(ram_gib)).max(default_workers_for(logical, ram_gib))
}

/// Whether extra hold workers stay alive: during the initial menu hold AND
/// through Phase 2 (`render_phases_create`) when the render-phase detour is
/// hooked, so Phase 2 compiles at full worker parallelism and extra workers
/// exit the instant gameplay begins (`PHASES_DONE`).
fn keep_hold_workers_state(holding: bool, phases_hooked: bool, phases_done: bool) -> bool {
    holding || (phases_hooked && !phases_done)
}

fn keep_hold_workers() -> bool {
    keep_hold_workers_state(
        holding_input(),
        PHASES_HOOKED.load(Ordering::Relaxed),
        PHASES_DONE.load(Ordering::Relaxed),
    )
}

/// Whether worker `index` leaves: one of those only the hold/Phase-2 bulk
/// compile has ([`hold_workers_for`]), once bulk compile is over.
fn leaves(index: usize, steady: usize, keep_extra: bool) -> bool {
    index >= steady && !keep_extra
}

/// The pipeline workers' stack size, if not the default (2 MiB).
///
/// The host driver compiles on these threads: under Wine, vkd3d-proton's
/// DXIL to SPIR-V translation recurses deep enough to pass 2 MiB on some of
/// the title's programs (taken from the Darner fork, `0a7cc751e`).
/// `LARP_WORKER_STACK_MB=<n>` sets it (`0`: the default); unset, 64 MiB
/// under Wine, the default elsewhere. Reserved, not committed: it costs
/// address space, not memory.
fn worker_stack() -> Option<usize> {
    let mb = std::env::var("LARP_WORKER_STACK_MB").ok().and_then(|v| v.trim().parse::<usize>().ok());
    match mb {
        Some(0) => None,
        Some(mb) => Some(mb.min(1024) << 20),
        None => crate::host::on_wine().then_some(64 << 20),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        // Initialize worker counts (and therefore `crate::host::host()` / `host_is_amd()`)
        // before deciding whether the legacy VEH fallback guard is needed.
        let (steady, while_held) = worker_count();
        guard_start();
        for i in 0..while_held {
            running |= spawn_worker_slot(Some((i, steady)));
        }
        running
    })
}

/// Whether the workers run at normal priority while the title is held at
/// its menu ([`holding_input`]), and below normal only from then on.
/// `LARP_PIPELINE_HOLD_PRIORITY=normal|below`.
fn raise_in_hold() -> bool {
    static RAISE: OnceLock<bool> = OnceLock::new();
    *RAISE.get_or_init(|| parse_raise_in_hold(std::env::var("LARP_PIPELINE_HOLD_PRIORITY").ok().as_deref()))
}

fn parse_raise_in_hold(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("normal" | "1") => true,
        Some("below" | "below_normal" | "0") => false,
        _ => RAISE_IN_HOLD_DEFAULT,
    }
}

const RAISE_IN_HOLD_DEFAULT: bool = true;

/// Whether a worker runs at normal priority for the pipeline it makes next.
fn raised_now(holding: bool, raise_in_hold: bool) -> bool {
    holding && raise_in_hold
}

/// Workers a waiting thread can raise ([`boost_maker`]); any past these
/// keep their own priority throughout.
const BOOSTABLE: usize = 64;

/// Each worker's thread, duplicated with only the rights to set and read
/// its priority ([`register_worker`]); 0 before it starts or if that
/// failed. Never closed: a waiter may hold one it just read, and a closed
/// handle's value can be reused for another object; a thread that left
/// keeps a valid handle its priority calls fail on.
static WORKER_HANDLES: [AtomicUsize; BOOSTABLE] = [const { AtomicUsize::new(0) }; BOOSTABLE];

/// Boost state per worker in [`BOOSTED`]: unboosted, provisionally
/// checking ownership under [`PRIORITY_LOCKS`], or raised to normal priority.
/// Separating `BOOST_CHECKING` from `BOOST_RAISED` keeps `after_made`
/// lock-free when unboosted without letting a stale waiter's provisional
/// check make a live waiter (or `boost_on_pop`) skip raising on its
/// lock-free fast path.
const BOOST_NONE: u8 = 0;
const BOOST_CHECKING: u8 = 1;
const BOOST_RAISED: u8 = 2;

/// Workers raised to normal priority by a thread waiting for the pipeline
/// they make ([`boost_maker`]), until they set themselves back
/// ([`after_made`]). Set and cleared only under the worker's lock
/// ([`PRIORITY_LOCKS`]); read without it only to skip taking it.
static BOOSTED: [AtomicU8; BOOSTABLE] = [const { AtomicU8::new(BOOST_NONE) }; BOOSTABLE];

/// Taken around each change of worker `i`'s priority and of its mark in
/// [`BOOSTED`], by the worker and by the threads that raise it: every
/// priority call on one worker is ordered by it, so a worker never sets
/// itself back over a raise it has not seen, and a raise never lands after
/// the worker is done with the pipeline it was for. Not taken by a worker
/// whose priority stays as it knows it, nor by a waiter that finds it marked.
static PRIORITY_LOCKS: [Mutex<()>; BOOSTABLE] = [const { Mutex::new(()) }; BOOSTABLE];

/// Worker `i`'s id in [`Pending::maker`]: its index plus one.
fn worker_id(i: usize) -> u32 {
    u32::try_from(i + 1).unwrap_or(u32::MAX)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPriority {
    Normal,
    BelowNormal,
    Idle,
}

/// Sets the calling worker's own priority: normal, below normal, or idle.
/// Whether it was set.
fn set_own_thread_priority(priority: WorkerPriority) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_IDLE,
        THREAD_PRIORITY_NORMAL,
    };
    let raw = match priority {
        WorkerPriority::Normal => THREAD_PRIORITY_NORMAL,
        WorkerPriority::BelowNormal => THREAD_PRIORITY_BELOW_NORMAL,
        WorkerPriority::Idle => THREAD_PRIORITY_IDLE,
    };
    // SAFETY: a plain call on our own thread's pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), raw) != 0 }
}

/// Keeps worker `i`'s thread handle for [`boost_maker`] (on the worker's own thread).
fn register_worker(i: usize) {
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
    };
    let Some(slot) = WORKER_HANDLES.get(i) else { return };
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates this thread's pseudo handle into a real one, for
    // this process, with no options.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
        )
    } != 0;
    if duplicated {
        slot.store(handle as usize, Ordering::Release);
    } else {
        tracing::debug!(worker = i, "host pipeline workers: no handle to raise one by, waits on it are not boosted");
    }
}

/// The worker a thread waiting for a pipeline raises: the one making it
/// (`maker`, its index plus one, [`Pending::maker`]), unless it is made or
/// past [`BOOSTABLE`].
fn boost_target(maker: u32, made: bool) -> Option<usize> {
    let i = usize::try_from(maker).ok()?.checked_sub(1)?;
    (!made && i < BOOSTABLE).then_some(i)
}

/// Raises a worker (`raise`) and marks it raised (`mark`), under its lock
/// (`lock`), if it is not marked yet and still makes the pipeline the raise
/// is for (`still_making`): whether it raised it. A `raise` that fails
/// (false) leaves it unmarked. Once at most, never retried: the worker
/// clears the mark and sets itself back only under the same lock
/// ([`after_made`], [`set_own_priority`]), so no raise lands unmarked after
/// it set itself back, and none outlasts the pipeline it was for.
///
/// `BOOST_CHECKING` is stored before `still_making` looks, as the worker
/// gives the pipeline up ([`Making`]) before it looks at the mark
/// ([`after_made`]), all sequentially consistent: either the worker sees
/// `!= BOOST_NONE` and waits for the lock to clear it, or `still_making`
/// sees the pipeline given up and the mark returns to `BOOST_NONE` with no
/// raise. Because the lock-free fast path only skips on `BOOST_RAISED`, a
/// stale waiter checking an already-finished pipeline never causes a
/// concurrent live waiter or `boost_on_pop` to skip raising.
fn raise_marked(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    still_making: impl FnOnce() -> bool,
    raise: impl FnOnce() -> bool,
) -> bool {
    if mark.load(Ordering::Acquire) == BOOST_RAISED {
        return false;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return false;
    }
    mark.store(BOOST_CHECKING, Ordering::SeqCst);
    if still_making() && raise() {
        mark.store(BOOST_RAISED, Ordering::SeqCst);
        return true;
    }
    mark.store(BOOST_NONE, Ordering::SeqCst);
    false
}

/// A worker's priority as it knows it (`raised`, [`raised_now`]) after a
/// pipeline: forgotten if a waiter raised it meanwhile (`mark`), so the
/// worker sets it again before its next pipeline. Waiters only raise; only
/// the worker lowers itself. Its lock (`lock`) is taken only when
/// `mark != BOOST_NONE`.
fn after_made<T>(lock: &Mutex<()>, mark: &AtomicU8, raised: Option<T>) -> Option<T> {
    if mark.load(Ordering::SeqCst) == BOOST_NONE {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.swap(BOOST_NONE, Ordering::SeqCst) == BOOST_RAISED { None } else { raised }
}

/// Sets a worker's own priority (`set`) to `want` for its
/// next pipeline, unless it has it already as it knows it (`raised`), or a
/// waiter raised it (`mark`): raised, it stays so until [`after_made`].
/// The priority it knows then. Under its lock (`lock`) only to change it,
/// so no waiter's raise falls between the look at the mark and the change.
fn set_own_priority<T: Copy + PartialEq>(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    raised: Option<T>,
    want: T,
    set: impl FnOnce(T),
) -> Option<T> {
    if raised == Some(want) {
        return raised;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return raised;
    }
    set(want);
    Some(want)
}

/// Raises a worker that just took `p` ([`Queue::pop`]) itself (`raise`), if
/// a draw asked for `p` before ([`ready`] marks the ask before it queues it,
/// under the queue's lock): whether it did ([`raise_marked`]). A thread that
/// waits for `p` and looks at its maker later ([`boost_maker`]) finds it
/// marked and leaves it.
fn boost_on_pop(lock: &Mutex<()>, mark: &AtomicU8, p: &Pending, raise: impl FnOnce() -> bool) -> bool {
    p.asked.load(Ordering::Relaxed) != u64::MAX && raise_marked(lock, mark, || true, raise)
}

/// Raises the worker making `p` (`raise`, given its index), through its
/// lock and mark in `locks` and `marks` ([`raise_marked`]): whether it did.
/// Its maker is looked at again under the lock, so a worker that finished
/// `p` or gave it up to another meanwhile is left as it is.
fn boost_maker_in(p: &Pending, locks: &[Mutex<()>], marks: &[AtomicU8], raise: impl FnOnce(usize) -> bool) -> bool {
    let target = || boost_target(p.maker.load(Ordering::SeqCst), p.made.get().is_some());
    let Some(i) = target() else { return false };
    let (Some(lock), Some(mark)) = (locks.get(i), marks.get(i)) else { return false };
    raise_marked(lock, mark, || target() == Some(i), || raise(i))
}

/// Raises the worker making `p` to normal priority, for a thread that waits
/// for it: a below-normal worker is otherwise preempted by the title's own
/// threads while the title's render thread waits on it (priority
/// inversion). Once per worker until it sets itself back ([`after_made`]);
/// never one that is done with `p` ([`boost_maker_in`]).
fn boost_maker(p: &Pending) {
    let raised = boost_maker_in(p, &PRIORITY_LOCKS, &BOOSTED, |i| {
        let handle = WORKER_HANDLES[i].load(Ordering::Acquire);
        // SAFETY: a handle of ours with the right to set the priority, never closed.
        handle != 0
            && unsafe {
                use windows_sys::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
                SetThreadPriority(handle as windows_sys::Win32::Foundation::HANDLE, THREAD_PRIORITY_NORMAL) != 0
            }
    });
    if raised {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Workers raised by a waiting thread ([`boost_maker`]), since the start.
static BOOSTS: AtomicU64 = AtomicU64::new(0);

/// Gives up a pipeline's maker (`slot`, [`Pending::maker`]) when the worker
/// whose id it holds (`id`, [`worker_id`]) is done with it, however
/// [`Pending::make`] ends. Left to another worker that took it since: one
/// released unasked ([`Pending::release_if_unasked`]) can be asked for,
/// queued and taken again before the worker that released it gets here.
struct Making<'a> {
    slot: &'a AtomicU32,
    id: u32,
}

impl<'a> Making<'a> {
    fn new(slot: &'a AtomicU32, id: u32) -> Self {
        Self { slot, id }
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        // Sequentially consistent, before the worker looks at its mark
        // ([`raise_marked`]).
        let _ = self.slot.compare_exchange(self.id, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Opts this pipeline compile worker thread out of Windows 11 EcoQoS
/// (`THREAD_POWER_THROTTLING_EXECUTION_SPEED`) so background/Alt-Tab pipeline
/// compilation never stalls on efficiency cores.
pub(super) fn opt_out_thread_power_throttling() {
    crate::host::disable_thread_power_throttling();
}

#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

fn avail_memory_headroom() -> Option<(u64, u64)> {
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut mem = MemoryStatusEx {
        dw_length: size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: valid zero-initialized MEMORYSTATUSEX with dw_length == 64.
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0)
        .then_some((mem.ull_avail_page_file, mem.ull_avail_phys))
}

/// During bulk startup/loading pipeline compilation (`holding_input()`), pauses
/// worker threads `worker >= 2` *before* popping queued work whenever available
/// commit charge or physical RAM falls below 2 GiB until both reach 3 GiB.
fn wait_for_commit_headroom(worker: usize) {
    const COMMIT_LOW_BYTES: u64 = 2 << 30;
    const RESUME_BYTES: u64 = 3 << 30;
    const THROTTLED_WORKERS: usize = 2;
    const SAMPLE_STRIDE: u64 = 8;

    static CHECKS: AtomicU64 = AtomicU64::new(0);
    static THROTTLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    if worker < THROTTLED_WORKERS {
        return;
    }
    let already = THROTTLED.load(Ordering::Relaxed);
    if !already && !CHECKS.fetch_add(1, Ordering::Relaxed).is_multiple_of(SAMPLE_STRIDE) {
        return;
    }
    let Some((mut commit, mut phys)) = avail_memory_headroom() else {
        return;
    };
    if !already && commit >= COMMIT_LOW_BYTES && phys >= COMMIT_LOW_BYTES {
        return;
    }
    THROTTLED.store(true, Ordering::Relaxed);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            avail_commit_mb = commit >> 20,
            avail_phys_mb = phys >> 20,
            "host pipeline workers: low Windows memory headroom; throttling bulk compile to 2 workers until memory drains"
        );
    }
    while (commit < RESUME_BYTES || phys < RESUME_BYTES) && bulk_compiling() {
        std::thread::sleep(Duration::from_millis(100));
        match avail_memory_headroom() {
            Some((c, p)) => {
                commit = c;
                phys = p;
            }
            None => break,
        }
    }
    THROTTLED.store(false, Ordering::Relaxed);
}

fn spawn_worker_slot(hold_role: Option<(usize, usize)>) -> bool {
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    let mut builder = std::thread::Builder::new().name(format!("larp-pipelines-{slot}"));
    if let Some(stack) = worker_stack() {
        builder = builder.stack_size(stack);
    }
    let spawned = builder.spawn(move || {
        opt_out_thread_power_throttling();
        super::blobs::waits_for_room();
        WORKER_SLOT.set(slot);
        register_worker(slot);
        // Its lock and mark ([`PRIORITY_LOCKS`], [`BOOSTED`]); a worker past
        // them (a replacement for one the compiler crashed under, [`lost`])
        // has its own, which no waiter raises by.
        let spare = (Mutex::new(()), AtomicU8::new(BOOST_NONE));
        let (lock, mark) = match (PRIORITY_LOCKS.get(slot), BOOSTED.get(slot)) {
            (Some(lock), Some(mark)) => (lock, mark),
            _ => (&spare.0, &spare.1),
        };
        let mut raised: Option<WorkerPriority> = None;
        let mut bg_ecores: Option<bool> = None;
        loop {
            if let Some((i, steady)) = hold_role
                && leaves(i, steady, keep_hold_workers())
            {
                QUEUE.lock().unwrap_or_else(|e| e.into_inner()).done(slot);
                WORKERS.fetch_sub(1, Ordering::Relaxed);
                return;
            }
            if bulk_compiling() {
                wait_for_commit_headroom(worker_ordinal_for(slot, hold_role));
            }
            let asked = Instant::now();
            let Some((p, work_kind)) = next(slot, hold_role) else {
                WORKERS.fetch_sub(1, Ordering::Relaxed);
                return;
            };
            // A draw asked for it before this worker took it: raised from the
            // start, and set back after it ([`after_made`]).
            let boosted_now = boost_on_pop(lock, mark, &p, || set_own_thread_priority(WorkerPriority::Normal));
            if boosted_now {
                BOOSTS.fetch_add(1, Ordering::Relaxed);
            }
            // Tier-2 `ColdBg` always runs at `THREAD_PRIORITY_IDLE` (-15);
            // foreground jobs run at normal during bulk compilation (Hold + Phase 2)
            // unless `LARP_PIPELINE_HOLD_PRIORITY=below`, and below normal during live play.
            // Never overwrites a live waiter boost.
            let bulk = bulk_compiling();
            let want_ecores = !bulk && !boosted_now;
            if bg_ecores != Some(want_ecores) {
                bg_ecores = Some(want_ecores);
                crate::host::background_thread(want_ecores);
            }
            let want = match work_kind {
                WorkKind::ColdBg => WorkerPriority::Idle,
                WorkKind::Queued { .. } => {
                    if raised_now(bulk, raise_in_hold()) {
                        WorkerPriority::Normal
                    } else {
                        WorkerPriority::BelowNormal
                    }
                }
            };
            raised = set_own_priority(lock, mark, raised, want, |prio| {
                set_own_thread_priority(prio);
            });
            let began = Instant::now();
            BUSY.fetch_add(1, Ordering::Relaxed);
            {
                // Cleared however `make` ends: no stale maker for a waiter
                // to raise. If the compiler crashes in here this thread never
                // returns: `lost` accounts for what follows for it. Any Rust
                // panic is caught so the worker stays alive and wakes waiters.
                let _compile = Compile::begin(slot, &p, work_kind, hold_role);
                run_make_guarded(&p, worker_id(slot), || p.make());
            }
            BUSY.fetch_sub(1, Ordering::Relaxed);
            // Raised by a waiter: only the worker sets itself back, at its
            // next pipeline ([`after_made`]).
            raised = after_made(lock, mark, raised);
            let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
            WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
            WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
            finished_work(work_kind);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "host pipeline workers: one not started");
        false
    } else {
        WORKERS.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// Runs `make_fn` for `p` under [`Making`] and `catch_unwind` so a panic
/// inside pipeline creation never kills the worker thread or leaves waiters
/// hung forever waiting for `p.made` / [`DONE`].
fn run_make_guarded(p: &Pending, id: u32, make_fn: impl FnOnce()) -> bool {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _making = Making::new(&p.maker, id);
        make_fn();
    }));
    if let Err(payload) = outcome {
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string panic>");
        tracing::error!(
            pipeline = %p.key,
            panic = msg,
            "host pipeline worker caught panic in make(); marking pipeline absent"
        );
        let _ = p.finish_made(None, 0, false);
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
        return false;
    }
    true
}
/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The most pipelines waiting at once since the start: never reset, unlike
/// [`PEAK`] ([`say_drained`]); said when the hold ends ([`progress`]).
static HOLD_PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            skipped_compiler_crash_list = SKIPPED_BAD.load(Ordering::Relaxed),
            workers_lost_to_compiler_crashes = GUARD_CAUGHT.load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

/// Breakable-glass alpha prepass pixel shader (`cad3ecfdcdcf2a7d`) faults inside
/// `amdxc64` on RX 9000 (RDNA 4) and RX 6000 (RDNA 2, stalling startup precompile
/// on the last 3 pipelines), whereas omitting it can cause black or flickering car
/// glass on RX 7000 (RDNA 3). Only RDNA 3 enables it by default on AMD unless
/// `LARP_AMD_GLASS_PREPASS=1` forces it on.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

static GLASS_SAFE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called for the selected AMD adapter before starting pipeline workers.
pub(crate) fn set_glass_safe_device(device: u32) {
    GLASS_SAFE.store(glass_safe_device(device), Ordering::Relaxed);
}

fn glass_safe_device(device: u32) -> bool {
    // RDNA 3 Radeon RX display IDs from pciutils/pciids (vendor 1002).
    // RDNA 2 (Navi 21-24) faults in amdxc64 on cad3ecfdcdcf2a7d (vodka-rdna #41, #47).
    matches!(
        device,
        0x744C // Navi 31
        | 0x747E // Navi 32
        | 0x73F0 | 0x7480 | 0x7483 | 0x7499 | 0x749F // Navi 33 (0x73F0 = RX 7600M XT)
    )
}

/// Parses `LARP_LEAVE_OUT` hashes (with an optional `0x` prefix) and invalid entries.
fn parse_leave_out(value: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut hashes = Vec::new();
    let mut invalid = Vec::new();
    for raw in value.unwrap_or_default().split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let hash = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token)
            .to_ascii_lowercase();
        if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            if !hashes.contains(&hash) {
                hashes.push(hash);
            }
        } else {
            invalid.push(token.to_owned());
        }
    }
    (hashes, invalid)
}

/// Shader hashes whose pipelines are skipped via `LARP_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("LARP_LEAVE_OUT").ok();
        let (hashes, invalid) = parse_leave_out(value.as_deref());
        if !invalid.is_empty() {
            tracing::warn!(
                invalid = ?invalid,
                valid = hashes.len(),
                "LARP_LEAVE_OUT ignored invalid shader hash entries"
            );
        }
        hashes
    })
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_AMD_GLASS_PREPASS").is_some_and(|v| v == "1")) {
        return false;
    }
    if GLASS_SAFE.load(Ordering::Relaxed) {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    is_amd && shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS))
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some("named in LARP_LEAVE_OUT");
    }
    if amd_glass_left_out(shaders) {
        return Some("AMD amdxc64 breakable-glass prepass crash workaround (LARP_AMD_GLASS_PREPASS=1 keeps it)");
    }
    None
}

/// Compiler crashes and hangs recorded by the runtime guard, one per line
/// (`warm-bad.txt` beside the pipeline blobs). Ported from RedHex's
/// `pipeline/known.rs`, from eikkapine/jaxe amd 09023980: recorded entries
/// use `<key> fp=<fingerprint> ...` so older binaries still see the key in
/// column one while translator updates retry them automatically; bare
/// `<key> ...` lines remain compatible and `#` begins a comment.
pub(crate) const WARM_BAD_FILE: &str = "warm-bad.txt";

/// Pipelines not made for being on the warm-bad list: the driver's compiler
/// crashed on them before.
static SKIPPED_BAD: AtomicU64 = AtomicU64::new(0);
/// Workers the driver's compiler crashed under and `lost` replaced.
static GUARD_CAUGHT: AtomicU64 = AtomicU64::new(0);

/// The keys of the pipelines the driver's compiler crashed or hung on.
/// Loaded on first use; `LARP_WARM_BAD=0` leaves the file unread.
static BAD_KEYS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Whether `warm-bad.txt` is ignored (`LARP_WARM_BAD=0`).
fn warm_bad_disabled() -> bool {
    std::env::var("LARP_WARM_BAD").is_ok_and(|v| v.trim() == "0")
}

/// Whether the host GPU is an AMD card (read-only use of the existing host
/// detector; `host.rs` is untouched by this lane).
fn amd_host() -> bool {
    static AMD: OnceLock<bool> = OnceLock::new();
    *AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()))
}

/// What a warm-bad entry depends on besides the title: the translator with
/// its settings, the crate build, the host vendor and its driver's version.
/// A translator or driver update retries guarded pipelines automatically;
/// bare-key lines apply regardless.
fn warm_fingerprint() -> String {
    let mut h = blake3::Hasher::new();
    for source in larp_shader::sources() {
        h.update(&(source.len() as u64).to_le_bytes());
        h.update(source.as_bytes());
    }
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(&[u8::from(amd_host())]);
    h.update(&driver_version().to_le_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// The host adapter's user-mode driver version (DXGI's
/// `CheckInterfaceSupport`), 0 when it is not told.
fn driver_version() -> i64 {
    static VERSION: OnceLock<i64> = OnceLock::new();
    *VERSION.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::*;
        use windows::core::Interface;
        let Some(host) = crate::host::host() else {
            return 0;
        };
        // SAFETY: plain factory and adapter queries for a live device.
        unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()))
                .and_then(|adapter| adapter.CheckInterfaceSupport(&IDXGIDevice::IID))
                .unwrap_or(0)
        }
    })
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Formats a `warm-bad.txt` entry with the pipeline key in column one (so
/// older binaries still quarantine the key) and a tagged fingerprint so
/// translator updates retry it automatically.
fn format_bad_entry(key: &str, fingerprint: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("{key} fp={fingerprint}")
    } else {
        format!("{key} fp={fingerprint} {reason}")
    }
}

/// Pipeline keys from `warm-bad.txt` that apply to `fingerprint`.
///
/// Blank lines and `#` comments are ignored. Entries tagged with a
/// fingerprint (`<key> fp=<16-hex-fingerprint> ...`, or
/// `<16-hex-fingerprint> <32-hex-key> ...`) apply only when their
/// fingerprint matches `fingerprint`, so a translator update
/// automatically retries them. Legacy or manually added bare-key lines
/// (`<key> ...`) continue to apply regardless of fingerprint.
fn parse_bad_keys(text: &str, fingerprint: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        if let Some(second) = parts.next() {
            if let Some(fp) = second.strip_prefix("fp=")
                && is_hex(fp, 16)
            {
                if fp == fingerprint {
                    keys.insert(first.to_owned());
                }
                continue;
            }
            if is_hex(first, 16) && is_hex(second, 32) {
                if first == fingerprint {
                    keys.insert(second.to_owned());
                }
                continue;
            }
        }
        keys.insert(first.to_owned());
    }
    keys
}

/// A first crash of `key`'s pipeline under `fingerprint`: a comment line, so
/// it leaves nothing out by itself ([`parse_bad_keys`] and older builds skip
/// `#` lines).
fn strike_line(key: &str, fingerprint: &str, shaders: &str) -> String {
    format!("# strike {key} fp={fingerprint} ended the compiler once: {shaders}")
}

/// Whether `listed` holds a strike for `key` under `fingerprint`.
fn has_strike(listed: &str, key: &str, fingerprint: &str) -> bool {
    let tag = format!("fp={fingerprint}");
    listed.lines().any(|line| {
        let mut parts = line.trim_start().strip_prefix("# strike ").into_iter().flat_map(str::split_whitespace);
        parts.next() == Some(key) && parts.next() == Some(tag.as_str())
    })
}

fn bad_keys<R>(f: impl FnOnce(&mut HashSet<String>) -> R) -> R {
    let mut keys = BAD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    let keys = keys.get_or_insert_with(|| {
        if warm_bad_disabled() {
            return Default::default();
        }
        let listed = super::blobs::dir()
            .and_then(|d| std::fs::read_to_string(d.join(WARM_BAD_FILE)).ok())
            .unwrap_or_default();
        if listed.is_empty() {
            return Default::default();
        }
        parse_bad_keys(&listed, &warm_fingerprint())
    });
    f(keys)
}

fn is_bad_key(key: &str) -> bool {
    bad_keys(|keys| keys.contains(key))
}

fn guard_env_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn guard_on_for(env_enabled: bool, seh_guard_active: bool) -> bool {
    env_enabled && !seh_guard_active
}

/// Whether the legacy first-chance VEH compiler guard is active
/// (`LARP_COMPILER_GUARD=0|off|false|no`: not). Always `false` when the narrow
/// C SEH guard (`compiler_guard::active()`) handles AMD compiler faults so
/// first-chance VEH never shadows the C SEH `__except` frame.
fn guard_on() -> bool {
    static ENV_ON: OnceLock<bool> = OnceLock::new();
    let env_on = *ENV_ON.get_or_init(|| {
        guard_env_enabled(std::env::var("LARP_COMPILER_GUARD").ok().as_deref())
    });
    guard_on_for(env_on, super::host::compiler_guard::active())
}

/// Worker threads that can be told apart by the guard, over the run.
const MAX_SLOTS: usize = 128;
/// Per worker slot: its compile crashed (set in the handler), where.
static CRASHED: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];
static FAULT_ADDR: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static FAULT_RIP: [AtomicU64; MAX_SLOTS] = [const { AtomicU64::new(0) }; MAX_SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// The event the handler signals (a Win32 handle).
static CRASH_EVENT: AtomicUsize = AtomicUsize::new(0);
/// What each slot's worker is making (pipeline, its [`WorkKind`] counter family,
/// and its `hold_role` ordinal so a replacement worker preserves its
/// [`InWorldWork`] eligibility). Never locked by the handler.
struct ActiveJob {
    pending: Arc<Pending>,
    kind: WorkKind,
    hold_role: Option<(usize, usize)>,
}

static ACTIVE_JOBS: Mutex<Vec<Option<ActiveJob>>> = Mutex::new(Vec::new());

fn record_active_job(
    slot: usize,
    pending: Arc<Pending>,
    kind: WorkKind,
    hold_role: Option<(usize, usize)>,
) {
    let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if jobs.len() < MAX_SLOTS {
        jobs.resize_with(MAX_SLOTS, || None);
    }
    jobs[slot] = Some(ActiveJob { pending, kind, hold_role });
}

fn take_active_job(slot: usize) -> Option<ActiveJob> {
    let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
    jobs.get_mut(slot).and_then(Option::take)
}

thread_local! {
    /// This worker's slot (`usize::MAX`: none).
    static WORKER_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// Whether this thread is inside the compile of a pipeline.
    static COMPILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A worker's compile of `p`: noted for the guard while it lasts.
struct Compile {
    slot: usize,
}

impl Compile {
    fn begin(
        slot: usize,
        p: &Arc<Pending>,
        kind: WorkKind,
        hold_role: Option<(usize, usize)>,
    ) -> Compile {
        if slot < MAX_SLOTS && guard_on() {
            record_active_job(slot, p.clone(), kind, hold_role);
            COMPILING.set(true);
        }
        Compile { slot }
    }
}

impl Drop for Compile {
    fn drop(&mut self) {
        if COMPILING.replace(false) && self.slot < MAX_SLOTS {
            let mut jobs = ACTIVE_JOBS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(job) = jobs.get_mut(self.slot) {
                *job = None;
            }
        }
    }
}

/// Installs the handler for the driver's compiler crashing (AMD's does on an
/// RX 9070 XT, and not on the same pipelines in every run: an access of the
/// first pages in `amdxc64.dll`, larp #208) and the thread that deals with
/// what it left. The handler does the least there is: it notes where,
/// signals, and leaves the worker asleep for good. No allocation, no lock,
/// no file: the crash may have been under any of them. The watcher puts the
/// pipeline on the list of those left out (`warm-bad.txt`), says it is not
/// made and starts another worker.
fn guard_start() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Threading::CreateEventW;
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !guard_on() {
        return;
    }
    ONCE.call_once(|| {
        // Only AMD's D3D12 compiler is known to crash so (#208): with no
        // `amdxc64.dll` in the process (other vendors, Wine/vkd3d) nothing
        // is caught, and where it is loaded only faults inside it are.
        let Some((base, end)) = amdxc_range() else {
            tracing::info!("the driver's compiler guard is not installed: amdxc64.dll is not loaded (not an AMD D3D12 driver)");
            return;
        };
        AMDXC_BASE.store(base, Ordering::Relaxed);
        AMDXC_END.store(end, Ordering::Release);
        // SAFETY: an unnamed auto-reset event, no security attributes.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("no event for the driver's compiler crashes: they are not caught");
            return;
        }
        CRASH_EVENT.store(event as usize, Ordering::Release);
        let spawned = std::thread::Builder::new().name("larp-pipeline-watch".into()).spawn(watch);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread for the driver's compiler crashes: they are not caught");
            return;
        }
        // SAFETY: a handler that lives as long as the process.
        unsafe {
            AddVectoredExceptionHandler(1, Some(compiler_crashed));
        }
        tracing::info!("the driver's compiler crashing on a worker is caught (LARP_COMPILER_GUARD=0: not)");
    });
}

/// Where `amdxc64.dll` is mapped, `[base, end)`: set once by [`guard_start`]
/// before the handler is added, read by the handler without a lock.
static AMDXC_BASE: AtomicU64 = AtomicU64::new(0);
static AMDXC_END: AtomicU64 = AtomicU64::new(0);

/// The range `amdxc64.dll` is mapped at, if it is loaded.
fn amdxc_range() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::ProcessStatus::{K32GetModuleInformation, MODULEINFO};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let name: Vec<u16> = "amdxc64.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; the module, if found, stays loaded with
    // the device, and the query only fills `info`.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let mut info: MODULEINFO = std::mem::zeroed();
        if K32GetModuleInformation(GetCurrentProcess(), module, &mut info, std::mem::size_of::<MODULEINFO>() as u32) == 0 {
            return None;
        }
        let base = info.lpBaseOfDll as u64;
        Some((base, base + u64::from(info.SizeOfImage)))
    }
}

/// The handler: a worker inside a compile read or wrote one of the first
/// pages, at an instruction of `amdxc64.dll`. See [`guard_start`].
unsafe extern "system" fn compiler_crashed(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH;
    use windows_sys::Win32::System::Threading::{SetEvent, Sleep};
    // SAFETY: the system passes a live record.
    unsafe {
        let record = &*(*info).ExceptionRecord;
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || record.NumberParameters < 2
            || record.ExceptionInformation[1] >= 0x10000
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if !COMPILING.try_with(|c| c.get()).unwrap_or(false) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // Only a fault of AMD's compiler itself: any other code's access
        // violation is left to its own handlers (or to end the run).
        #[cfg(target_arch = "x86_64")]
        {
            let rip = (*(*info).ContextRecord).Rip;
            if rip < AMDXC_BASE.load(Ordering::Relaxed) || rip >= AMDXC_END.load(Ordering::Acquire) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
        }
        let slot = WORKER_SLOT.try_with(|s| s.get()).unwrap_or(usize::MAX);
        if slot >= MAX_SLOTS {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let _ = COMPILING.try_with(|c| c.set(false));
        FAULT_ADDR[slot].store(record.ExceptionInformation[1] as u64, Ordering::Relaxed);
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the system passes a live context.
        FAULT_RIP[slot].store((*(*info).ContextRecord).Rip, Ordering::Relaxed);
        CRASHED[slot].store(true, Ordering::Release);
        let event = CRASH_EVENT.load(Ordering::Acquire);
        if event != 0 {
            // SAFETY: the event lives as long as the process.
            SetEvent(event as windows_sys::Win32::Foundation::HANDLE);
        }
        loop {
            // SAFETY: a plain sleep.
            Sleep(u32::MAX - 1);
        }
    }
}

/// How long pipelines may be in the making with none created by the driver
/// since its compiler crashed before the run is ended ([`watch`]). The
/// longest compiles seen took 14 s.
const STUCK_AFTER_CRASH: Duration = Duration::from_secs(120);

/// The thread that deals with the workers the compiler crashed under.
///
/// A crashed worker sleeps inside the driver, holding whatever the driver
/// held there: if that is a lock of its own, every later creation waits on
/// it for good and the title stands frozen. So after a crash, pipelines
/// in the making with none created or loaded by the driver for
/// [`STUCK_AFTER_CRASH`] end the run as a host failure: the pipeline is on
/// `warm-bad.txt` already, and the next run passes over it.
fn watch() {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let created = || super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed);
    // Since the last crash: when, and the driver's creations then.
    let mut since: Option<(Instant, u64)> = None;
    loop {
        let event = CRASH_EVENT.load(Ordering::Acquire);
        let wait = if since.is_some() { 5_000 } else { INFINITE };
        // SAFETY: the event lives as long as the process.
        unsafe { WaitForSingleObject(event as windows_sys::Win32::Foundation::HANDLE, wait) };
        for slot in 0..MAX_SLOTS {
            if CRASHED[slot].swap(false, Ordering::AcqRel) {
                lost(slot);
                since = Some((Instant::now(), created()));
            }
        }
        if let Some((at, then)) = since {
            // Disarmed only by the driver creating or loading a pipeline
            // again: `lost` already took the crashed worker out of the busy
            // count, so nothing in the making right after a crash says
            // nothing about the driver's state. While nothing is in the
            // making the clock restarts, so a later compile that never
            // returns (the crash left a driver lock held) still ends the run.
            if created() != then {
                since = None;
            } else if making_now() == 0 {
                since = Some((Instant::now(), then));
            } else if at.elapsed() >= STUCK_AFTER_CRASH {
                crate::host::fail(format_args!(
                    "pipelines: none created in {} s since the driver's compiler crashed, with {} in the making: \
                     the driver is stuck where the crash left it. The pipeline it crashed on is in warm-bad.txt, \
                     and the next run passes over it (larp #208; LARP_COMPILER_GUARD=0: not caught)",
                    STUCK_AFTER_CRASH.as_secs(),
                    making_now()
                ));
            }
        }
    }
}

/// The worker at `slot` is gone with the pipeline it was making.
fn lost(slot: usize) {
    let job = take_active_job(slot);
    // Always release this worker's in-flight shader conflict entries from the
    // queue (acquired when it popped its job), even if it faulted before
    // recording `ACTIVE_JOBS`, so sibling workers are never stuck avoiding a
    // crashed worker's shaders for the rest of the run.
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).done(slot);
    let Some(ActiveJob { pending: p, kind: work_kind, hold_role }) = job else {
        return;
    };
    GUARD_CAUGHT.fetch_add(1, Ordering::Relaxed);
    tracing::error!(
        key = p.key,
        shaders = ?p.shaders,
        rip = format_args!("{:#x}", FAULT_RIP[slot].load(Ordering::Relaxed)),
        address = format_args!("{:#x}", FAULT_ADDR[slot].load(Ordering::Relaxed)),
        "the driver's compiler crashed making a pipeline: it is left out, the worker is replaced (larp #208; LARP_COMPILER_GUARD=0: not caught)"
    );
    // Left out for the rest of this run either way.
    let known = bad_keys(|keys| !keys.insert(p.key.clone()));
    if !known
        && let Some(dir) = super::blobs::dir()
    {
        use std::io::Write;
        let path = dir.join(WARM_BAD_FILE);
        let fingerprint = warm_fingerprint();
        // These crashes depend on load and do not hit the same pipelines
        // every run, and a lasting pipeline left out stays broken in every
        // later run: the first crash is only a strike (a comment, which no
        // reader of the file takes as an entry); a second crash of the same
        // pipeline under the same fingerprint, in a later run, lists it.
        let listed = std::fs::read_to_string(&path).unwrap_or_default();
        let line = if has_strike(&listed, &p.key, &fingerprint) {
            format_bad_entry(&p.key, &fingerprint, &format!("ended the compiler in two runs: {:?}", p.shaders))
        } else {
            strike_line(&p.key, &fingerprint, &format!("{:?}", p.shaders))
        };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{line}");
        }
    }
    let _ = p.finish_made(None, 0, false);
    notify_done();
    // The crashed worker never comes back from its compile: drop its busy
    // and worker counts before replacing it, and count its queue slot done.
    BUSY.fetch_sub(1, Ordering::Relaxed);
    WORKERS.fetch_sub(1, Ordering::Relaxed);
    finished_work(work_kind);
    // Each crashed worker stays parked with what the driver allocated for
    // its compile (hundreds of MB), so replacements are bounded: past that
    // the run ends, saying so, rather than growing past the worker cap.
    let caught = GUARD_CAUGHT.load(Ordering::Relaxed);
    if caught > MAX_GUARD_REPLACEMENTS {
        crate::host::fail(format_args!(
            "pipelines: the driver's compiler crashed {caught} times in this run; each crash is noted in warm-bad.txt \
             and a pipeline that crashes it in two runs is left out from then on (larp #208; LARP_COMPILER_GUARD=0: \
             not caught)"
        ));
    } else if !spawn_worker_slot(hold_role) {
        tracing::warn!("no worker to take the place of the one the compiler crashed under");
    }
}

/// Workers [`lost`] replaces in one run before the run is ended.
const MAX_GUARD_REPLACEMENTS: u64 = 4;

/// `LARP_PRELOAD=1` (off unless set): the run only makes the pipelines the
/// list of earlier runs names, then leaves before any input, once the
/// list and the blobs are on disk; the next start finds them all and its
/// hold at the menu is short. `LARP_PRELOAD_FLUSH_S` (default 120): how long
/// it waits at most for the blob writer before leaving.
fn preload_done(made: u64) {
    super::blobs::save_created();
    // The blobs are written by their own thread: until it has none left.
    let limit = Duration::from_secs(flush_limit_s(std::env::var("LARP_PRELOAD_FLUSH_S").ok().as_deref()));
    let began = Instant::now();
    while !flushed(super::blobs::queued_writes(), began.elapsed(), limit) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let not_written = super::blobs::queued_writes();
    tracing::info!(made, blobs_not_written = not_written, "pipelines: preload done, leaving");
    std::process::exit(0);
}

const PRELOAD_FLUSH_S: u64 = 120;

/// Whether `LARP_PRELOAD`'s value asks for a preload run, which leaves
/// before any input: only `1` (or `on`, `true`, `yes`), case and
/// surrounding whitespace ignored. Anything else, empty and `0 ` (cmd
/// keeps the space in `set LARP_PRELOAD=0 && ...`) among them, is a
/// normal run.
fn preload_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// `LARP_PRELOAD_FLUSH_S`'s value in seconds, [`PRELOAD_FLUSH_S`] when unset or not a number.
fn flush_limit_s(value: Option<&str>) -> u64 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(PRELOAD_FLUSH_S)
}

/// Whether a preload run leaves: the blob writer has none queued (and had
/// a moment to be handed the last), or `limit` has passed. With a fixed
/// wait of 10 s a run of 12 workers left 5,722 of 74,632 blobs unwritten.
fn flushed(queued: u64, waited: Duration, limit: Duration) -> bool {
    waited >= limit || (queued == 0 && waited >= Duration::from_secs(1).min(limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_guard_is_sampled_with_every_retention_setting_off() {
        assert!(commit_sample_wanted(false, false, true));
        assert!(!commit_sample_wanted(false, false, false));
        assert!(commit_sample_wanted(true, false, false));
        assert!(commit_sample_wanted(false, true, false));
    }

    #[test]
    fn the_page_file_query_runs_once_per_interval_however_often_it_is_asked() {
        let cell = Mutex::new(None);
        let reads = std::cell::Cell::new(0u32);
        let read = || {
            reads.set(reads.get() + 1);
            u64::from(reads.get()) << 30
        };
        let start = Instant::now();
        let every = Duration::from_secs(30);
        // 1,000 stride checks inside one interval: one query.
        for k in 0..1000u64 {
            assert_eq!(
                cached(&cell, start + Duration::from_millis(k * 20), every, read),
                1 << 30
            );
        }
        assert_eq!(reads.get(), 1);
        // Due again at the interval: read once more, then kept.
        assert_eq!(cached(&cell, start + every, every, read), 2 << 30);
        assert_eq!(
            cached(&cell, start + every + Duration::from_secs(1), every, read),
            2 << 30
        );
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn the_world_load_marks_at_most_its_cap_and_none_when_commit_is_low() {
        assert!(world_load_may_mark(0, false));
        assert!(world_load_may_mark(WORLD_LOAD_MAX - 1, false));
        assert!(!world_load_may_mark(WORLD_LOAD_MAX, false));
        assert!(!world_load_may_mark(0, true));

        // Commit guard is polled on stride boundaries ONLY while below cap (`#6845`).
        assert!(world_load_reads_commit(0, WORLD_LOAD_MAX));
        assert!(!world_load_reads_commit(1, WORLD_LOAD_MAX));
        assert!(world_load_reads_commit(DRAWN_COMMIT_CHECK_STRIDE, WORLD_LOAD_MAX));
        assert!(world_load_reads_commit(WORLD_LOAD_MAX - DRAWN_COMMIT_CHECK_STRIDE, WORLD_LOAD_MAX));
        assert!(!world_load_reads_commit(WORLD_LOAD_MAX - 1, WORLD_LOAD_MAX));
        assert!(!world_load_reads_commit(WORLD_LOAD_MAX, WORLD_LOAD_MAX));
        assert!(!world_load_reads_commit(WORLD_LOAD_MAX + DRAWN_COMMIT_CHECK_STRIDE, WORLD_LOAD_MAX));
    }

    #[test]
    fn a_warmed_pipeline_is_queued_again_only_for_the_world_load() {
        assert!(!queue_skips_warmed(false, false));
        assert!(!queue_skips_warmed(false, true));
        assert!(queue_skips_warmed(true, false));
        assert!(!queue_skips_warmed(true, true));
    }

    #[test]
    fn world_load_window_needs_the_detour_and_closes() {
        let ended = 10_000;
        // Open: detour placed, hold over, phases not built, within the window.
        assert!(in_world_load(true, false, false, ended, ended + 5_000));
        // No detour (no hook for this build, or not placed): never opens.
        assert!(!in_world_load(false, false, false, ended, ended + 5_000));
        // Still at the menu's hold, or the hold never ended.
        assert!(!in_world_load(true, true, false, ended, ended + 5_000));
        assert!(!in_world_load(true, false, false, 0, 5_000));
        // The render phases are built: closed.
        assert!(!in_world_load(true, false, true, ended, ended + 5_000));
        // Past the time limit: closed.
        assert!(in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS - 1));
        assert!(!in_world_load(true, false, false, ended, ended + WORLD_LOAD_WINDOW_MS));
    }

    #[test]
    fn keep_world_load_is_off_unless_one() {
        assert!(!parse_keep_world_load(None));
        assert!(parse_keep_world_load(Some("1")));
        assert!(parse_keep_world_load(Some(" 1 ")));
        assert!(!parse_keep_world_load(Some("")));
        assert!(!parse_keep_world_load(Some("junk")));
        assert!(!parse_keep_world_load(Some("0")));
        assert!(!parse_keep_world_load(Some(" 0 ")));
    }

    #[test]
    fn commit_headroom_saturates_at_zero() {
        let commit = SystemCommit {
            used: 60 << 30,
            limit: 64 << 30,
            ceiling: 64 << 30,
        };
        assert_eq!(commit.headroom(), 4 << 30);
        let over_limit = SystemCommit { used: 65 << 30, ..commit };
        assert_eq!(over_limit.headroom(), 0);
    }

    #[test]
    fn headroom_counts_what_the_page_file_can_still_grow() {
        const GIB: u64 = 1 << 30;
        // #2446: 32 GB RAM, page file 8 GB now of 24 GB at most, 37.4 of 40.1 GB committed.
        let pf = PageFile {
            size: 8 * GIB,
            most: 24 * GIB,
            volume_free: 500 * GIB,
        };
        let growable = growth_of(&[(pf, 'C')]);
        assert_eq!(growable, 16 * GIB);
        let commit = SystemCommit {
            used: 37_387 << 20,
            limit: 40_084 << 20,
            ceiling: (40_084 << 20) + growable,
        };
        assert!(commit.headroom() > 18 * GIB);
        assert!(!drawn_commit_headroom_low(commit.headroom()));
        assert_eq!(commit.growable(), 16 * GIB);

        // A fixed page file (maximum = size) adds nothing; a full volume caps the growth.
        assert_eq!(
            growth_of(&[(
                PageFile {
                    most: 8 * GIB,
                    ..pf
                },
                'C'
            )]),
            0
        );
        assert_eq!(
            growth_of(&[(
                PageFile {
                    volume_free: 3 * GIB,
                    ..pf
                },
                'C'
            )]),
            3 * GIB
        );
        // Two files on one volume share its free space; another volume adds its own.
        let d = PageFile {
            size: GIB,
            most: 5 * GIB,
            volume_free: 2 * GIB,
        };
        assert_eq!(
            growth_of(&[
                (
                    PageFile {
                        volume_free: 10 * GIB,
                        ..pf
                    },
                    'C'
                ),
                (d, 'C')
            ]),
            10 * GIB
        );
        assert_eq!(growth_of(&[(pf, 'C'), (d, 'D')]), 18 * GIB);
        // Nothing read: nothing added.
        assert_eq!(growth_of(&[]), 0);
    }

    #[test]
    fn page_file_names_give_their_drive() {
        assert_eq!(page_file_volume("\\??\\C:\\pagefile.sys"), Some('C'));
        assert_eq!(page_file_volume("d:\\pagefile.sys"), Some('D'));
        assert_eq!(
            page_file_volume("\\Device\\HarddiskVolume3\\pagefile.sys"),
            None
        );
        assert_eq!(page_file_volume(""), None);
    }

    #[test]
    fn a_page_file_grown_after_the_reading_is_not_counted_twice() {
        const GIB: u64 = 1 << 30;
        // Read: limit 40 GiB, the page file can grow 16 GiB more.
        let ceiling = 40 * GIB + 16 * GIB;
        // Windows then grows the file by 4 GiB: a fresh limit of 44 GiB,
        // 50 GiB in use. The kept ceiling still holds: 6 GiB left, not 10.
        let grown = SystemCommit {
            used: 50 * GIB,
            limit: 44 * GIB,
            ceiling,
        };
        assert_eq!(grown.headroom(), 6 * GIB);
        assert_eq!(grown.growable(), 12 * GIB);
        // A limit past the kept ceiling (a page file made larger since)
        // counts as it is.
        let raised = SystemCommit {
            used: 50 * GIB,
            limit: 60 * GIB,
            ceiling,
        };
        assert_eq!(raised.headroom(), 10 * GIB);
        assert_eq!(raised.growable(), 0);
    }

    #[test]
    fn the_page_file_list_is_walked_only_over_whole_entries() {
        // Entries of 48 bytes; `next` gives each entry's offset to the next.
        let chain = |nexts: &'static [(usize, u32)]| {
            move |at: usize| nexts.iter().find(|n| n.0 == at).map_or(0, |n| n.1)
        };
        // Nothing written.
        assert_eq!(entry_offsets(0, 48, chain(&[])), Vec::<usize>::new());
        // Less than one entry.
        assert_eq!(entry_offsets(40, 48, chain(&[])), Vec::<usize>::new());
        // One entry, the last.
        assert_eq!(entry_offsets(48, 48, chain(&[(0, 0)])), vec![0]);
        // Three chained.
        assert_eq!(entry_offsets(160, 48, chain(&[(0, 56), (56, 56), (112, 0)])), vec![0, 56, 112]);
        // The second entry is cut off by the end of what was written.
        assert_eq!(entry_offsets(80, 48, chain(&[(0, 56)])), vec![0]);
        // An offset that does not move past its entry (a loop, an overlap).
        assert_eq!(entry_offsets(200, 48, chain(&[(0, 8)])), vec![0]);
        // An offset far past the end.
        assert_eq!(entry_offsets(100, 48, chain(&[(0, u32::MAX)])), vec![0]);
    }

    #[test]
    fn the_page_file_query_reads_on_this_machine() {
        // Whatever the setup, the query answers without fault; a system with
        // a page file below its maximum reports some growth.
        let _ = page_file_growth();
    }

    #[test]
    fn only_disk_warmed_unasked_pipelines_become_eligible_for_recreation() {
        let base = Arc::new(Pending::new(Vec::new(), None));
        let quad = Pending::quad_of(&base);
        for pipeline in [&*base, &quad] {
            pipeline.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(true));
            assert!(!pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(0, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(false));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(u64::MAX, Ordering::Relaxed);
            assert!(pipeline.release_if_unasked(false));
            assert!(pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
    }

    #[test]
    fn preload_runs_only_when_asked_for() {
        assert!(!preload_asked(None));
        // `set LARP_PRELOAD=0 && larp ...` in cmd keeps the space before `&&`.
        for off in ["0", "0 ", " 0", "", " ", "off", "OFF", "false", "no"] {
            assert!(!preload_asked(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "True", "yes"] {
            assert!(preload_asked(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn flush_limit_reads_a_padded_number() {
        assert_eq!(flush_limit_s(None), PRELOAD_FLUSH_S);
        assert_eq!(flush_limit_s(Some("30")), 30);
        assert_eq!(flush_limit_s(Some("30 ")), 30);
        assert_eq!(flush_limit_s(Some("soon")), PRELOAD_FLUSH_S);
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn parse_quad_prewarm_is_on_only_for_one() {
        assert!(!parse_quad_prewarm(None));
        assert!(!parse_quad_prewarm(Some("")));
        assert!(!parse_quad_prewarm(Some("0")));
        assert!(!parse_quad_prewarm(Some("true")));
        assert!(!parse_quad_prewarm(Some("11")));
        assert!(parse_quad_prewarm(Some("1")));
        assert!(parse_quad_prewarm(Some(" 1 ")));
    }

    #[test]
    fn default_workers_are_capped_by_memory_and_never_exceed_the_processors_share() {
        // 12 threads: 9 by the processors, 8 with 32 GiB (reported as 31).
        assert_eq!(default_workers_for(12, Some(31)), 9);
        assert_eq!(default_workers_for(12, Some(32)), 9);
        assert_eq!(default_workers_for(24, Some(31)), 12);
        assert_eq!(default_workers_for(12, Some(15)), 4);
        assert_eq!(default_workers_for(12, Some(23)), 6);
        assert_eq!(default_workers_for(12, Some(63)), 9);
        assert_eq!(default_workers_for(12, None), 8);
        // A large PC keeps what it had without the cap.
        assert_eq!(default_workers_for(32, Some(63)), 16);
        assert_eq!(default_workers_for(32, Some(127)), 24);
        assert_eq!(default_workers_for(64, Some(255)), 24);
        // Never fewer than 2, and memory never raises the count.
        assert_eq!(default_workers_for(1, Some(7)), 2);
        assert_eq!(default_workers_for(4, Some(127)), 3);
    }

    pub(super) fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            cull: false,
            container: Default::default(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            mesh_depth: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    fn drained(queue: &mut Queue) -> Vec<String> {
        std::iter::from_fn(|| queue.pop(0)).map(|(p, _)| p.shaders[0].hash.clone()).collect()
    }

    #[test]
    fn queue_makes_asked_first_then_compute_then_essential_then_cold_graphics() {
        let mut queue = Queue::new();
        let [cold, ess, c1, v2, c2] = [
            pending("vertex", "cold"),
            pending("vertex", "ess"),
            pending("compute", "c1"),
            pending("vertex", "v2"),
            pending("compute", "c2"),
        ];
        assert_eq!(queue.push(&cold, QUEUED, false), Some((true, false)));
        assert_eq!(queue.push(&ess, QUEUED, true), Some((true, true)));
        assert_eq!(queue.push(&c1, QUEUED, true), Some((true, true)));
        assert_eq!(queue.push(&v2, QUEUED, false), Some((true, false)));
        assert_eq!(queue.push(&c2, QUEUED, true), Some((true, true)));
        // Queued again at same level changes nothing; asked for, it goes ahead of all.
        assert_eq!(queue.push(&cold, QUEUED, false), None);
        assert_eq!(queue.push(&v2, REQUESTED, true), Some((false, true)));
        assert_eq!(drained(&mut queue), ["v2", "c1", "c2", "ess", "cold"]);
        assert_eq!(cold.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(queue.compiling_counts.is_empty() || !queue.worker_compiling.is_empty());
        queue.done(0);
        assert!(queue.compiling_counts.is_empty());
        assert!(queue.worker_compiling.is_empty());
    }

    fn shader(stage: &'static str, name: &str) -> Arc<Shader> {
        Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            cull: false,
            container: Default::default(),
            translated: OnceLock::new(),
            unreplaced: OnceLock::new(),
            quad: OnceLock::new(),
            mesh_depth: OnceLock::new(),
        })
    }

    /// What worker `worker` pops, by its shaders' names.
    fn took(queue: &mut Queue, worker: usize) -> String {
        let (p, _) = queue.pop(worker).expect("a pipeline queued");
        p.shaders.iter().map(|s| s.hash.as_str()).collect::<Vec<_>>().join("+")
    }

    #[test]
    fn graphics_lane_passes_over_a_shader_another_worker_compiles_first() {
        let [m1, m2, m3, m4] = ["m1", "m2", "m3", "m4"].map(|n| shader("mesh", n));
        let [pa, pb, pc, pd, pe, pf, pg] = ["pa", "pb", "pc", "pd", "pe", "pf", "pg"].map(|n| shader("pixel", n));
        let of = |m: &Arc<Shader>, p: &Arc<Shader>| Arc::new(Pending::new(vec![m.clone(), p.clone()], None));
        let mut queue = Queue::new();
        let [a1, a2, b1, c1] = [of(&m1, &pa), of(&m1, &pb), of(&m2, &pc), of(&m3, &pd)];
        for p in [&a1, &a2, &b1, &c1] {
            queue.push(p, QUEUED, true);
        }
        assert_eq!(took(&mut queue, 0), "m1+pa");
        // m1 is being compiled by worker 0: a2 waits, not compiled twice.
        assert_eq!(took(&mut queue, 1), "m2+pc");
        // One asked for by a draw goes first all the same.
        let asked = of(&m1, &pe);
        queue.push(&asked, REQUESTED, true);
        assert_eq!(took(&mut queue, 2), "m1+pe");
        // Worker 0 made a1: m1 is compiled, a2 is next again, in order.
        assert_eq!(took(&mut queue, 0), "m1+pb");
        assert_eq!(took(&mut queue, 1), "m3+pd");
        // With none to pass to, the front one is made anyway.
        let [e1, e2] = [of(&m4, &pf), of(&m4, &pg)];
        queue.push(&e1, QUEUED, true);
        queue.push(&e2, QUEUED, true);
        assert_eq!(took(&mut queue, 0), "m4+pf");
        assert_eq!(took(&mut queue, 1), "m4+pg");
        assert!(queue.pop(2).is_none());
        queue.done(0);
        queue.done(1);
        assert!(queue.compiling_counts.is_empty());
        // A quad mask variant shares its base's mesh program, not its pixel one.
        let quad = Pending::quad_of(&a1);
        let [base, variant] = [a1.stage_keys().collect::<Vec<_>>(), quad.stage_keys().collect::<Vec<_>>()];
        assert_eq!(base[0], variant[0]);
        assert_ne!(base[1], variant[1]);
    }

    #[test]
    fn queue_passes_over_one_a_title_thread_claimed() {
        let mut queue = Queue::new();
        let [a, b] = [pending("compute", "a"), pending("compute", "b")];
        queue.push(&a, QUEUED, true);
        queue.push(&b, QUEUED, true);
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue), ["b"]);
    }

    #[test]
    fn hold_priority_switch_parses() {
        assert!(parse_raise_in_hold(Some("normal")));
        assert!(parse_raise_in_hold(Some(" 1 ")));
        assert!(!parse_raise_in_hold(Some("Below")));
        assert!(!parse_raise_in_hold(Some(" 0 ")));
        // Default is normal during bulk compile (Hold + Phase 2), dropping back
        // to below normal during live play; `below` opts out.
        assert!(parse_raise_in_hold(None));
        assert!(parse_raise_in_hold(Some("")));
        assert!(parse_raise_in_hold(Some("other")));
        assert!(raised_now(true, parse_raise_in_hold(None)));
        assert!(!raised_now(false, parse_raise_in_hold(None)));
    }

    #[test]
    fn smart_prewarm_mode_bundled_early_pipelines_and_phase2_hold_workers() {
        assert_eq!(parse_prewarm_mode(None, false, false), PrewarmMode::Smart);
        assert_eq!(parse_prewarm_mode(Some(""), false, false), PrewarmMode::Smart);
        assert_eq!(parse_prewarm_mode(Some("smart"), false, false), PrewarmMode::Smart);
        assert_eq!(parse_prewarm_mode(Some("full"), false, false), PrewarmMode::Full);
        assert_eq!(parse_prewarm_mode(Some("ALL"), false, false), PrewarmMode::Full);
        // `keep_graphics_pipelines = on` defaults to `Full` unless `LARP_PREWARM_MODE=smart` explicitly overrides.
        assert_eq!(parse_prewarm_mode(None, false, true), PrewarmMode::Full);
        assert_eq!(parse_prewarm_mode(Some(""), false, true), PrewarmMode::Full);
        assert_eq!(parse_prewarm_mode(Some("smart"), false, true), PrewarmMode::Smart);
        // `LARP_PRELOAD=1` always forces `Full`.
        assert_eq!(parse_prewarm_mode(Some("smart"), true, false), PrewarmMode::Full);
        assert_eq!(parse_prewarm_mode(None, true, false), PrewarmMode::Full);
        assert_eq!(parse_prewarm_mode(Some("smart"), true, true), PrewarmMode::Full);

        // Bundled early pipeline list parses ~1,970 valid 32-hex blake3 keys.
        let early = parse_key_list(BUNDLED_EARLY_PIPELINES);
        assert!(early.len() >= 1900, "expected ~1970 bundled early keys, got {}", early.len());
        let sample = early.iter().next().unwrap();
        assert!(early_pipeline(sample));
        assert!(!early_pipeline("00000000000000000000000000000000"));

        // Extra hold workers stay alive during menu hold AND through Phase 2,
        // exiting only when both hold and Phase 2 are done (or phases unhooked).
        assert!(keep_hold_workers_state(true, false, false));
        assert!(keep_hold_workers_state(true, true, false));
        assert!(keep_hold_workers_state(false, true, false));
        assert!(!keep_hold_workers_state(false, true, true));
        assert!(!keep_hold_workers_state(false, false, false));

        // Essential token bijection across push/upgrade/pop.
        let mut queue = Queue::new();
        let cold = pending("vertex", "cold_upgrade");
        assert_eq!(queue.push(&cold, QUEUED, false), Some((true, false)));
        assert!(!cold.essential_queued.load(Ordering::Relaxed));
        // Upgrading queued cold -> essential sets essential_queued once.
        assert_eq!(queue.push(&cold, QUEUED, true), Some((false, true)));
        assert!(cold.essential_queued.load(Ordering::Relaxed));
        // Promoting to REQUESTED does not double-count essential_queued.
        assert_eq!(queue.push(&cold, REQUESTED, true), Some((false, false)));
        let (popped, token) = queue.pop(0).unwrap();
        assert!(Arc::ptr_eq(&popped, &cold));
        assert!(token);
        assert!(!cold.essential_queued.load(Ordering::Relaxed));
    }

    /// Simulates a compiler-crashed worker slot: clearing it via `Queue::done(slot)`
    /// (as `lost(slot)` does) must empty `compiling_counts` and `worker_compiling`
    /// so sibling workers are never stuck avoiding the crashed worker's shaders.
    #[test]
    fn lost_worker_slot_releases_compiling_shader_conflicts() {
        let mut queue = Queue::new();
        let shared = shader("pixel", "crashed-shader");
        let other = shader("pixel", "other-shader");
        let p1 = Arc::new(Pending::new(vec![Arc::clone(&shared)], None));
        let p2 = Arc::new(Pending::new(vec![Arc::clone(&shared)], None));
        let p3 = Arc::new(Pending::new(vec![Arc::clone(&other)], None));
        queue.push(&p1, QUEUED, true);
        queue.push(&p2, QUEUED, true);
        queue.push(&p3, QUEUED, true);

        // Worker 1 pops `p1` and registers `shared` as actively compiling.
        let (taken1, _) = queue.pop(1).unwrap();
        assert!(Arc::ptr_eq(&taken1, &p1));
        assert_eq!(queue.compiling_counts.len(), 1);
        assert!(queue.worker_compiling.contains_key(&1));

        // While worker 1 is busy, worker 2 skips conflicting `p2` and takes `p3`.
        let (taken2, _) = queue.pop(2).unwrap();
        assert!(Arc::ptr_eq(&taken2, &p3));

        // Worker 1 crashes (`lost(1)` calls `queue.done(1)`), worker 2 finishes (`done(2)`).
        queue.done(1);
        assert!(!queue.worker_compiling.contains_key(&1));
        assert_eq!(queue.compiling_counts.len(), 1);
        queue.done(2);
        assert!(queue.compiling_counts.is_empty(), "compiling_counts leaked after lost worker");
        assert!(queue.worker_compiling.is_empty(), "worker_compiling leaked after lost worker");

        // Remaining `p2` pops cleanly on another worker.
        let (taken3, _) = queue.pop(3).unwrap();
        assert!(Arc::ptr_eq(&taken3, &p2));
        queue.done(3);
        assert!(queue.compiling_counts.is_empty());
        assert!(queue.worker_compiling.is_empty());
    }

    #[test]
    fn the_hold_has_a_worker_for_each_processor_within_the_memory_and_the_extra_leave_after() {
        assert_eq!(hold_workers_for(12, Some(31)), 12);
        assert_eq!(hold_workers_for(12, Some(15)), 4);
        assert_eq!(hold_workers_for(12, Some(23)), 6);
        assert_eq!(hold_workers_for(16, Some(31)), 12);
        assert_eq!(hold_workers_for(32, Some(63)), 16);
        assert_eq!(hold_workers_for(64, Some(255)), 24);
        assert_eq!(hold_workers_for(1, None), 2);
        for (logical, ram) in [(1, None), (4, Some(7)), (12, Some(31)), (32, Some(127)), (128, Some(15))] {
            assert!(hold_workers_for(logical, ram) >= default_workers_for(logical, ram), "{logical} {ram:?}");
        }
        // Workers 0..9 stay; 9..12 leave once the hold is over, not before.
        assert!(!leaves(8, 9, false));
        assert!(!leaves(9, 9, true));
        assert!(leaves(9, 9, false));
        assert!(leaves(11, 9, false));
    }

    #[test]
    fn a_preload_run_leaves_when_the_writer_has_none_queued_or_at_its_limit() {
        let s = Duration::from_secs;
        assert!(!flushed(5, s(0), s(120)));
        assert!(!flushed(5, s(119), s(120)));
        assert!(flushed(5, s(120), s(120)));
        // Not in its first second: the last blobs may not be queued yet.
        assert!(!flushed(0, Duration::from_millis(500), s(120)));
        assert!(flushed(0, s(1), s(120)));
        assert!(flushed(0, s(0), s(0)));
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn workers_are_raised_only_while_the_title_is_held_and_only_if_asked() {
        assert!(raised_now(true, true));
        assert!(!raised_now(false, true));
        assert!(!raised_now(true, false));
        assert!(!raised_now(false, false));
    }

    #[test]
    fn guarded_pipeline_completions_sample_even_with_interleaved_demand_and_honor_a_pause() {
        let builds = AtomicU64::new(0);
        let low = AtomicBool::new(false);
        // Guarded builds take the odd slots, ordinary draws all even slots.
        // The last guarded completion samples low headroom before retaining its PSO.
        for i in 1..=DRAWN_COMMIT_CHECK_STRIDE {
            let keep = retain_built_graphics(true, &builds, &low, || low.store(true, Ordering::Relaxed));
            assert_eq!(keep, i < DRAWN_COMMIT_CHECK_STRIDE);
            assert!(!retain_built_graphics(false, &builds, &low, || panic!("ordinary draw sampled")));
        }
        assert_eq!(builds.load(Ordering::Relaxed), DRAWN_COMMIT_CHECK_STRIDE);

        // A second speculative build already in flight sees the pause at completion.
        let keep = retain_built_graphics(true, &builds, &low, || panic!("already paused"));
        let unasked = pending("pixel", "background");
        assert!(unasked.release_if_unasked(keep));
        let demanded = pending("pixel", "a draw asked during the build");
        demanded.asked.store(1, Ordering::Relaxed);
        assert!(!demanded.release_if_unasked(keep));
    }

    #[test]
    fn drawn_pipeline_residency_defaults_on_with_opt_out_and_commit_guard() {
        assert!(parse_keep_drawn_pipelines(None));
        assert!(parse_keep_drawn_pipelines(Some("")));
        assert!(parse_keep_drawn_pipelines(Some("1")));
        assert!(parse_keep_drawn_pipelines(Some("on")));
        assert!(!parse_keep_drawn_pipelines(Some("0")));
        assert!(!parse_keep_drawn_pipelines(Some("off")));
        assert!(!parse_keep_drawn_pipelines(Some("FALSE")));
        assert!(!parse_keep_drawn_pipelines(Some(" no ")));

        assert!(drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1));
        assert!(!drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES));
        assert!(!drawn_commit_headroom_low(16 << 30));
    }

    #[test]
    fn the_commit_pause_ends_once_headroom_is_back_above_the_band() {
        const GIB: u64 = 1 << 30;
        // Running: pauses below 4 GiB only.
        assert!(!drawn_commit_paused(false, 5 * GIB));
        assert!(!drawn_commit_paused(false, 4 * GIB));
        assert!(drawn_commit_paused(false, 4 * GIB - 1));
        // Paused: stays paused inside the band, resumes from 6 GiB.
        assert!(drawn_commit_paused(true, 2 * GIB));
        assert!(drawn_commit_paused(true, 5 * GIB));
        assert!(drawn_commit_paused(true, 6 * GIB - 1));
        assert!(!drawn_commit_paused(true, 6 * GIB));
        assert!(!drawn_commit_paused(true, 16 * GIB));

        // #2446's run: one sample at 2.6 GiB, then the page file grows.
        let mut paused = false;
        let mut seen = Vec::new();
        for headroom_mib in [9000u64, 2696, 3500, 5000, 7000, 7500, 4500, 3000] {
            paused = drawn_commit_paused(paused, headroom_mib << 20);
            seen.push(paused);
        }
        assert_eq!(seen, [false, true, true, true, false, false, false, true]);
    }

    #[test]
    fn warm_bad_list_expires_with_fingerprint_and_skips_comments() {
        let k_stale = "a".repeat(32);
        let k_warm = "b".repeat(32);
        let k_no_reason = "c".repeat(32);
        let k_tab = "d".repeat(32);
        let k_fp_first = "e".repeat(32);
        let k_legacy = "f".repeat(32);
        let k_bare = "1".repeat(32);
        let k_bad_tag = "2".repeat(32);

        let warm_line = format_bad_entry(&k_warm, "8899aabbccddeeff", "hung for 180 s");
        assert_eq!(warm_line.split(' ').next(), Some(k_warm.as_str()));
        let stale_line = format_bad_entry(&k_stale, "0011223344556677", "exit code: 0xc0000005");
        let no_reason_line = format_bad_entry(&k_no_reason, "8899aabbccddeeff", "");
        assert_eq!(no_reason_line, format!("{k_no_reason} fp=8899aabbccddeeff"));

        let text = format!(
            "\n   \n# comment\n   # indented comment\n\
             {stale_line}\n\
             {warm_line}\n\
             {no_reason_line}\n\
             \t{k_tab}\tfp=8899aabbccddeeff\tended the compiler\n\
             8899aabbccddeeff {k_fp_first} legacy fp-first\n\
             {k_legacy} legacy crash\n\
             {k_bare}\n\
             manual-skip-key reason\n\
             {k_bad_tag} fp=nothex reason\n"
        );

        assert_eq!(
            parse_bad_keys(&text, "8899aabbccddeeff"),
            HashSet::from([
                k_warm,
                k_no_reason,
                k_tab,
                k_fp_first,
                k_legacy.clone(),
                k_bare.clone(),
                "manual-skip-key".to_owned(),
                k_bad_tag.clone(),
            ])
        );
        assert_eq!(
            parse_bad_keys(&text, "0011223344556677"),
            HashSet::from([
                k_stale,
                k_legacy.clone(),
                k_bare.clone(),
                "manual-skip-key".to_owned(),
                k_bad_tag.clone(),
            ])
        );
        assert_eq!(
            parse_bad_keys(&text, "ffffffffffffffff"),
            HashSet::from([k_legacy, k_bare, "manual-skip-key".to_owned(), k_bad_tag,])
        );
    }

    #[test]
    fn warm_fingerprint_is_stable_and_versioned() {
        let a = warm_fingerprint();
        let b = warm_fingerprint();
        assert_eq!(a.len(), 16);
        assert!(is_hex(&a, 16));
        assert_eq!(a, b);
    }

    #[test]
    fn a_first_compiler_crash_is_a_strike_that_leaves_nothing_out() {
        let key = "0123456789abcdef0123456789abcdef";
        let fp = "8899aabbccddeeff";
        let strike = strike_line(key, fp, "[\"aa\", \"bb\"]");
        // A strike alone quarantines nothing, for this reader and older ones.
        assert!(parse_bad_keys(&strike, fp).is_empty());
        assert!(has_strike(&strike, key, fp));
        // Another fingerprint or key: not the same strike.
        assert!(!has_strike(&strike, key, "0011223344556677"));
        assert!(!has_strike(&strike, "ffffffffffffffffffffffffffffffff", fp));
        // The second crash's entry, with the strike before it, lists the key.
        let both = format!("{strike}\n{}\n", format_bad_entry(key, fp, "ended the compiler in two runs"));
        assert_eq!(parse_bad_keys(&both, fp), HashSet::from([key.to_owned()]));
    }

    #[test]
    fn quad_mask_variants_skip_wait_budget_while_normal_pipelines_keep_dropped_once_guard() {
        let b = Some(Duration::from_millis(8));
        // With LARP_QUAD_VARIANT_WAIT=1, an unset budget keeps the default path.
        for lasting in [false, true] {
            for is_quad in [false, true] {
                for dropped_once in [false, true] {
                    assert_eq!(budgeted_wait(lasting, is_quad, dropped_once, None, true), BudgetedWait::DefaultPath);
                }
            }
        }
        // Lasting pipelines keep the default wait path.
        assert_eq!(budgeted_wait(true, false, false, b, true), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, true, false, b, true), BudgetedWait::DefaultPath);
        // Non-lasting quad_mask variants skip spending wait budget (base fallback).
        assert_eq!(budgeted_wait(false, true, false, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait(false, true, true, b, true), BudgetedWait::SkipQuadVariant);
        // Normal non-lasting pipelines spend budget once, then fall back to DefaultPath.
        assert_eq!(
            budgeted_wait(false, false, false, b, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait(false, false, true, b, true), BudgetedWait::DefaultPath);
    }

    #[test]
    fn quad_mask_variants_stay_resident_only_while_commit_headroom_holds() {
        assert!(keeps_quad_variant(true, false));
        // Low Windows commit headroom pauses their retention, as the drawn pipelines'.
        assert!(!keeps_quad_variant(true, true));
        assert!(!keeps_quad_variant(false, false));
        assert!(!keeps_quad_variant(false, true));
    }

    #[test]
    fn quad_mask_variants_are_not_waited_for_by_default() {
        let b = Some(Duration::from_millis(8));
        for budget in [None, b] {
            for dropped_once in [false, true] {
                assert_eq!(budgeted_wait(false, true, dropped_once, budget, false), BudgetedWait::SkipQuadVariant);
                // A lasting variant (a bake target) keeps the default wait.
                assert_eq!(budgeted_wait(true, true, dropped_once, budget, false), BudgetedWait::DefaultPath);
            }
        }
        // Other pipelines are unchanged by it.
        assert_eq!(budgeted_wait(false, false, false, None, false), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, false, false, None, false), BudgetedWait::DefaultPath);
        assert_eq!(
            budgeted_wait(false, false, false, b, false),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
    }

    #[test]
    fn async_graphics_compile_protects_lasting_world_entry_and_cached_blobs() {
        assert!(parse_async_graphics_compile(None));
        assert!(parse_async_graphics_compile(Some("1")));
        assert!(!parse_async_graphics_compile(Some("0")));
        assert!(!parse_async_graphics_compile(Some("off")));
        assert!(!parse_async_graphics_compile(Some("FALSE")));

        // Steady-3D uncached non-lasting graphics PSO offloads cleanly on first encounter.
        assert!(should_async_compile_graphics(true, true, false, false, false, false, true, false, u64::MAX, 5000));
        // Stays offloaded for up to ASYNC_COMPILE_MAX_SKIP_FRAMES while worker compiles.
        assert!(should_async_compile_graphics(true, true, false, false, false, false, true, false, 5000, 5040));
        // Falls back to synchronous wait once the safety frame ceiling elapses.
        assert!(!should_async_compile_graphics(
            true,
            true,
            false,
            false,
            false,
            false,
            true,
            false,
            5000,
            5000 + ASYNC_COMPILE_MAX_SKIP_FRAMES
        ));
        // Never offloads when disabled, zero workers, lasting (compute/bake), cull, quad variant,
        // explicit LARP_PIPELINE_WAIT_MS, pre-settle world load, or fast on-disk blob.
        assert!(!should_async_compile_graphics(false, true, false, false, false, false, true, false, u64::MAX, 5000));
        assert!(!should_async_compile_graphics(true, false, false, false, false, false, true, false, u64::MAX, 5000));
        assert!(!should_async_compile_graphics(true, true, true, false, false, false, true, false, u64::MAX, 5000));
        assert!(!should_async_compile_graphics(true, true, false, true, false, false, true, false, u64::MAX, 5000));
        assert!(!should_async_compile_graphics(true, true, false, false, true, false, true, false, u64::MAX, 5000));
        assert!(!should_async_compile_graphics(true, true, false, false, false, true, true, false, u64::MAX, 5000));
        assert!(!should_async_compile_graphics(true, true, false, false, false, false, false, false, u64::MAX, 5000));
        assert!(!should_async_compile_graphics(true, true, false, false, false, false, true, true, u64::MAX, 5000));
    }

    #[test]
    fn blocked_time_counts_the_whole_wait_past_the_frame_budget() {
        // A title thread making a pipeline itself does not stop at `left`:
        // the counter keeps the compile past the budget, which the clamped
        // value used for the give-back would drop.
        static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
        let before = BLOCKED_US.load(Ordering::Relaxed);
        run_with_frame_budget(&SPENT, Duration::from_millis(2), 42, |left| {
            assert!(left <= Duration::from_millis(2));
            std::thread::sleep(Duration::from_millis(20));
        });
        let added = BLOCKED_US.load(Ordering::Relaxed).saturating_sub(before);
        assert!(added >= 10_000, "only {added} us of a >=20 ms wait counted");
    }

    #[test]
    fn boost_targets_only_a_worker_making_a_pipeline_not_yet_made() {
        // No worker (queued, or a title thread makes it).
        assert_eq!(boost_target(0, false), None);
        assert_eq!(boost_target(1, false), Some(0));
        assert_eq!(boost_target(BOOSTABLE as u32, false), Some(BOOSTABLE - 1));
        // Made already: nothing to wait for.
        assert_eq!(boost_target(3, true), None);
        // Past the handles kept: left at its own priority.
        assert_eq!(boost_target(BOOSTABLE as u32 + 1, false), None);
        assert_eq!(boost_target(u32::MAX, false), None);
    }

    /// One worker's lock and mark ([`PRIORITY_LOCKS`], [`BOOSTED`]).
    fn priority_slot() -> (Mutex<()>, AtomicU8) {
        (Mutex::new(()), AtomicU8::new(BOOST_NONE))
    }

    /// Runs `f` on another thread while `lock` is held here: what it
    /// returned, or `None` if it waited for the lock (5 s).
    fn without_lock<T: Send>(lock: &Mutex<()>, f: impl FnOnce() -> T + Send) -> Option<T> {
        let held = lock.lock().unwrap();
        std::thread::scope(|s| {
            let (sent, got) = std::sync::mpsc::channel();
            s.spawn(move || {
                let _ = sent.send(f());
            });
            let got = got.recv_timeout(Duration::from_secs(5)).ok();
            drop(held);
            got
        })
    }

    #[test]
    fn boost_is_raised_once_and_only_the_worker_sets_itself_back() {
        let (lock, mark) = priority_slot();
        // Not raised, and at the priority it knows: the worker keeps it,
        // without taking its lock.
        assert_eq!(without_lock(&lock, || after_made(&lock, &mark, Some(false))), Some(Some(false)));
        let kept = without_lock(&lock, || set_own_priority(&lock, &mark, Some(false), false, |_| panic!("kept")));
        assert_eq!(kept, Some(Some(false)));
        // The first waiter raises it; later ones find it marked, and leave
        // it without taking the lock.
        let mut raises = 0;
        assert!(raise_marked(&lock, &mark, || true, || {
            raises += 1;
            true
        }));
        assert_eq!(raises, 1);
        let later = without_lock(&lock, || raise_marked(&lock, &mark, || true, || panic!("raised already")));
        assert_eq!(later, Some(false));
        // Raised: the worker does not set itself back over it...
        assert_eq!(set_own_priority(&lock, &mark, None, false, |_| panic!("raised by a waiter")), None);
        // ...until done with the pipeline: forgotten, so set again before
        // the next, and only once.
        assert_eq!(after_made(&lock, &mark, Some(false)), None);
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        assert_eq!(after_made(&lock, &mark, Some(false)), Some(false));
        let mut set = Vec::new();
        assert_eq!(set_own_priority(&lock, &mark, None, false, |normal| set.push(normal)), Some(false));
        assert_eq!(set, [false]);
        // A raise that fails (the thread is gone) leaves it unmarked.
        assert!(!raise_marked(&lock, &mark, || true, || false));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
    }

    /// Each place the worker's finishing can fall around a waiter's raise:
    /// the raise is made at most once (`raise` is `FnOnce`), never retried,
    /// and never left on a worker that no longer knows it is raised.
    #[test]
    fn a_raise_never_retries_or_outlasts_the_pipeline_it_was_for() {
        let id = worker_id(0);
        let still = |maker: &AtomicU32| boost_target(maker.load(Ordering::SeqCst), false) == Some(0);

        // Finished before the waiter took the lock: no raise, no mark.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        drop(Making::new(&maker, id));
        assert!(!raise_marked(&lock, &mark, || still(&maker), || panic!("no raise for a pipeline given up")));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // Finished between the waiter's mark and its look: the worker sees
        // the mark and waits for the lock; the look sees the pipeline given
        // up, so no raise, and the mark is taken back before the worker
        // gets the lock. The worker keeps the priority it knows.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(
                &lock,
                &mark,
                || {
                    assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING, "checking before the look");
                    assert!(lock.try_lock().is_err(), "looked at under the lock");
                    drop(Making::new(&maker, id));
                    worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                    still(&maker)
                },
                || panic!("no raise for a pipeline given up"),
            );
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after), (false, Some(false)));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // Finished during the raise: the worker waits for the lock, then
        // clears the mark and forgets its priority, so it sets itself back
        // before its next pipeline. Raised once.
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(id);
        let mut raises = 0;
        let (did, after) = std::thread::scope(|s| {
            let mut worker = None;
            let did = raise_marked(&lock, &mark, || still(&maker), || {
                raises += 1;
                drop(Making::new(&maker, id));
                worker = Some(s.spawn(|| after_made(&lock, &mark, Some(false))));
                true
            });
            (did, worker.unwrap().join().unwrap())
        });
        assert_eq!((did, after, raises), (true, None, 1));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);

        // The worker setting itself below normal for a pipeline while a
        // waiter raises it for that pipeline: whichever takes the lock
        // first, it ends raised and marked.
        for worker_first in [true, false] {
            let (lock, mark) = priority_slot();
            let normal = AtomicBool::new(true);
            let set = |n: bool| normal.store(n, Ordering::SeqCst);
            let raise = || {
                normal.store(true, Ordering::SeqCst);
                true
            };
            let raised = if worker_first {
                let raised = set_own_priority(&lock, &mark, None, false, set);
                assert!(raise_marked(&lock, &mark, || true, raise));
                raised
            } else {
                assert!(raise_marked(&lock, &mark, || true, raise));
                set_own_priority(&lock, &mark, None, false, set)
            };
            assert!(
                normal.load(Ordering::SeqCst) && mark.load(Ordering::SeqCst) == BOOST_RAISED,
                "worker_first={worker_first}"
            );
            // Set back after that pipeline.
            assert_eq!(after_made(&lock, &mark, raised), None);
            assert_eq!(set_own_priority(&lock, &mark, None, false, set), Some(false));
            assert!(!normal.load(Ordering::SeqCst));
        }
    }

    /// A stale waiter provisionally checking a finished pipeline must not make
    /// a concurrent live waiter (or `boost_on_pop`) skip raising the worker for
    /// its new pipeline on the lock-free fast path.
    #[test]
    fn a_stale_waiter_checking_does_not_skip_a_live_waiter() {
        let (lock, mark) = priority_slot();
        let raises = AtomicU64::new(0);
        let (in_check_tx, in_check_rx) = std::sync::mpsc::channel();
        let (live_entered_tx, live_entered_rx) = std::sync::mpsc::channel();
        let (live_done_tx, live_done_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (stale_did, live_did) = std::thread::scope(|s| {
            let (lock, mark, raises) = (&lock, &mark, &raises);
            let stale = s.spawn(move || {
                raise_marked(
                    lock,
                    mark,
                    || {
                        in_check_tx.send(()).unwrap();
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        false
                    },
                    || panic!("stale waiter must not raise"),
                )
            });
            in_check_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(mark.load(Ordering::SeqCst), BOOST_CHECKING);
            let live = s.spawn(move || {
                live_entered_tx.send(()).unwrap();
                let did = raise_marked(
                    lock,
                    mark,
                    || true,
                    || {
                        raises.fetch_add(1, Ordering::SeqCst);
                        true
                    },
                );
                let _ = live_done_tx.send(did);
                did
            });
            live_entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            // While `stale` holds `lock` with `mark == BOOST_CHECKING`, `live` must wait on
            // `lock` rather than returning `false` on the lock-free fast path.
            assert_eq!(
                live_done_rx.recv_timeout(Duration::from_millis(30)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout),
                "live waiter returned early while stale waiter held BOOST_CHECKING"
            );
            release_tx.send(()).unwrap();
            let live_did = live_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(live.join().unwrap(), live_did);
            (stale.join().unwrap(), live_did)
        });
        assert!(!stale_did);
        assert!(live_did, "live waiter must raise once stale waiter rolls back");
        assert_eq!(raises.load(Ordering::SeqCst), 1);
    }

    /// A worker making pipelines one after another against a waiter that
    /// raises it all the time: while it makes one, it is marked or at the
    /// priority it knows (a raise it does not know of would be kept for
    /// good); and once nothing raises it, it is back below normal.
    #[test]
    fn raises_and_set_backs_on_one_worker_never_leave_it_raised() {
        let (lock, mark) = priority_slot();
        let maker = AtomicU32::new(0);
        let normal = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let raises = AtomicU64::new(0);
        let started = std::sync::Barrier::new(2);
        let id = worker_id(0);
        let raised = std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                started.wait();
                while !stop.load(Ordering::SeqCst) {
                    let target = || boost_target(maker.load(Ordering::SeqCst), false);
                    if target() == Some(0)
                        && raise_marked(&lock, &mark, || target() == Some(0), || {
                            normal.store(true, Ordering::SeqCst);
                            true
                        })
                    {
                        raises.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
            started.wait();
            let mut raised = None;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut iter = 0u32;
            while iter < 20_000 || (raises.load(Ordering::Relaxed) == 0 && Instant::now() < deadline) {
                maker.store(id, Ordering::Release);
                raised = set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
                {
                    let _making = Making::new(&maker, id);
                    if iter >= 20_000 && raises.load(Ordering::Relaxed) == 0 {
                        std::thread::yield_now();
                    }
                    let _held = lock.lock().unwrap();
                    assert!(
                        mark.load(Ordering::SeqCst) == BOOST_RAISED || raised == Some(normal.load(Ordering::SeqCst)),
                        "raised without the worker knowing it"
                    );
                }
                raised = after_made(&lock, &mark, raised);
                iter += 1;
            }
            stop.store(true, Ordering::SeqCst);
            waiter.join().unwrap();
            assert!(raises.load(Ordering::Relaxed) > 0, "the waiter raised it at least once");
            raised
        });
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE, "no mark outlasts the last pipeline");
        set_own_priority(&lock, &mark, raised, false, |n| normal.store(n, Ordering::SeqCst));
        assert!(!normal.load(Ordering::SeqCst), "back below normal");
    }

    /// A waiter that looked at the maker of the pipeline it waits for, but
    /// takes the worker's lock only after that worker finished it or gave
    /// it up to another: it leaves the worker as it is.
    #[test]
    fn a_waiter_leaves_a_worker_that_finished_or_gave_up_its_pipeline() {
        let locks = [const { Mutex::new(()) }; 4];
        let marks = [const { AtomicU8::new(BOOST_NONE) }; 4];
        for switched in [false, true] {
            let p = pending("pixel", "awaited");
            p.maker.store(worker_id(2), Ordering::Release);
            let raised = Mutex::new(Vec::new());
            let did = std::thread::scope(|s| {
                let held = locks[2].lock().unwrap();
                let waiter = s.spawn(|| {
                    boost_maker_in(&p, &locks, &marks, |i| {
                        raised.lock().unwrap().push(i);
                        true
                    })
                });
                // Time for the waiter to look and wait for the lock; one that
                // looks later finds the same and leaves worker 2 as well.
                std::thread::sleep(Duration::from_millis(20));
                if switched {
                    // Released unasked, asked for and taken by worker 3
                    // before worker 2's guard drops.
                    let _making = Making::new(&p.maker, worker_id(2));
                    p.maker.store(worker_id(3), Ordering::Release);
                } else {
                    let _ = p.made.set(None);
                    drop(Making::new(&p.maker, worker_id(2)));
                }
                drop(held);
                waiter.join().unwrap()
            });
            let raised = raised.into_inner().unwrap();
            assert_eq!(marks[2].load(Ordering::SeqCst), BOOST_NONE, "switched={switched}: worker 2 not raised");
            // A waiter that looked after the switch raises worker 3, which makes `p` now.
            assert!(raised.iter().all(|&i| switched && i == 3), "switched={switched}: {raised:?}");
            assert_eq!(did, !raised.is_empty());
            assert_eq!(p.maker.load(Ordering::Acquire), if switched { worker_id(3) } else { 0 });
            marks.iter().for_each(|m| m.store(BOOST_NONE, Ordering::SeqCst));
        }
        // Made before the first look: nothing to raise.
        let p = pending("pixel", "made");
        p.maker.store(worker_id(1), Ordering::Release);
        let _ = p.made.set(None);
        assert!(!boost_maker_in(&p, &locks, &marks, |_| panic!("made already")));
        // Past the slots: never raised.
        let past = pending("pixel", "past the slots");
        past.maker.store(worker_id(9), Ordering::Release);
        assert!(!boost_maker_in(&past, &locks, &marks, |_| panic!("no slot, no raise")));
    }

    /// A pipeline a draw asked for while it was still queued: a thread that
    /// waited for it from then (`wait_budgeted`, [`until_made`]) found no
    /// maker to raise, and might not wake again before it is made. The
    /// worker that takes it raises itself, once; the waiter then leaves it.
    #[test]
    fn a_worker_raises_itself_for_a_pipeline_asked_for_before_it_took_it() {
        let locks = [const { Mutex::new(()) }; 4];
        let boosted = [const { AtomicU8::new(BOOST_NONE) }; 4];
        let mut queue = Queue::new();
        let [asked, unasked] = [pending("pixel", "asked"), pending("vertex", "unasked")];
        // As `ready` does: the ask is marked, then the pipeline queued.
        asked.asked.store(7, Ordering::Relaxed);
        assert_eq!(queue.push(&unasked, QUEUED, true), Some((true, true)));
        assert_eq!(queue.push(&asked, REQUESTED, true), Some((true, true)));
        // A waiter now finds no maker.
        assert_eq!(boost_target(asked.maker.load(Ordering::Acquire), false), None);

        let (first, _) = queue.pop(2).unwrap();
        assert!(Arc::ptr_eq(&first, &asked));
        let mut raises = 0;
        assert!(
            boost_on_pop(&locks[2], &boosted[2], &first, || {
                raises += 1;
                true
            }),
            "raised at the pop"
        );
        assert_eq!(raises, 1);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_RAISED);
        // The waiter's next look finds it raised already, and leaves it.
        assert_eq!(boost_target(first.maker.load(Ordering::Acquire), false), Some(2));
        assert!(!boost_maker_in(&first, &locks, &boosted, |_| panic!("raised already")));
        // Set back after it, as after a waiter's raise.
        assert_eq!(after_made(&locks[2], &boosted[2], Some(false)), None);
        assert_eq!(boosted[2].load(Ordering::SeqCst), BOOST_NONE);

        // One nothing asked for keeps the worker where it is.
        let (second, _) = queue.pop(1).unwrap();
        assert!(Arc::ptr_eq(&second, &unasked));
        assert!(!boost_on_pop(&locks[1], &boosted[1], &second, || panic!("not asked for")));
        assert_eq!(boosted[1].load(Ordering::SeqCst), BOOST_NONE);
    }

    /// The warm manifest passes a pipeline over for its blob (`warming`
    /// decided while nothing had asked for it); a draw that asks before it is
    /// released makes the release refuse, and the pipeline is made, not left
    /// unmade for the draw waiting for it.
    #[test]
    fn a_pipeline_the_manifest_passes_over_is_made_if_a_draw_asks_meanwhile() {
        let p = pending("pixel", "warm");
        let warming = p.needs_blob_only(false);
        assert!(warming);
        let skip = super::super::manifest::warm_decision(super::super::manifest::Mode::On, warming, true, true)
            == super::super::manifest::Warm::Skip;
        assert!(skip);
        // A draw asks after the decision ([`ready`]).
        p.asked.store(3, Ordering::Relaxed);
        let made = warm_or_make(
            skip,
            || panic!("passed over undescribed"),
            || p.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        assert!(!p.warmed.load(Ordering::Relaxed), "not released");

        // Nothing asked: released, nothing made.
        let q = pending("pixel", "warm unasked");
        let made = warm_or_make(true, || panic!("undescribed"), || q.release_if_unasked(false), || -> Option<&str> {
            panic!("not made")
        });
        assert_eq!(made, None);
        assert!(q.warmed.load(Ordering::Relaxed));
        assert_eq!(q.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        // Passed over for its blob on disk without the manifest: the same.
        let r = pending("pixel", "on disk");
        let made = warm_or_make(
            false,
            || {
                r.asked.store(4, Ordering::Relaxed);
                (None, true)
            },
            || r.release_if_unasked(false),
            || Some("host pipeline"),
        );
        assert_eq!(made, Some(Some("host pipeline")));
        // Made or refused without being passed over: as described.
        assert_eq!(warm_or_make(false, || (Some(1), false), || panic!("no release"), || panic!("no remake")), Some(Some(1)));
        assert_eq!(warm_or_make(false, || (None::<u8>, false), || panic!("no release"), || panic!("no remake")), Some(None));
    }

    /// A pipeline passed over counts as passed over (and as skipped by the
    /// manifest, if it was) only once released: refused because a draw asked
    /// meanwhile, it is made after all and counted by neither.
    #[test]
    fn a_pipeline_passed_over_is_counted_only_once_released() {
        for (skip, released, expected) in [
            (true, true, (true, true)),
            (false, true, (true, false)),
            (true, false, (false, false)),
            (false, false, (false, false)),
        ] {
            assert_eq!(passed_over_counted(skip, released), expected, "skip={skip} released={released}");
        }
        // Refused, then made: `warm_or_make` returns what it made, so
        // `Pending::make` never reaches the count.
        let p = pending("pixel", "refused then made");
        p.asked.store(1, Ordering::Relaxed);
        assert_eq!(warm_or_make(true, || panic!("undescribed"), || p.release_if_unasked(false), || Some(1)), Some(Some(1)));
    }

    /// One kept resident (the world's load, `LARP_KEEP_WORLD_LOAD`, or any
    /// other reason) is not made only for its blob, so the manifest never
    /// passes it over unless the commit guard clears retention.
    #[test]
    fn a_kept_pipeline_is_never_passed_over_by_the_manifest() {
        use super::super::manifest::{Mode, Warm, warm_decision};
        let p = pending("pixel", "world load");
        p.world.store(true, Ordering::Relaxed);
        let kept = kept_under_commit_guard(p.world.load(Ordering::Relaxed), false);
        assert!(!p.needs_blob_only(kept));
        for mode in [Mode::Off, Mode::On, Mode::Verify] {
            assert_eq!(warm_decision(mode, p.needs_blob_only(kept), true, true), Warm::Normal, "{mode:?}");
        }
        let under_pressure = kept_under_commit_guard(p.world.load(Ordering::Relaxed), true);
        assert!(p.needs_blob_only(under_pressure));
        assert_eq!(warm_decision(Mode::On, p.needs_blob_only(under_pressure), true, true), Warm::Skip);
    }

    #[test]
    fn a_popped_pipeline_names_its_worker_until_it_is_done() {
        let mut queue = Queue::new();
        let [v, c] = [pending("vertex", "v"), pending("compute", "c")];
        for p in [&v, &c] {
            assert_eq!(queue.push(p, QUEUED, true), Some((true, true)));
        }
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
        let (first, _) = queue.pop(3).unwrap();
        assert!(Arc::ptr_eq(&first, &c));
        assert_eq!(c.maker.load(Ordering::Acquire), 4);
        assert_eq!(boost_target(c.maker.load(Ordering::Acquire), false), Some(3));
        {
            let _making = Making::new(&c.maker, worker_id(3));
        }
        assert_eq!(c.maker.load(Ordering::Acquire), 0);
        // Cleared on a panic out of `make` too.
        let (second, _) = queue.pop(0).unwrap();
        assert_eq!(second.maker.load(Ordering::Acquire), worker_id(0));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _making = Making::new(&second.maker, worker_id(0));
            panic!("make failed");
        }));
        assert!(unwound.is_err());
        assert_eq!(v.maker.load(Ordering::Acquire), 0);
    }

    /// A worker that released its pipeline unasked ([`Pending::release_if_unasked`])
    /// can see it asked for, queued and taken by another worker before its
    /// own guard drops: the guard leaves the new worker's id, so a thread
    /// waiting for the pipeline raises the worker that makes it.
    #[test]
    fn a_departing_worker_clears_only_its_own_maker() {
        let mut queue = Queue::new();
        let p = pending("pixel", "released and taken again");
        assert_eq!(queue.push(&p, QUEUED, true), Some((true, true)));
        let (taken, _) = queue.pop(2).unwrap();
        {
            let _making = Making::new(&taken.maker, worker_id(2));
            assert!(taken.release_if_unasked(false));
            taken.asked.store(5, Ordering::Relaxed);
            assert_eq!(queue.push(&taken, REQUESTED, true), Some((true, true)));
            let (again, _) = queue.pop(5).unwrap();
            assert!(Arc::ptr_eq(&again, &taken));
        }
        assert_eq!(taken.maker.load(Ordering::Acquire), worker_id(5), "the successor's id is kept");
        assert_eq!(boost_target(taken.maker.load(Ordering::Acquire), false), Some(5));
        // The successor's own guard clears it.
        drop(Making::new(&taken.maker, worker_id(5)));
        assert_eq!(taken.maker.load(Ordering::Acquire), 0);
    }

    #[test]
    fn smart_tier1_shader_pair_dedup_and_manifest_determinism() {
        let vs_a = shader("vertex", "1111111111111111");
        let ps_a = shader("pixel", "2222222222222222");
        let ps_b = shader("pixel", "3333333333333333");
        let p_a1 = Arc::new(Pending::new_described(vec![Arc::clone(&vs_a), Arc::clone(&ps_a)], None, "state_1"));
        let p_a2 = Arc::new(Pending::new_described(vec![Arc::clone(&vs_a), Arc::clone(&ps_a)], None, "state_2"));
        let p_b1 = Arc::new(Pending::new_described(vec![Arc::clone(&vs_a), Arc::clone(&ps_b)], None, "state_1"));

        let sig_a1 = shader_pair_sig(&p_a1.shaders);
        let sig_a2 = shader_pair_sig(&p_a2.shaders);
        let sig_b1 = shader_pair_sig(&p_b1.shaders);
        assert_eq!(sig_a1, sig_a2, "same (stage, shader.hash) pair must produce identical signature");
        assert_ne!(sig_a1, sig_b1, "distinct shader pairs must produce distinct signatures");

        // Run #1: first pipeline per unique shader pair claims Tier 1; second goes to Tier 2.
        let mut pairs = HashSet::new();
        assert!(claim_shader_pair_in(&mut pairs, sig_a1));
        assert!(!claim_shader_pair_in(&mut pairs, sig_a2));
        assert!(claim_shader_pair_in(&mut pairs, sig_b1));

        // Run #2 (manifest-deterministic pre-pass): if `p_a2` is already on disk in the
        // warm manifest, pre-seeding `sig_a2` before scanning candidates guarantees `p_a1`
        // does NOT get re-picked as a new Tier-1 representative.
        let mut run2_pairs = HashSet::new();
        run2_pairs.insert(sig_a2);
        assert!(!claim_shader_pair_in(&mut run2_pairs, sig_a1));
        assert!(claim_shader_pair_in(&mut run2_pairs, sig_b1));
    }

    #[test]
    fn cold_bg_promotion_bijection_and_crash_accounting() {
        // Worker-limit policy: 0 when disabled, 1 on AMD or <=12 CPUs, 2 on non-AMD >=16 CPUs.
        assert_eq!(bg_cold_worker_limit_for(false, false, 32), 0);
        assert_eq!(bg_cold_worker_limit_for(true, true, 32), 1);
        assert_eq!(bg_cold_worker_limit_for(true, false, 12), 1);
        assert_eq!(bg_cold_worker_limit_for(true, false, 16), 2);
        assert!(parse_bg_prewarm(None));
        assert!(!parse_bg_prewarm(Some("0")));
        assert!(!parse_bg_prewarm(Some("off")));
        assert_eq!(parse_bg_prewarm_mode(None), BgPrewarmMode::IdleOnly);
        assert_eq!(parse_bg_prewarm_mode(Some("1")), BgPrewarmMode::IdleOnly);
        assert_eq!(parse_bg_prewarm_mode(Some("idle")), BgPrewarmMode::IdleOnly);
        assert_eq!(parse_bg_prewarm_mode(Some("always")), BgPrewarmMode::Always);
        assert_eq!(parse_bg_prewarm_mode(Some("gameplay")), BgPrewarmMode::Always);
        assert_eq!(parse_bg_prewarm_mode(Some("0")), BgPrewarmMode::Off);
        assert_eq!(parse_bg_prewarm_mode(Some("off")), BgPrewarmMode::Off);
        // Active-3D-gameplay hysteresis & instant pause:
        // - `note_3d_activity()` and `note_frame_draws(>= 400.0)` pause immediately.
        // - Resuming requires 2 consecutive `< 100.0` draws/frame windows; any
        //   mid-range `[100, 400)` sample or `note_3d_activity()` resets the streak.
        ACTIVE_3D_STATE.store(STATE_IDLE, Ordering::SeqCst);
        assert!(!is_active_3d());
        note_frame_draws(12.0);
        assert!(!active_3d_gameplay());
        assert!(!is_active_3d());
        note_frame_draws(320.0);
        assert!(!active_3d_gameplay());
        assert!(!is_active_3d());
        // Instant 3D pause via `note_3d_activity()` (e.g. render-phase exit).
        note_3d_activity();
        assert!(active_3d_gameplay());
        assert!(is_active_3d());
        // Single low-draw window (< 100) must NOT resume `COLD_BG` yet, and transitions to LOW1.
        note_frame_draws(50.0);
        assert!(active_3d_gameplay());
        assert!(!is_active_3d());
        // Mid-range window [100, 400) resets the partial idle streak back to STATE_ACTIVE_3D.
        note_frame_draws(200.0);
        assert!(active_3d_gameplay());
        assert!(is_active_3d());
        note_frame_draws(50.0);
        assert!(active_3d_gameplay());
        assert!(!is_active_3d());
        // `note_3d_activity()` also resets the partial idle streak.
        note_3d_activity();
        assert!(is_active_3d());
        note_frame_draws(50.0);
        assert!(active_3d_gameplay());
        // Second consecutive `< 100` window finally resumes `COLD_BG`.
        note_frame_draws(40.0);
        assert!(!active_3d_gameplay());
        assert!(!is_active_3d());
        // Immediate RT / high-draw signal via `note_frame_draws(f64::INFINITY)` pauses at once.
        note_frame_draws(f64::INFINITY);
        assert!(active_3d_gameplay());
        assert!(is_active_3d());
        ACTIVE_3D_STATE.store(STATE_IDLE, Ordering::SeqCst);
        assert!(!bg_cold_live_gameplay_ready(true, true, false));
        assert!(!bg_cold_live_gameplay_ready(false, true, false));
        assert!(bg_cold_live_gameplay_ready(false, true, true));
        assert!(bg_cold_live_gameplay_ready(false, false, false));

        // Exact bijection across NOT_QUEUED -> COLD_BG -> REQUESTED -> pop_foreground + stale skip.
        let mut queue = Queue::new();
        let bg_only = pending("pixel", "bg_only");
        let promoted = pending("pixel", "bg_promoted");

        let d1 = queue.push_with_delta(&bg_only, COLD_BG, false);
        assert_eq!(d1, PushDelta { enqueued: true, new_cold_bg: true, ..PushDelta::default() });
        // Re-pushing to COLD_BG is a no-op (no double count).
        assert!(!queue.push_with_delta(&bg_only, COLD_BG, false).changed());

        let d2 = queue.push_with_delta(&promoted, COLD_BG, false);
        assert_eq!(d2, PushDelta { enqueued: true, new_cold_bg: true, ..PushDelta::default() });

        // Draw promotes `promoted` from COLD_BG -> REQUESTED: decrements COLD_BG_WAITING,
        // increments WAITING + ESSENTIAL_WAITING once.
        let d3 = queue.push_with_delta(&promoted, REQUESTED, true);
        assert_eq!(
            d3,
            PushDelta {
                enqueued: true,
                new_overall: true,
                new_essential: true,
                new_cold_bg: false,
                promoted_from_cold_bg: true,
            }
        );

        // Foreground pop takes `promoted` with WorkKind::Queued { essential: true } and leaves `bg_only`.
        let (popped_fg, kind_fg) = queue.pop_foreground(0).unwrap();
        assert!(Arc::ptr_eq(&popped_fg, &promoted));
        assert_eq!(kind_fg, WorkKind::Queued { essential: true });
        assert!(queue.pop_foreground(0).is_none());

        // Cold BG pop skips stale `promoted` entry and yields `bg_only` with WorkKind::ColdBg.
        let (popped_bg, kind_bg) = queue.pop_cold_bg(0).unwrap();
        assert!(Arc::ptr_eq(&popped_bg, &bg_only));
        assert_eq!(kind_bg, WorkKind::ColdBg);
        assert!(queue.pop_cold_bg(0).is_none());

        // `finished_work(WorkKind::ColdBg)` (used by both normal completion and `lost()`)
        // decrements ONLY `COLD_BG_WAITING` and NEVER underflows `WAITING` / `ESSENTIAL_WAITING`.
        let w_before = WAITING.load(Ordering::Relaxed);
        let ew_before = ESSENTIAL_WAITING.load(Ordering::Relaxed);
        let bg_fin_before = COLD_BG_FINISHED.load(Ordering::Relaxed);
        COLD_BG_WAITING.fetch_add(1, Ordering::Relaxed);
        let bg_wait_after_add = COLD_BG_WAITING.load(Ordering::Relaxed);
        finished_work(WorkKind::ColdBg);
        assert_eq!(WAITING.load(Ordering::Relaxed), w_before);
        assert_eq!(ESSENTIAL_WAITING.load(Ordering::Relaxed), ew_before);
        assert_eq!(COLD_BG_WAITING.load(Ordering::Relaxed), bg_wait_after_add - 1);
        assert_eq!(COLD_BG_FINISHED.load(Ordering::Relaxed), bg_fin_before + 1);
    }
}

#[cfg(test)]
mod leave_out_tests {
    use super::parse_leave_out;

    #[test]
    fn parses_prefixed_and_unprefixed_hashes_case_insensitively() {
        let (hashes, invalid) = parse_leave_out(Some(
            " 0xC10E7D95D8266D2A, 0X43FC2AF1F70920F1, c10e7d95d8266d2a, ",
        ));
        assert_eq!(hashes, [
            "c10e7d95d8266d2a",
            "43fc2af1f70920f1",
        ]);
        assert!(invalid.is_empty());
    }

    #[test]
    fn reports_non_hash_tokens_and_ignores_empty_entries() {
        let (hashes, invalid) = parse_leave_out(Some(" , all,not-a-hash,0x,1234, "));
        assert!(hashes.is_empty());
        assert_eq!(invalid, ["all", "not-a-hash", "0x", "1234"]);
        assert_eq!(parse_leave_out(None), (Vec::new(), Vec::new()));
        assert_eq!(parse_leave_out(Some(" , ")), (Vec::new(), Vec::new()));
    }

    #[test]
    fn glass_prepass_defaults_to_known_rdna3_devices_only() {
        use super::glass_safe_device;
        for id in [0x73F0, 0x744C, 0x747E, 0x7480, 0x7483, 0x7499, 0x749F] {
            assert!(glass_safe_device(id), "{id:#06x}");
        }
        // Unset, APU, RDNA 1, RDNA 2 (RX 6000), USB, Instinct, unknown, RX 9070 and RX 9060.
        for id in [0, 0x164E, 0x731F, 0x73A4, 0x73BF, 0x73DF, 0x73EF, 0x7408, 0x743F, 0x74A1, 0x74FF, 0x7550, 0x7590] {
            assert!(!glass_safe_device(id), "{id:#06x}");
        }
    }

    #[test]
    fn in_world_worker_cap_scales_and_parks_excess_workers_outside_bulk() {
        use super::{InWorldWork, in_world_worker_cap_for};
        assert_eq!(in_world_worker_cap_for(4, None), 1);
        assert_eq!(in_world_worker_cap_for(8, None), 1);
        assert_eq!(in_world_worker_cap_for(12, None), 2);
        assert_eq!(in_world_worker_cap_for(16, None), 2);
        assert_eq!(in_world_worker_cap_for(18, None), 3);
        assert_eq!(in_world_worker_cap_for(32, None), 3);
        assert_eq!(in_world_worker_cap_for(12, Some("4")), 4);
        assert_eq!(in_world_worker_cap_for(12, Some("0")), 1);
        // During bulk startup/Phase 2 every worker runs `Any`.
        for w in 0..8 {
            assert_eq!(InWorldWork::for_worker(w, 2, 3, true), InWorldWork::Any);
        }
        // In active gameplay: [0..2) Any, [2..3) Requested, [3..) Parked.
        assert_eq!(InWorldWork::for_worker(0, 2, 3, false), InWorldWork::Any);
        assert_eq!(InWorldWork::for_worker(1, 2, 3, false), InWorldWork::Any);
        assert_eq!(InWorldWork::for_worker(2, 2, 3, false), InWorldWork::Requested);
        assert_eq!(InWorldWork::for_worker(3, 2, 3, false), InWorldWork::Parked);
        assert_eq!(InWorldWork::for_worker(7, 2, 3, false), InWorldWork::Parked);
    }

    #[test]
    fn guard_on_defers_to_c_seh_guard_and_replacement_preserves_hold_role() {
        use super::{
            InWorldWork, WorkKind, guard_env_enabled, guard_on, guard_on_for, record_active_job,
            take_active_job, worker_ordinal_for,
        };
        for enabled in [None, Some("1"), Some("on"), Some("TRUE"), Some("yes")] {
            assert!(guard_env_enabled(enabled));
        }
        for disabled in ["0", " off ", "FALSE", "No"] {
            assert!(!guard_env_enabled(Some(disabled)));
        }
        // When the narrow C SEH guard is active, the legacy first-chance VEH must stay off.
        assert!(!guard_on_for(true, true));
        assert!(!guard_on_for(false, true));
        assert!(!guard_on_for(false, false));
        assert!(guard_on_for(true, false));
        let expected_live = guard_on_for(
            guard_env_enabled(std::env::var("LARP_COMPILER_GUARD").ok().as_deref()),
            super::super::host::compiler_guard::active(),
        );
        assert_eq!(guard_on(), expected_live);

        // Replacement worker spawned by `lost()` after a VEH fallback fault receives a
        // fresh high thread slot, but preserving `hold_role` keeps its `InWorldWork` eligibility
        // (`Any` / `Requested`) instead of parking it permanently.
        let p = super::tests::pending("pixel", "veh_replacement_role");
        let any_role = Some((1usize, 8usize));
        record_active_job(0, p.clone(), WorkKind::Queued { essential: true }, any_role);
        let recovered = take_active_job(0).expect("recorded active job");
        assert_eq!(recovered.hold_role, any_role);
        assert_eq!(worker_ordinal_for(10, recovered.hold_role), 1);
        assert_eq!(
            InWorldWork::for_worker(worker_ordinal_for(10, recovered.hold_role), 2, 3, false),
            InWorldWork::Any
        );
        // Without `hold_role`, replacement slot 10 would have been permanently `Parked`.
        assert_eq!(
            InWorldWork::for_worker(worker_ordinal_for(10, None), 2, 3, false),
            InWorldWork::Parked
        );

        let req_role = Some((2usize, 8usize));
        record_active_job(1, p, WorkKind::Queued { essential: false }, req_role);
        let recovered_req = take_active_job(1).expect("recorded requested active job");
        assert_eq!(recovered_req.hold_role, req_role);
        assert_eq!(
            InWorldWork::for_worker(worker_ordinal_for(11, recovered_req.hold_role), 2, 3, false),
            InWorldWork::Requested
        );
    }

    #[test]
    fn max_resident_mb_parses_caps_startup_retention_and_evicts_oldest_idle_graphics() {
        use super::{
            EVICT_IDLE_FRAMES, EVICT_PRESSURE_IDLE_FRAMES, drawn_resident_cap,
            drawn_resident_cap_for, parse_max_resident_bytes, select_lru_eviction_indices,
        };
        const MIB: u64 = 1 << 20;

        // Unset, 0, or invalid disables eviction completely (zero overhead on AMD / 2048 MiB profile).
        assert_eq!(parse_max_resident_bytes(None), 0);
        assert_eq!(parse_max_resident_bytes(Some("")), 0);
        assert_eq!(parse_max_resident_bytes(Some("0")), 0);
        assert_eq!(parse_max_resident_bytes(Some("bad")), 0);
        assert_eq!(parse_max_resident_bytes(Some("250")), 250 * MIB);
        assert_eq!(parse_max_resident_bytes(Some(" 250 \r\n")), 250 * MIB);

        // Startup drawn cap is untouched when LARP_MAX_RESIDENT_MB is unset/0,
        // and bounded to half the cap when set (e.g. 250 MiB -> 500 entries).
        assert_eq!(drawn_resident_cap_for(16 << 30, 0), drawn_resident_cap(16 << 30));
        assert_eq!(drawn_resident_cap_for(16 << 30, 250 * MIB), 500);

        // When cap == 0 or total <= cap, nothing is evicted.
        let candidates = [(10, 100 * MIB), (50, 100 * MIB), (195, 100 * MIB)];
        assert!(select_lru_eviction_indices(&candidates, 300 * MIB, 0, 200).is_empty());
        assert!(select_lru_eviction_indices(&candidates, 250 * MIB, 250 * MIB, 200).is_empty());

        // Over 250 MiB cap at frame 200: target is 212.5 MiB.
        // Entry 0 (last_used=10, idle=190 >= 60) is evicted first (leaving 200 <= 212.5);
        // entry 1 (idle=150) and hot entry 2 (idle=5) stay resident.
        let picked = select_lru_eviction_indices(&candidates, 300 * MIB, 250 * MIB, 200);
        assert_eq!(picked, vec![0]);

        // Under burst pressure where no entry has >= EVICT_IDLE_FRAMES (60) idle,
        // falls back to EVICT_PRESSURE_IDLE_FRAMES (30) without touching hot (< 30 frame) pipelines.
        assert_eq!(EVICT_PRESSURE_IDLE_FRAMES, 30);
        let burst = [
            (200 - EVICT_PRESSURE_IDLE_FRAMES, 100 * MIB),
            (200 - 1, 100 * MIB),
            (200 - EVICT_IDLE_FRAMES + 1, 100 * MIB),
        ];
        let picked_burst = select_lru_eviction_indices(&burst, 300 * MIB, 250 * MIB, 200);
        // Entry 2 (frame 141, oldest) is evicted first, bringing 300 -> 200 <= 212.5 MiB;
        // entry 1 (frame 199, hot) is never evicted.
        assert_eq!(picked_burst, vec![2]);
    }

    #[test]
    fn resident_lru_transitions_making_to_made_evicts_idle_victims_and_honors_quarantine() {
        use std::collections::VecDeque;
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex, OnceLock};
        use windows::Win32::Graphics::Direct3D12::{ID3D12PipelineState, ID3D12RootSignature};
        use windows::core::{GUID, HRESULT, Interface};
        use super::tests::pending;
        use super::{
            EVICT_QUARANTINE_FRAMES, HostPipeline, MADE, MAKING, NOT_QUEUED, Queue, REQUESTED,
            ResidentLru, drain_quarantine_locked, register_resident_graphics_in,
        };
        use super::super::host::RectMode;

        #[repr(C)]
        struct MockVtbl {
            query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
        }
        #[repr(C)]
        struct MockObj {
            vtbl: *const MockVtbl,
            refs: AtomicU32,
            drops: Arc<AtomicUsize>,
        }
        unsafe extern "system" fn query(_: *mut c_void, _: *const GUID, out: *mut *mut c_void) -> HRESULT {
            if !out.is_null() {
                unsafe { *out = std::ptr::null_mut() };
            }
            windows::Win32::Foundation::E_NOINTERFACE
        }
        unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
            unsafe { &*this.cast::<MockObj>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
        }
        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            let prev = unsafe { &*this.cast::<MockObj>() }.refs.fetch_sub(1, Ordering::AcqRel);
            if prev == 1 {
                let obj = unsafe { Box::from_raw(this.cast::<MockObj>()) };
                obj.drops.fetch_add(1, Ordering::Relaxed);
                return 0;
            }
            prev - 1
        }
        static VTBL: MockVtbl = MockVtbl { query, add_ref, release };

        fn mock_host_pipeline(name: &str, drops: &Arc<AtomicUsize>) -> HostPipeline {
            let mk = || {
                Box::into_raw(Box::new(MockObj {
                    vtbl: &VTBL,
                    refs: AtomicU32::new(1),
                    drops: Arc::clone(drops),
                }))
                .cast::<c_void>()
            };
            // SAFETY: `MockObj` begins with a valid `IUnknown`-compatible vtable.
            let pso = unsafe { ID3D12PipelineState::from_raw(mk()) };
            let root = unsafe { ID3D12RootSignature::from_raw(mk()) };
            HostPipeline {
                compute: false,
                mesh: false,
                pso,
                root,
                pso_unk: None,
                root_unk: None,
                stages: Vec::new(),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::None,
                name: name.to_owned(),
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                quad_stage: false,
                card_name: OnceLock::new(),
            }
        }

        const MIB: u64 = 1 << 20;
        assert_eq!(EVICT_QUARANTINE_FRAMES, 16);

        let lru = Mutex::new(ResidentLru {
            entries: Vec::new(),
            bytes: 0,
            quarantine: VecDeque::new(),
        });
        let queue = Mutex::new(Queue::new());
        let drops_a = Arc::new(AtomicUsize::new(0));
        let drops_b = Arc::new(AtomicUsize::new(0));
        let drops_c = Arc::new(AtomicUsize::new(0));
        let drops_making = Arc::new(AtomicUsize::new(0));

        // 1. Pipeline A: NOT_QUEUED -> REQUESTED -> pop (MAKING) -> finish_made (MADE) at frame 10.
        let pa = pending("pixel", "evict_victim_a");
        assert!(queue.lock().unwrap().push_with_delta(&pa, REQUESTED, true).enqueued);
        let (popped_a, _) = queue.lock().unwrap().pop_foreground(0).unwrap();
        assert!(Arc::ptr_eq(&popped_a, &pa));
        assert_eq!(pa.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(pa.finish_made(Some(mock_host_pipeline("A", &drops_a)), 10, true));
        assert_eq!(pa.queue_state.load(Ordering::Acquire), MADE);
        assert_eq!(pa.last_used_frame.load(Ordering::SeqCst), 10);
        // `push_with_delta` must ignore `MADE` just like `MAKING`.
        assert!(!queue.lock().unwrap().push_with_delta(&pa, REQUESTED, true).changed());
        let retired = register_resident_graphics_in(&lru, &queue, &pa, 100 * MIB, 10, 250 * MIB, false);
        assert!(retired.is_empty());

        // 2. A pipeline still stuck in `MAKING` must NEVER be evicted even if idle.
        let pm = pending("pixel", "still_making");
        pm.queue_state.store(MAKING, Ordering::Release);
        pm.last_used_frame.fetch_max(5, Ordering::SeqCst);
        assert!(pm.made.set(Some(mock_host_pipeline("M", &drops_making))));
        let retired = register_resident_graphics_in(&lru, &queue, &pm, 100 * MIB, 20, 250 * MIB, false);
        assert!(retired.is_empty());

        // 3. Pipeline B finishes at frame 50; total = 300 MiB > 250 MiB, wait: frame 50 - 10 = 40 < 60,
        //    so pressure pass (idle >= 4) picks `pm` (rejected because `MAKING`!) and `pa` (MADE, idle=40 -> EVICTED!).
        let pb = pending("pixel", "resident_b");
        pb.queue_state.store(MAKING, Ordering::Release);
        assert!(pb.finish_made(Some(mock_host_pipeline("B", &drops_b)), 50, true));
        assert_eq!(pb.queue_state.load(Ordering::Acquire), MADE);
        let retired = register_resident_graphics_in(&lru, &queue, &pb, 100 * MIB, 50, 250 * MIB, false);
        assert!(retired.is_empty());

        // Verify `pm` (MAKING) stayed resident, while `pa` (MADE) was evicted and reset cleanly!
        assert!(pm.made.get().is_some_and(|o| o.is_some()), "MAKING pipeline must never be evicted");
        assert!(pa.made.get().is_none(), "idle MADE victim must be evicted from MadeSlot");
        assert_eq!(pa.queue_state.load(Ordering::Acquire), NOT_QUEUED);
        assert!(pa.warmed.load(Ordering::Relaxed));
        // Evicted pipeline A must NOT have been dropped yet (still in 16-frame quarantine!).
        assert_eq!(drops_a.load(Ordering::Relaxed), 0);
        assert_eq!(lru.lock().unwrap().quarantine.len(), 1);
        // Evicted pipeline A can immediately be re-queued on next draw (`REQUESTED`).
        assert!(queue.lock().unwrap().push_with_delta(&pa, REQUESTED, true).enqueued);
        assert_eq!(pa.queue_state.load(Ordering::Relaxed), REQUESTED);

        // 4. Verify 16-frame quarantine: still held at frame 65 (50 + 15), released at frame 66 (50 + 16).
        assert!(drain_quarantine_locked(&mut lru.lock().unwrap(), 50 + EVICT_QUARANTINE_FRAMES - 1).is_empty());
        assert_eq!(drops_a.load(Ordering::Relaxed), 0);
        let ready_to_retire = drain_quarantine_locked(&mut lru.lock().unwrap(), 50 + EVICT_QUARANTINE_FRAMES);
        assert_eq!(ready_to_retire.len(), 1);
        assert_eq!(drops_a.load(Ordering::Relaxed), 0);
        drop(ready_to_retire);
        // Both `pso` and `root` mock COM objects dropped cleanly exactly once each.
        assert_eq!(drops_a.load(Ordering::Relaxed), 2);

        // 5. Monotonic `last_used_frame`: an out-of-order older frame never overwrites a newer one.
        let pc = pending("pixel", "hot_c");
        pc.last_used_frame.fetch_max(200, Ordering::SeqCst);
        pc.last_used_frame.fetch_max(120, Ordering::SeqCst);
        assert_eq!(pc.last_used_frame.load(Ordering::SeqCst), 200);
        assert!(pc.finish_made(Some(mock_host_pipeline("C", &drops_c)), 180, true));
        assert_eq!(pc.last_used_frame.load(Ordering::SeqCst), 200);
    }

    #[test]
    fn tightened_smart_prewarm_demotes_tier1_reps_depth_only_and_unvisited_warm_compute() {
        use super::{
            DISPATCHED_COMPUTE_FILE, DeferComputePolicy, DispatchedComputeNoted, amd_hold_worker_cap,
            is_compute_essential, is_essential_for, note_dispatched_compute_in,
            parse_defer_compute_policy, parse_dispatched_compute, parse_smart_tier1_reps,
            save_dispatched_compute_to, should_defer_compute,
        };
        use std::sync::Mutex;

        // 1. Legacy SMART_TIER1_REPS defaults OFF, opt-in via LARP_SMART_TIER1_REPS=1.
        assert!(!parse_smart_tier1_reps(None));
        assert!(!parse_smart_tier1_reps(Some("")));
        assert!(!parse_smart_tier1_reps(Some("0")));
        assert!(!parse_smart_tier1_reps(Some("off")));
        assert!(parse_smart_tier1_reps(Some("1")));
        assert!(parse_smart_tier1_reps(Some(" ON ")));
        assert!(parse_smart_tier1_reps(Some("true")));
        assert!(parse_smart_tier1_reps(Some("yes")));

        // 2. Unvisited graphics (including NumRenderTargets == 0 depth-only) are NOT essential;
        //    early, drawn, quad, asked, world, and cull pipelines remain essential.
        assert!(!is_essential_for(false, false, false, false, false, false, false, false, false));
        assert!(is_essential_for(false, false, true, false, false, false, false, false, false));
        assert!(is_essential_for(false, false, false, true, false, false, false, false, false));
        assert!(is_essential_for(false, false, false, false, true, false, false, false, false));
        assert!(is_essential_for(false, false, false, false, false, true, false, false, false));
        assert!(is_essential_for(false, false, false, false, false, false, true, false, false));
        assert!(is_essential_for(false, false, false, false, false, false, false, true, false));
        assert!(is_essential_for(false, false, false, false, false, false, false, false, true));

        // Unvisited depth-only graphics Pending (NumRenderTargets == 0) is demoted to non-essential.
        let mut depth_only = super::GraphicsState::default();
        depth_only.targets.NumRenderTargets = 0;
        let depth_pending = super::Pending::new(
            vec![std::sync::Arc::new(super::Shader {
                stage: "vertex",
                hash: "deadbeef00000001".to_owned(),
                cull: false,
                container: Default::default(),
                translated: std::sync::OnceLock::new(),
                unreplaced: std::sync::OnceLock::new(),
                quad: std::sync::OnceLock::new(),
                mesh_depth: std::sync::OnceLock::new(),
            })],
            Some(std::sync::Arc::new(depth_only)),
        );
        assert!(
            !super::is_essential(&depth_pending),
            "unvisited NumRenderTargets == 0 depth-only pipeline must not block startup hold"
        );

        // 3. Cached compute deferral policy (`Auto` / `Always` / `Never`).
        assert_eq!(parse_defer_compute_policy(None), DeferComputePolicy::Auto);
        assert_eq!(parse_defer_compute_policy(Some("")), DeferComputePolicy::Auto);
        assert_eq!(parse_defer_compute_policy(Some("auto")), DeferComputePolicy::Auto);
        assert_eq!(parse_defer_compute_policy(Some("1")), DeferComputePolicy::Always);
        assert_eq!(parse_defer_compute_policy(Some("true")), DeferComputePolicy::Always);
        assert_eq!(parse_defer_compute_policy(Some("0")), DeferComputePolicy::Never);
        assert_eq!(parse_defer_compute_policy(Some("off")), DeferComputePolicy::Never);

        // Without watchdog + waits_for_all, compute is NEVER deferred.
        for policy in [DeferComputePolicy::Auto, DeferComputePolicy::Always, DeferComputePolicy::Never] {
            for has_hist in [false, true] {
                for was_disp in [false, true] {
                    for on_disk in [false, true] {
                        assert!(!should_defer_compute(policy, has_hist, was_disp, false, on_disk));
                        assert!(is_compute_essential(policy, has_hist, was_disp, false, on_disk));
                    }
                }
            }
        }
        // Cold run (no dispatched-compute.txt history): Auto keeps all compute essential & resident.
        assert!(!should_defer_compute(DeferComputePolicy::Auto, false, false, true, true));
        assert!(is_compute_essential(DeferComputePolicy::Auto, false, false, true, true));
        // Warm run (history exists): Auto keeps dispatched compute resident, defers unvisited ONLY when blob is on disk.
        assert!(!should_defer_compute(DeferComputePolicy::Auto, true, true, true, true));
        assert!(is_compute_essential(DeferComputePolicy::Auto, true, true, true, true));
        assert!(should_defer_compute(DeferComputePolicy::Auto, true, false, true, true));
        assert!(!is_compute_essential(DeferComputePolicy::Auto, true, false, true, true));
        // Uncompiled compute PSO (blob not on disk): NEVER deferred in Auto mode.
        assert!(!should_defer_compute(DeferComputePolicy::Auto, true, false, true, false));
        assert!(is_compute_essential(DeferComputePolicy::Auto, true, false, true, false));
        // Explicit Always / Never overrides.
        assert!(should_defer_compute(DeferComputePolicy::Always, false, false, true, false));
        assert!(!should_defer_compute(DeferComputePolicy::Never, true, false, true, true));

        // 4. `dispatched-compute.txt` persistence, dedup, and torn-tail recovery.
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-dispatched-cs-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let k1 = "11111111111111111111111111111111";
        let k2 = "22222222222222222222222222222222";
        let k3 = "33333333333333333333333333333333";
        // Seed a file with one valid key and one torn partial key tail.
        std::fs::write(dir.join(DISPATCHED_COMPUTE_FILE), format!("{k1}\nabcd1234")).unwrap();
        let noted: Mutex<Option<DispatchedComputeNoted>> = Mutex::new(None);
        let mut disk = None;
        note_dispatched_compute_in(&noted, k1);
        note_dispatched_compute_in(&noted, k2);
        note_dispatched_compute_in(&noted, k2); // deduped
        let written = save_dispatched_compute_to(&dir, &mut disk, &noted).unwrap().unwrap();
        assert_eq!(written, 1, "k1 was already on disk, only k2 should be appended");
        // No pending keys left.
        assert!(save_dispatched_compute_to(&dir, &mut disk, &noted).is_none());
        // Append k3 and verify torn tail was repaired and all 3 keys parse cleanly.
        note_dispatched_compute_in(&noted, k3);
        let written2 = save_dispatched_compute_to(&dir, &mut disk, &noted).unwrap().unwrap();
        assert_eq!(written2, 1);
        let raw = std::fs::read(dir.join(DISPATCHED_COMPUTE_FILE)).unwrap();
        let (parsed, whole) = parse_dispatched_compute(&raw);
        assert_eq!(whole, raw.len());
        assert_eq!(parsed.len(), 3);
        assert!(parsed.contains(k1) && parsed.contains(k2) && parsed.contains(k3));
        std::fs::remove_dir_all(&dir).unwrap();

        // 5. Safe AMD blocking-hold worker cap scaling.
        assert_eq!(amd_hold_worker_cap(16, Some(31), false), 8, "guard off stays at 8");
        assert_eq!(amd_hold_worker_cap(16, Some(15), true), 8, "< 24 GiB RAM stays at 8");
        assert_eq!(amd_hold_worker_cap(16, Some(23), true), 8, "23 GiB reported stays at 8");
        assert_eq!(amd_hold_worker_cap(16, None, true), 8, "unknown RAM stays at 8");
        assert_eq!(amd_hold_worker_cap(8, Some(31), true), 8, "< 12 logical cores stays at 8");
        assert_eq!(amd_hold_worker_cap(12, Some(24), true), 9, "12T + >=24 GiB -> 9");
        assert_eq!(amd_hold_worker_cap(12, Some(31), true), 9, "12T + 32 GiB -> 9");
        assert_eq!(amd_hold_worker_cap(16, Some(31), true), 12, "16T + 32 GiB -> 12");
        assert_eq!(amd_hold_worker_cap(32, Some(63), true), 12, "32T + 64 GiB capped safely at 12");
    }
}
