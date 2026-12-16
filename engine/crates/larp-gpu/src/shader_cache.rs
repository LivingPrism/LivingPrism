//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use larp_pipeline::{Cache, CacheKey};
use larp_shader::emit::{HostShader, StaticSampler, UserData};
use larp_shader::resource::RootIndexedView;
use larp_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Whether an on-disk shader cache has been opened via [`use_shader_cache`].
pub(crate) fn is_available() -> bool {
    CACHE.get().is_some()
}

/// Serializes unit tests that observe global [`HITS`]/[`MISSES`] counts.
#[cfg(test)]
pub(crate) static COUNTS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Feeds an optional effective `LARP_HEAP_NONUNIFORM` cache key into `hash`.
/// When `None` (RDNA 3/3.5/4, NVIDIA, and Intel with no env override), hashes
/// zero bytes so existing shader-cache and warm-manifest keys stay unchanged.
pub(crate) fn feed_heap_nonuniform_key(hash: &mut blake3::Hasher, value: Option<&str>) {
    if let Some(value) = value {
        hash.update(b"LARP_HEAP_NONUNIFORM=");
        hash.update(value.as_bytes());
        hash.update(&[0]);
    }
}

/// Host GPU & shader-emission config flags hashed into [`build`] so switching
/// GPUs or toggling emission modes never serves incompatible cached DXIL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HostEmitFlags {
    host_is_amd: bool,
    host_is_amd_rdna4: bool,
    amd_strict_fp: bool,
    classifier_uint: bool,
    compute_wave32: bool,
    mesh_wave32: bool,
    w32_barrier_opt: bool,
    plain_ints: bool,
    share_rayquery: bool,
    mesh_early_outputs: bool,
    cfg_flow_opt: bool,
    mesh_output_prune: bool,
    interp_rows: bool,
    lds_negated_add_cas: bool,
    lds_pairs: bool,
    rdna_float: u32,
}

impl HostEmitFlags {
    fn current() -> Self {
        Self {
            host_is_amd: larp_shader::emit::host_is_amd(),
            host_is_amd_rdna4: larp_shader::emit::host_is_amd_rdna4(),
            amd_strict_fp: larp_shader::emit::amd_strict_fp(),
            classifier_uint: larp_shader::emit::classifier_uint_enabled(),
            compute_wave32: larp_shader::emit::compute_wave32_enabled(),
            mesh_wave32: larp_shader::emit::mesh_wave32_enabled(),
            w32_barrier_opt: larp_shader::emit::w32_barrier_opt(),
            plain_ints: larp_shader::emit::plain_ints_enabled(),
            share_rayquery: larp_shader::emit::share_rayquery_enabled(),
            mesh_early_outputs: larp_shader::emit::mesh_early_outputs(),
            cfg_flow_opt: larp_shader::emit::cfg_flow_opt_enabled(),
            mesh_output_prune: larp_shader::emit::mesh_output_prune(),
            interp_rows: larp_shader::emit::interp_rows(),
            lds_negated_add_cas: larp_shader::emit::lds_negated_add_cas(),
            lds_pairs: larp_shader::emit::lds_pairs(),
            rdna_float: larp_shader::emit::rdna_float(),
        }
    }

    fn feed(self, hash: &mut blake3::Hasher) {
        hash.update(&[
            u8::from(self.host_is_amd),
            u8::from(self.host_is_amd_rdna4),
            u8::from(self.amd_strict_fp),
            u8::from(self.classifier_uint),
            u8::from(self.compute_wave32),
            u8::from(self.mesh_wave32),
            u8::from(self.w32_barrier_opt),
            u8::from(self.plain_ints),
            u8::from(self.share_rayquery),
            u8::from(self.mesh_early_outputs),
            u8::from(self.cfg_flow_opt),
            u8::from(self.mesh_output_prune),
            u8::from(self.interp_rows),
            u8::from(self.lds_negated_add_cas),
            u8::from(self.lds_pairs),
        ]);
        hash.update(&self.rdna_float.to_le_bytes());
    }
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`larp_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of this file (the entries' encoding), of
/// and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there, the clean-up passes, and every
/// `LARP_` switch a translation reads, `larp_shader::SWITCHES`).
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = larp_shader::emit::loop_limit();
        if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut hash = blake3::Hasher::new();
        for source in larp_shader::sources().iter().copied().chain([include_str!("shader_cache.rs")]) {
            hash.update(&(source.len() as u64).to_le_bytes());
            hash.update(source.as_bytes());
        }
        hash.update(&limit.to_le_bytes());
        // So are the view heap's null slot (it differs by host GPU) and the
        // null slot that ends the title's slots there (it follows from the
        // host's own regions, `descriptor/host.rs`): a translation cached
        // with another clamp must not be served.
        crate::descriptor::host::probe_view_limit();
        hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
        hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
        // And whether the host runs waves of 32 (wave64 programs are made
        // for them then), whether AMD BVH atomic fences are active, and the
        // switches whose default differs under Wine (`LARP_LOOP_EXIT`,
        // `LARP_JOIN_EDGES`): their names in `SWITCHES` below see only what
        // the environment says. And the NVIDIA float forms (`LARP_HOST_FLOAT`),
        // which are 0 on any other host.
        hash.update(&[
            u8::from(larp_shader::emit::host_uses_wave32()),
            u8::from(larp_shader::emit::bvh_fences_enabled()),
            u8::from(larp_shader::emit::heap_first_lane_enabled()),
            u8::from(larp_shader::emit::coherent_views_enabled()),
            u8::from(larp_shader::emit::coherent_written_too_enabled()),
            u8::from(larp_shader::emit::loop_exit()),
            u8::from(larp_shader::emit::join_edges()),
            u8::from(larp_shader::emit::f16_native_live()),
            u8::from(larp_shader::emit::f16_math_enabled()),
            u8::from(larp_shader::emit::uniform_loads_enabled()),
            u8::from(larp_shader::emit::skip_heap_umin_clamp_enabled()),
        ]);
        HostEmitFlags::current().feed(&mut hash);
        hash.update(&larp_shader::emit::host_max_wave().to_le_bytes());
        hash.update(larp_shader::emit::amd_wave32_cache_tag().as_bytes());
        hash.update(&[0]);
        hash.update(larp_shader::emit::coherent_views_cache_tag().as_bytes());
        hash.update(&[0]);
        hash.update(larp_shader::emit::selective_fast_fp_cache_tag().as_bytes());
        hash.update(&[0]);
        hash.update(larp_shader::emit::fma_split_cache_tag().as_bytes());
        hash.update(&[0]);
        hash.update(larp_shader::emit::mesh_exact_setting().0.name().as_bytes());
        hash.update(&[0]);
        hash.update(&larp_shader::emit::host_float_bits().to_le_bytes());
        // And whether the host is NVIDIA's, whose graphics stages read user
        // data at rows the driver cannot know (`larp_shader::emit::USER_ZERO`).
        hash.update(&[u8::from(larp_shader::emit::host_nvidia())]);
        // So are the switches a translation reads: without them here a
        // run with a translator switch set is served the translations an
        // earlier run of the same executable cached with the switch unset.
        for name in larp_shader::SWITCHES {
            hash.update(name.as_bytes());
            hash.update(b"=");
            if let Some(value) = std::env::var_os(name) {
                hash.update(value.as_encoded_bytes());
            }
            hash.update(&[0]);
        }
        // And `LARP_NO_LIVE_QUADS` as it comes out on this host, an AMD card's default
        // included (the host device is made by now, as for the fences above): nothing when
        // it takes no program, so the keys of other hosts stay as they were.
        if let Some(value) = larp_shader::emit::no_live_quads_key() {
            hash.update(b"LARP_NO_LIVE_QUADS=");
            hash.update(value.as_bytes());
            hash.update(&[0]);
        }
        // And `LARP_HEAP_NONUNIFORM` as it comes out on this host (active by default only
        // on RDNA 2 for `0x3e28ebd6128bd351`, or via explicit env override): nothing when
        // `None`, so RDNA 3/3.5/4, NVIDIA, and Intel keep their existing cache keys.
        feed_heap_nonuniform_key(&mut hash, larp_shader::emit::heap_nonuniform_cache_key().as_deref());
        // And which clean-up passes ran over the translated code.
        hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
        *hash.finalize().as_bytes()
    })
}

/// The translation of a console shader container, from the cache when
/// there is one. The boolean is `true` only when the entry was verified
/// persisted in the on-disk cache (hit or freshly written and decoded back),
/// never when `CACHE` is absent or fell back to in-memory translation.
pub(crate) fn host_shader(container: &[u8]) -> Result<(HostShader, bool), String> {
    let translate = |c: &[u8]| larp_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, "shader.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<(HostShader, bool), String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, "shader-quad-mask.dxil", translate)
}

/// Depth-only / no-PS mesh shader variant (`larp_shader::emit::translate_mesh_depth_only`),
/// cached beside the full translation under its own converter id.
pub(crate) fn host_shader_mesh_depth_only(container: &[u8]) -> Result<(HostShader, bool), String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_mesh_depth_only(c).map_err(|e| e.to_string());
    translation(container, "shader-mesh-depth.dxil", translate)
}

/// Pruned mesh/pixel variant (`LARP_MESH_OUTPUT_PRUNE`), keyed by the pruned
/// semantic set beside normal/quad translations on disk.
pub(crate) fn host_shader_pruned(
    container: &[u8],
    quad_masked: bool,
    prune: &Arc<larp_shader::emit::OutputPrune>,
) -> Result<(HostShader, bool), String> {
    let key = prune.key();
    let prune = Arc::clone(prune);
    let id = if quad_masked {
        "shader-quad-mask-pruned.dxil"
    } else {
        "shader-pruned.dxil"
    };
    translation_keyed(container, id, Some(&key), move |c| {
        larp_shader::emit::with_pruned_outputs(Arc::clone(&prune), || {
            if quad_masked {
                larp_shader::emit::translate_quad_masked(c)
            } else {
                larp_shader::emit::translate(c)
            }
        })
        .map_err(|e| e.to_string())
    })
}

/// FP16-export-clamped pixel variant (`LARP_FP16_EXPORT_CLAMP`), optionally
/// combined with an active mesh output prune set, keyed on disk by `fp16` mask
/// (and prune key when present).
pub(crate) fn host_shader_fp16(
    container: &[u8],
    quad_masked: bool,
    prune: Option<&Arc<larp_shader::emit::OutputPrune>>,
    fp16: u8,
) -> Result<(HostShader, bool), String> {
    let mut key = Vec::with_capacity(24);
    key.extend_from_slice(b"fp16 exports");
    key.push(fp16);
    if let Some(p) = prune {
        key.extend_from_slice(&p.key());
    }
    let prune = prune.cloned();
    let id = match (quad_masked, prune.is_some()) {
        (false, false) => "shader-fp16.dxil",
        (true, false) => "shader-quad-mask-fp16.dxil",
        (false, true) => "shader-pruned-fp16.dxil",
        (true, true) => "shader-quad-mask-pruned-fp16.dxil",
    };
    translation_keyed(container, id, Some(&key), move |c| {
        let run = || {
            larp_shader::emit::with_fp16_exports(fp16, || {
                if quad_masked {
                    larp_shader::emit::translate_quad_masked(c)
                } else {
                    larp_shader::emit::translate(c)
                }
            })
        };
        match &prune {
            Some(p) => larp_shader::emit::with_pruned_outputs(Arc::clone(p), run),
            None => run(),
        }
        .map_err(|e| e.to_string())
    })
}

/// Wave-pin compute retry variant (`LARP_WAVE_PIN_RETRY`): either without the
/// redundant `[WaveSize(N)]` pin (`unpinned == true`) or in exact 32-lane wave
/// forms (`unpinned == false`), isolated under its own converter id.
pub(crate) fn host_shader_wave_retry(
    container: &[u8],
    unpinned: bool,
) -> Result<(HostShader, bool), String> {
    let id = if unpinned {
        "shader-unpinned.dxil"
    } else {
        "shader-host-wave32.dxil"
    };
    translation(container, id, move |c| {
        larp_shader::emit::translate_wave_retry(c, unpinned).map_err(|e| e.to_string())
    })
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<(HostShader, bool), String> {
    translation_keyed(container, id, None, translate)
}

fn translation_keyed(
    container: &[u8],
    id: &'static str,
    more: Option<&[u8]>,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<(HostShader, bool), String> {
    match CACHE.get() {
        Some(cache) => {
            let mut rules = larp_shader::emit::rules_for(container);
            if let Some(more) = more {
                let mut h = blake3::Hasher::new();
                h.update(&rules);
                h.update(more);
                rules = *h.finalize().as_bytes();
            }
            cached(
                cache,
                id,
                build(),
                larp_shader::emit::host_uses_wave32(),
                larp_shader::emit::differs_by_diagnostics(container),
                &rules,
                container,
                translate,
            )
        }
        None => translate(container).map(|shader| (shader, false)),
    }
}

/// Version 1 did not distinguish translations made for 32-lane hosts.
const SHADER_CACHE_VERSION: u32 = 2;
/// Maximum encoded shader bytes queued for background disk persistence before
/// overflow entries skip disk persistence instead of stalling compiler threads.
const SHADER_WRITER_CAP_BYTES: usize = 128 << 20;

struct WriteJob {
    cache: Cache,
    path: PathBuf,
    bytes: Arc<[u8]>,
    replace: bool,
}

#[derive(Default)]
struct WriterState {
    pending: HashMap<PathBuf, Arc<[u8]>>,
    queue: VecDeque<WriteJob>,
    queued_bytes: usize,
    in_flight: usize,
    closed: bool,
    #[cfg(test)]
    paused: bool,
}

struct WriterShared {
    state: Mutex<WriterState>,
    work: Condvar,
    drained: Condvar,
}

struct ShaderCacheWriter {
    shared: Arc<WriterShared>,
    cap_bytes: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ShaderCacheWriter {
    fn start(cap_bytes: usize) -> Option<Self> {
        Self::start_inner(cap_bytes, false)
    }

    #[cfg(test)]
    fn start_paused(cap_bytes: usize) -> Self {
        Self::start_inner(cap_bytes, true).expect("spawn test shader cache writer")
    }

    fn start_inner(cap_bytes: usize, #[allow(unused_variables)] paused: bool) -> Option<Self> {
        let state = WriterState {
            #[cfg(test)]
            paused,
            ..WriterState::default()
        };
        let shared = Arc::new(WriterShared {
            state: Mutex::new(state),
            work: Condvar::new(),
            drained: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("larp-shader-cache-writer".into())
            .spawn(move || Self::run(worker_shared));
        match thread {
            Ok(handle) => Some(Self {
                shared,
                cap_bytes,
                thread: Some(handle),
            }),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "shader cache: background writer thread did not start; translations stay in memory"
                );
                None
            }
        }
    }

    fn run(shared: Arc<WriterShared>) {
        static WRITE_FAILED_LOGGED: AtomicBool = AtomicBool::new(false);
        loop {
            let job = {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    #[cfg(test)]
                    if state.paused && !state.closed {
                        state = shared.work.wait(state).unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    if let Some(job) = state.queue.pop_front() {
                        break Some(job);
                    }
                    if state.closed {
                        break None;
                    }
                    state = shared.work.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            };
            let Some(job) = job else {
                break;
            };
            if let Err(e) = job.cache.write_atomic(&job.path, &job.bytes, job.replace)
                && !WRITE_FAILED_LOGGED.swap(true, Ordering::Relaxed)
            {
                tracing::warn!(
                    error = %e,
                    path = %job.path.display(),
                    "shader cache: background write failed (said once)"
                );
            }
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state
                .pending
                .get(&job.path)
                .is_some_and(|cur| Arc::ptr_eq(cur, &job.bytes))
            {
                state.pending.remove(&job.path);
            }
            state.queued_bytes = state.queued_bytes.saturating_sub(job.bytes.len());
            state.in_flight -= 1;
            if state.in_flight == 0 {
                shared.drained.notify_all();
            }
        }
    }

    fn lookup_pending(&self, path: &Path) -> Option<Arc<[u8]>> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .get(path)
            .cloned()
    }

    fn enqueue(&self, cache: Cache, path: PathBuf, bytes: Arc<[u8]>, replace: bool) -> bool {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return false;
        }
        if !replace && state.pending.contains_key(&path) {
            return true;
        }
        let len = bytes.len();
        if state.queued_bytes > 0 && state.queued_bytes.saturating_add(len) > self.cap_bytes {
            return false;
        }
        state.pending.insert(path.clone(), Arc::clone(&bytes));
        state.queued_bytes = state.queued_bytes.saturating_add(len);
        state.in_flight += 1;
        state.queue.push_back(WriteJob {
            cache,
            path,
            bytes,
            replace,
        });
        self.shared.work.notify_one();
        true
    }

    fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.in_flight > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .shared
                .drained
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    #[cfg(test)]
    fn set_paused(&self, paused: bool) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.paused = paused;
        if !paused {
            self.shared.work.notify_all();
        }
    }
}

impl Drop for ShaderCacheWriter {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            {
                state.paused = false;
            }
            state.closed = true;
            self.shared.work.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

static WRITER: OnceLock<Option<ShaderCacheWriter>> = OnceLock::new();

fn writer() -> Option<&'static ShaderCacheWriter> {
    WRITER
        .get_or_init(|| ShaderCacheWriter::start(SHADER_WRITER_CAP_BYTES))
        .as_ref()
}

/// Waits up to `timeout` for queued background shader-cache writes to finish.
/// Returns `true` when drained or if no background writer was ever started.
pub(crate) fn flush_pending(timeout: Duration) -> bool {
    match WRITER.get().and_then(|w| w.as_ref()) {
        Some(w) => w.flush(timeout),
        None => true,
    }
}

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`larp_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<(HostShader, bool), String> {
    cached_with_writer(cache, writer(), id, build, wave32, diagnostics, rules, container, translate)
}

#[allow(clippy::too_many_arguments)]
fn cached_with_writer(
    cache: &Cache,
    writer: Option<&ShaderCacheWriter>,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<(HostShader, bool), String> {
    let wave_byte = [u8::from(wave32)];
    let diag_byte = [u8::from(diagnostics)];
    let key = CacheKey::from_parts_slices(
        id,
        SHADER_CACHE_VERSION,
        &[build, &wave_byte, &diag_byte, rules, container],
    );
    let path = cache.path_for(&key);

    if let Some(bytes) = writer.and_then(|w| w.lookup_pending(&path))
        && let Some(shader) = decode(&bytes)
    {
        HITS.fetch_add(1, Ordering::Relaxed);
        tracing::trace!(path = %path.display(), "shader cache: from pending write queue");
        return Ok((shader, true));
    }

    let mut replace = false;
    let disk = {
        let _zone = larp_tracy::zone!("shader cache: read");
        cache.read_bytes(&path)
    };
    if let Some(bytes) = disk {
        if let Some(shader) = decode(&bytes) {
            HITS.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: from the cache");
            return Ok((shader, true));
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
        replace = true;
    }

    // Translate in memory and return directly without writing or reading back on
    // the compiler worker thread (eliminates Windows Defender scan stalls on miss).
    let shader = translate(container)?;
    MISSES.fetch_add(1, Ordering::Relaxed);
    let encoded: Arc<[u8]> = {
        let _zone = larp_tracy::zone!("shader cache: encode");
        Arc::from(encode(&shader))
    };
    let queued = writer.is_some_and(|w| w.enqueue(cache.clone(), path.clone(), encoded, replace));
    if queued {
        tracing::trace!(path = %path.display(), "shader cache: translated and queued for background write");
    } else {
        static SKIPPED_LOGGED: AtomicBool = AtomicBool::new(false);
        if !SKIPPED_LOGGED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                cap_mb = SHADER_WRITER_CAP_BYTES >> 20,
                "shader cache: background writer unavailable or full; returning translated shader without disk persistence (said once)"
            );
        }
    }
    Ok((shader, queued))
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
    })
}

#[cfg(test)]
#[path = "../../larp-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use larp_shader::emit::{self, host::Host};

    let _counts = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        let (shader, persisted) = cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation");
        assert!(persisted);
        shader
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");
    assert!(flush_pending(Duration::from_secs(10)), "background shader cache writer drained");

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    assert!(flush_pending(Duration::from_secs(10)));
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[cfg(test)]
#[test]
fn scoped_rules_invalidation_preserves_unaffected_cache_entries() {
    use std::sync::atomic::AtomicUsize;

    let _counts = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-scoped-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open scoped cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    };

    let build_digest = [0xAAu8; 32];
    let containers: [&[u8]; 4] = [
        b"bucket-rayquery",
        b"bucket-alike",
        b"bucket-own-bits",
        b"bucket-plain",
    ];
    let base_rules: [[u8; 32]; 4] = [[1u8; 32], [2u8; 32], [3u8; 32], [0u8; 32]];

    let run_pass = |rules: &[[u8; 32]; 4]| -> usize {
        let misses = AtomicUsize::new(0);
        for (i, &c) in containers.iter().enumerate() {
            let tag = i as u8;
            let (got, persisted) = cached(&cache, "shader.dxil", &build_digest, true, false, &rules[i], c, |_| {
                misses.fetch_add(1, Ordering::Relaxed);
                Ok(stub(tag))
            })
            .expect("cached lookup");
            assert!(persisted);
            assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
        }
        misses.load(Ordering::Relaxed)
    };

    // Cold pass: all 4 entries miss.
    assert_eq!(run_pass(&base_rules), 4);
    // Warm pass: all 4 hit on disk.
    assert_eq!(run_pass(&base_rules), 0);

    // Independent change in each scoped bucket invalidates only that 1 entry; 3 remain warm.
    for bucket in 0..3 {
        let mut mutated = base_rules;
        mutated[bucket][0] ^= 0xFF;
        assert_eq!(run_pass(&mutated), 1, "bucket {bucket} flip must miss exactly 1 entry");
        // Immediate replay with the mutated rules is 100% warm again.
        assert_eq!(run_pass(&mutated), 0);
    }

    // Aux-only edit leaves both `build_digest` and `rules` unchanged: 0 misses.
    assert_eq!(run_pass(&base_rules), 0);

    // Without an open global cache, `translation()` reports `persisted = false`
    // and never mutates `HITS`/`MISSES`.
    let before = counts();
    assert!(!is_available());
    let (uncached, persisted) =
        translation(b"uncached-entry", "shader.dxil", |_| Ok(stub(9))).expect("uncached translate");
    assert!(!persisted);
    assert_eq!(uncached.dxil, vec![0x44, 0x58, 0x42, 0x43, 9]);
    assert_eq!(counts(), before);

    assert!(flush_pending(Duration::from_secs(10)));
    std::fs::remove_dir_all(dir).expect("remove test scoped cache");
}

#[test]
fn host_emit_flags_and_switches_each_change_cache_key() {
    let digest = |f: HostEmitFlags| {
        let mut h = blake3::Hasher::new();
        f.feed(&mut h);
        *h.finalize().as_bytes()
    };
    let base = HostEmitFlags {
        host_is_amd: false,
        host_is_amd_rdna4: false,
        amd_strict_fp: false,
        classifier_uint: false,
        compute_wave32: false,
        mesh_wave32: false,
        w32_barrier_opt: false,
        plain_ints: false,
        share_rayquery: false,
        mesh_early_outputs: false,
        cfg_flow_opt: false,
        mesh_output_prune: false,
        interp_rows: false,
        lds_negated_add_cas: false,
        lds_pairs: false,
        rdna_float: 0,
    };
    let base_d = digest(base);
    let flips: [(&str, fn(&mut HostEmitFlags)); 16] = [
        ("host_is_amd", |f| f.host_is_amd = true),
        ("host_is_amd_rdna4", |f| f.host_is_amd_rdna4 = true),
        ("amd_strict_fp", |f| f.amd_strict_fp = true),
        ("classifier_uint", |f| f.classifier_uint = true),
        ("compute_wave32", |f| f.compute_wave32 = true),
        ("mesh_wave32", |f| f.mesh_wave32 = true),
        ("w32_barrier_opt", |f| f.w32_barrier_opt = true),
        ("plain_ints", |f| f.plain_ints = true),
        ("share_rayquery", |f| f.share_rayquery = true),
        ("mesh_early_outputs", |f| f.mesh_early_outputs = true),
        ("cfg_flow_opt", |f| f.cfg_flow_opt = true),
        ("mesh_output_prune", |f| f.mesh_output_prune = true),
        ("interp_rows", |f| f.interp_rows = true),
        ("lds_negated_add_cas", |f| f.lds_negated_add_cas = true),
        ("lds_pairs", |f| f.lds_pairs = true),
        ("rdna_float", |f| f.rdna_float = 0x2d),
    ];
    for (name, flip) in flips {
        let mut mutated = base;
        flip(&mut mutated);
        assert_ne!(digest(mutated), base_d, "flag {name} must perturb shader cache key");
    }
    for required in [
        "LARP_HOST_FLOAT",
        "LARP_RDNA_FLOAT",
        "LARP_AMD_FAST_FP",
        "LARP_CLASSIFIER_UINT",
        "LARP_COMPUTE_WAVE32",
        "LARP_W32_BARRIER_OPT",
        "LARP_PLAIN_INTS",
        "LARP_FMA_SPLIT",
        "LARP_CFG_FLOW_OPT",
        "LARP_INTERP_ROWS",
        "LARP_LDS_NEGATED_ADD_CAS",
        "LARP_LDS_PAIRS",
        "LARP_MESH_EARLY_OUTPUTS",
        "LARP_MESH_OUTPUT_PRUNE",
    ] {
        assert!(
            larp_shader::SWITCHES.contains(&required),
            "larp_shader::SWITCHES missing {required}"
        );
    }

    // `feed_heap_nonuniform_key(None)` hashes zero bytes (no churn on RDNA 3/3.5/4,
    // NVIDIA, Intel); `Some(...)` perturbs the key cleanly on RDNA 2 or override.
    let with_nonuniform = |value: Option<&str>| {
        let mut h = blake3::Hasher::new();
        base.feed(&mut h);
        feed_heap_nonuniform_key(&mut h, value);
        *h.finalize().as_bytes()
    };
    assert_eq!(with_nonuniform(None), base_d, "None must leave cache key byte-for-byte identical");
    let rdna2_d = with_nonuniform(Some("3e28ebd6128bd351"));
    let extra_d = with_nonuniform(Some("3e28ebd6128bd351,3e7c51f5a390d0f0"));
    assert_ne!(rdna2_d, base_d, "RDNA 2 non-uniform key must perturb shader cache key");
    assert_ne!(extra_d, rdna2_d, "distinct non-uniform program lists must isolate cache keys");
}

#[cfg(test)]
#[test]
fn mesh_depth_only_variant_is_isolated_from_normal_and_quad_on_disk() {
    use std::sync::atomic::AtomicUsize;

    let _counts = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-mesh-depth-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open variant cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Ms,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    };

    let build_digest = [0x55u8; 32];
    let rules = [0x11u8; 32];
    let container = b"same-mesh-container-bytes";
    let misses = AtomicUsize::new(0);
    for (id, tag) in [
        ("shader.dxil", 1u8),
        ("shader-quad-mask.dxil", 2u8),
        ("shader-mesh-depth.dxil", 3u8),
    ] {
        let (got, persisted) = cached(&cache, id, &build_digest, true, false, &rules, container, |_| {
            misses.fetch_add(1, Ordering::Relaxed);
            Ok(stub(tag))
        })
        .expect("cold variant lookup");
        assert!(persisted);
        assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
    }
    assert_eq!(misses.load(Ordering::Relaxed), 3);

    // Replaying every variant hits its own isolated on-disk entry with 0 misses.
    for (id, tag) in [
        ("shader.dxil", 1u8),
        ("shader-quad-mask.dxil", 2u8),
        ("shader-mesh-depth.dxil", 3u8),
    ] {
        let (got, persisted) = cached(&cache, id, &build_digest, true, false, &rules, container, |_| {
            panic!("variant {id} should have hit disk cache");
        })
        .expect("warm variant lookup");
        assert!(persisted);
        assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
    }
    assert!(flush_pending(Duration::from_secs(10)));
    std::fs::remove_dir_all(dir).expect("remove test variant cache");
}

#[cfg(test)]
#[test]
fn miss_returns_in_memory_without_disk_readback_then_persists_in_background() {
    use std::sync::atomic::AtomicUsize;

    let _counts = COUNTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-async-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open async shader cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag, 0xAA, 0xBB, 0xCC],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    };

    let build_digest = [0x77u8; 32];
    let rules = [0x22u8; 32];
    let container = b"async-writeback-container";
    let key = CacheKey::from_parts_slices(
        "shader.dxil",
        SHADER_CACHE_VERSION,
        &[&build_digest, &[1u8], &[0u8], &rules, container],
    );
    let path = cache.path_for(&key);

    let writer = ShaderCacheWriter::start_paused(SHADER_WRITER_CAP_BYTES);
    let calls = AtomicUsize::new(0);
    let before = counts();

    // 1. Cold miss: returns translated HostShader immediately in memory while
    //    the background writer is still paused (ZERO disk write / read-back on caller).
    let (cold, persisted) = cached_with_writer(
        &cache,
        Some(&writer),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        container,
        |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(stub(1))
        },
    )
    .expect("cold async lookup");
    assert!(persisted);
    assert_eq!(cold.dxil, stub(1).dxil);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(counts(), (before.0, before.1 + 1));
    assert!(
        !path.exists(),
        "miss must not synchronously write or read back from disk on the compiler thread"
    );
    assert!(writer.lookup_pending(&path).is_some());

    // 2. Immediate repeat before disk flush hits the in-memory pending queue.
    let (pending_hit, persisted) = cached_with_writer(
        &cache,
        Some(&writer),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        container,
        |_| panic!("pending entry must not re-translate"),
    )
    .expect("pending queue hit");
    assert!(persisted);
    assert_eq!(pending_hit.dxil, stub(1).dxil);
    assert_eq!(counts(), (before.0 + 1, before.1 + 1));

    // 3. Unpause background writer and wait for drain: entry reaches disk and leaves pending.
    writer.set_paused(false);
    assert!(writer.flush(Duration::from_secs(5)));
    assert!(path.is_file(), "background writer must persist entry to disk");
    assert!(writer.lookup_pending(&path).is_none());

    // 4. Subsequent lookup hits the persisted file on disk with zero re-translation.
    let (disk_hit, persisted) = cached_with_writer(
        &cache,
        Some(&writer),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        container,
        |_| panic!("disk entry must not re-translate"),
    )
    .expect("disk cache hit");
    assert!(persisted);
    assert_eq!(disk_hit.dxil, stub(1).dxil);
    assert_eq!(counts(), (before.0 + 2, before.1 + 1));

    // 5. Corrupt file on disk self-heals via in-memory translate + background replacement.
    std::fs::write(&path, b"corrupt-bytes").expect("corrupt entry");
    let (repaired, persisted) = cached_with_writer(
        &cache,
        Some(&writer),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        container,
        |_| Ok(stub(2)),
    )
    .expect("corrupt entry self-heal");
    assert!(persisted);
    assert_eq!(repaired.dxil, stub(2).dxil);
    assert!(writer.flush(Duration::from_secs(5)));
    let (after_repair, persisted) = cached_with_writer(
        &cache,
        Some(&writer),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        container,
        |_| panic!("repaired entry must hit on disk"),
    )
    .expect("repaired disk hit");
    assert!(persisted);
    assert_eq!(after_repair.dxil, stub(2).dxil);

    // 6. Memory cap overflow safely skips disk persistence without blocking or losing HostShader.
    let tiny_writer = ShaderCacheWriter::start_paused(32);
    let (first_over, p1) = cached_with_writer(
        &cache,
        Some(&tiny_writer),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        b"cap-first",
        |_| Ok(stub(3)),
    )
    .expect("first entry admitted when queue empty");
    assert!(p1, "first entry admitted when queue is empty even if larger than cap");
    assert_eq!(first_over.dxil, stub(3).dxil);
    let (second_over, p2) = cached_with_writer(
        &cache,
        Some(&tiny_writer),
        "shader.dxil",
        &build_digest,
        true,
        false,
        &rules,
        b"cap-second",
        |_| Ok(stub(4)),
    )
    .expect("overflow entry still returns HostShader in memory");
    assert!(!p2, "overflow entry must report persisted=false when writer cap is full");
    assert_eq!(second_over.dxil, stub(4).dxil);
    drop(tiny_writer);
    drop(writer);
    std::fs::remove_dir_all(dir).expect("remove test async cache");
}
