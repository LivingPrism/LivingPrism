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

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use larp_pipeline::{Cache, Converter};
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
    w32_barrier_opt: bool,
    plain_ints: bool,
    share_rayquery: bool,
}

impl HostEmitFlags {
    fn current() -> Self {
        Self {
            host_is_amd: larp_shader::emit::host_is_amd(),
            host_is_amd_rdna4: larp_shader::emit::host_is_amd_rdna4(),
            amd_strict_fp: larp_shader::emit::amd_strict_fp(),
            classifier_uint: larp_shader::emit::classifier_uint_enabled(),
            compute_wave32: larp_shader::emit::compute_wave32_enabled(),
            w32_barrier_opt: larp_shader::emit::w32_barrier_opt(),
            plain_ints: larp_shader::emit::plain_ints_enabled(),
            share_rayquery: larp_shader::emit::share_rayquery_enabled(),
        }
    }

    fn feed(self, hash: &mut blake3::Hasher) {
        hash.update(&[
            u8::from(self.host_is_amd),
            u8::from(self.host_is_amd_rdna4),
            u8::from(self.amd_strict_fp),
            u8::from(self.classifier_uint),
            u8::from(self.compute_wave32),
            u8::from(self.w32_barrier_opt),
            u8::from(self.plain_ints),
            u8::from(self.share_rayquery),
        ]);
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

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<(HostShader, bool), String> {
    match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            larp_shader::emit::host_uses_wave32(),
            larp_shader::emit::differs_by_diagnostics(container),
            &larp_shader::emit::rules_for(container),
            container,
            translate,
        ),
        None => translate(container).map(|shader| (shader, false)),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        2
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = larp_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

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
    let input = [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = larp_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok((shader, true));
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container).map(|shader| (shader, false))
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

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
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
        w32_barrier_opt: false,
        plain_ints: false,
        share_rayquery: false,
    };
    let base_d = digest(base);
    let flips: [(&str, fn(&mut HostEmitFlags)); 8] = [
        ("host_is_amd", |f| f.host_is_amd = true),
        ("host_is_amd_rdna4", |f| f.host_is_amd_rdna4 = true),
        ("amd_strict_fp", |f| f.amd_strict_fp = true),
        ("classifier_uint", |f| f.classifier_uint = true),
        ("compute_wave32", |f| f.compute_wave32 = true),
        ("w32_barrier_opt", |f| f.w32_barrier_opt = true),
        ("plain_ints", |f| f.plain_ints = true),
        ("share_rayquery", |f| f.share_rayquery = true),
    ];
    for (name, flip) in flips {
        let mut mutated = base;
        flip(&mut mutated);
        assert_ne!(digest(mutated), base_d, "flag {name} must perturb shader cache key");
    }
    for required in [
        "LARP_HOST_FLOAT",
        "LARP_AMD_FAST_FP",
        "LARP_CLASSIFIER_UINT",
        "LARP_COMPUTE_WAVE32",
        "LARP_W32_BARRIER_OPT",
        "LARP_PLAIN_INTS",
        "LARP_FMA_SPLIT",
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
    std::fs::remove_dir_all(dir).expect("remove test variant cache");
}
