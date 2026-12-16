//! Ray Reconstruction (`NVSDK_NGX_Feature_SuperSamplingDenoising = 13`) in place of
//! Super Resolution when `LARP_DLSS_RR=1` / `LARP_RR=1` or `settings.ini` enables
//! `ray_reconstruction`. Works with NVIDIA DLSS-RR, Dani-RR, and AMD FSR-RR via
//! OptiScaler's NGX `SuperSamplingDenoising` interface.
//!
//! Converts the title's G-buffer targets into linear diffuse albedo (`RGBA16F`),
//! integrated specular albedo (`RGBA16F`, `EnvBRDFApprox2`), and world-space normals + linear
//! roughness (`RGBA16F`, decoded from 24-bit octahedral normals and `1 - gloss`). Falls back to
//! Super Resolution transparently on any frame whose G-buffer or HDR input is absent.

mod convert;
pub(crate) mod gbuffer;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_TEXTURE2D, ID3D12Resource};
use windows::core::Interface;

use crate::barriers::{Texture, record_textures};
use crate::host::HostList;
use crate::resource::HostTexture;

pub const BUILT_IN: &str = "pass:29/28/28/28/34/28,albedo:0,specular:2f0sq,normals:1oct24,roughness:1gloss";

const FFX_HDR: u32 = 1 << 0;
const FRESH_FRAMES: u64 = 4;
const GIVE_UP_AFTER: u64 = 30;

/// Override from `settings.rs`: 0 = unset (use env), 1 = off, 2 = on.
static ASKED_OVERRIDE: AtomicU8 = AtomicU8::new(0);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
static LAST_TAKEN: AtomicU8 = AtomicU8::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static HIT: Mutex<Option<(usize, u64)>> = Mutex::new(None);
static VIEW: Mutex<Option<View>> = Mutex::new(None);

fn parse_env_flag(raw: &str) -> Option<bool> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("1")
        || t.eq_ignore_ascii_case("on")
        || t.eq_ignore_ascii_case("true")
        || t.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if t.eq_ignore_ascii_case("0")
        || t.eq_ignore_ascii_case("off")
        || t.eq_ignore_ascii_case("false")
        || t.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

fn env_flag(name: &str) -> Option<bool> {
    let v = std::env::var(name).ok()?;
    parse_env_flag(&v)
}

fn env_asked_from(dlss_rr: Option<&str>, larp_rr: Option<&str>, darner_rr: Option<&str>) -> bool {
    dlss_rr
        .and_then(parse_env_flag)
        .or_else(|| larp_rr.and_then(parse_env_flag))
        .or_else(|| darner_rr.and_then(parse_env_flag))
        .unwrap_or(false)
}

/// Sets whether Ray Reconstruction is requested (`None` restores the env default).
/// Explicitly toggling RR back on (`Some(true)`) clears any prior `GIVEN_UP` latch
/// so the user can retry after fixing runtime/config issues in F10.
pub fn ask(on: Option<bool>) {
    let code = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    ASKED_OVERRIDE.store(code, Relaxed);
    if on == Some(true) {
        FAILED_IN_A_ROW.store(0, Relaxed);
        GIVEN_UP.store(false, Relaxed);
    }
    if !asked() {
        release_targets();
    }
}

/// Records whether NGX `SuperSamplingDenoising` is available on the active runtime.
pub(crate) fn set_available(yes: bool) {
    AVAILABLE.store(yes, Relaxed);
}

/// Whether NGX `SuperSamplingDenoising` is available (DLSS-RR, Dani-RR, or AMD FSR-RR).
pub fn available() -> bool {
    AVAILABLE.load(Relaxed)
}

/// Whether the user requested Ray Reconstruction via settings or `LARP_DLSS_RR` / `LARP_RR` / `DARNER_RR`.
pub fn asked() -> bool {
    match ASKED_OVERRIDE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            static ENV: OnceLock<bool> = OnceLock::new();
            *ENV.get_or_init(|| {
                let dlss_rr = std::env::var("LARP_DLSS_RR").ok();
                let larp_rr = std::env::var("LARP_RR").ok();
                let darner_rr = std::env::var("DARNER_RR").ok();
                env_asked_from(dlss_rr.as_deref(), larp_rr.as_deref(), darner_rr.as_deref())
            })
        }
    }
}

/// Fast-path gate checked by `draw.rs` (single relaxed atomic check when off).
#[inline]
pub(crate) fn ready() -> bool {
    asked() && available() && !GIVEN_UP.load(Relaxed)
}

/// Whether Ray Reconstruction is ready and handled the most recent upscale dispatch.
pub fn active() -> bool {
    ready() && LAST_TAKEN.load(Relaxed) == 2
}

pub fn status() -> String {
    if !available() {
        return "Unavailable (NGX SuperSamplingDenoising missing; requires Dani-RR / FSR-RR or nvngx_dlssd.dll).".to_owned();
    }
    if GIVEN_UP.load(Relaxed) {
        return "Fell back to Super Resolution after driver refusals.".to_owned();
    }
    if !asked() {
        return "Off (Super Resolution active).".to_owned();
    }
    let used = USED.load(Relaxed);
    let fell = FELL_BACK.load(Relaxed);
    if used > 0 {
        format!("Active ({used} upscalings, {fell} SR fallbacks).")
    } else {
        "On (waiting for G-buffer pass).".to_owned()
    }
}

pub(crate) fn preset() -> u32 {
    static PRESET: OnceLock<u32> = OnceLock::new();
    *PRESET.get_or_init(|| {
        let raw = std::env::var("LARP_RR_PRESET").unwrap_or_default();
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => 0,
            "a" => 1,
            "b" => 2,
            "c" => 3,
            "d" => 4,
            "e" => 5,
            "f" => 6,
            "g" => 7,
            "j" => 10,
            "k" => 11,
            "l" => 12,
            "m" => 13,
            _ => 6,
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Roughness {
    Packed,
    Slot(usize),
    Gloss(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Normals {
    Plain,
    Oct24,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Specular {
    Albedo,
    F0,
    F0Squared,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Map {
    pub pass: Vec<u32>,
    pub albedo: usize,
    pub specular: usize,
    pub specular_kind: Specular,
    pub normals: usize,
    pub normals_kind: Normals,
    pub roughness: Roughness,
    pub specular_motion: Option<usize>,
}

fn slot_and_suffix(key: &str, value: &str) -> Result<(usize, String), String> {
    let digits = value.chars().take_while(char::is_ascii_digit).count();
    let slot = value[..digits].parse::<usize>().map_err(|_| format!("{key}: `{value}` is not a slot number"))?;
    Ok((slot, value[digits..].trim().to_ascii_lowercase()))
}

impl Map {
    pub(crate) fn parse(spec: &str) -> Result<Map, String> {
        let mut pass = None;
        let (mut albedo, mut specular, mut normals, mut roughness, mut specular_motion) = (None, None, None, None, None);
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part.split_once(':').ok_or_else(|| format!("`{part}` is not key:value"))?;
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            let plain = |v: &str| match slot_and_suffix(&key, v)? {
                (n, s) if s.is_empty() => Ok(n),
                (_, s) => Err(format!("{key}: `{s}` after the slot means nothing here")),
            };

            match key.as_str() {
                "pass" => {
                    let formats = value
                        .split('/')
                        .map(|f| match f.trim() {
                            "_" => Ok(0),
                            f => f.parse::<u32>().map_err(|_| format!("pass: `{f}` is not a format number")),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    pass = Some(formats);
                }
                "albedo" => albedo = Some(plain(value)?),
                "specular" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Specular::Albedo,
                        "f0" => Specular::F0,
                        "f0sq" => Specular::F0Squared,
                        _ => return Err(format!("specular: `{s}` is not f0 or f0sq")),
                    };
                    specular = Some((n, kind));
                }
                "normals" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Normals::Plain,
                        "oct24" => Normals::Oct24,
                        _ => return Err(format!("normals: `{s}` is not oct24")),
                    };
                    normals = Some((n, kind));
                }
                "roughness" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    if !matches!(s.as_str(), "" | "a" | "gloss") {
                        return Err(format!("roughness: `{s}` is not a or gloss"));
                    }
                    roughness = Some((n, s));
                }
                "specmv" => specular_motion = Some(plain(value)?),
                _ => return Err(format!("unknown key `{key}`")),
            }
        }
        let missing = |name: &str| format!("no {name}");
        let pass = pass.ok_or_else(|| missing("pass"))?;
        let albedo = albedo.ok_or_else(|| missing("albedo"))?;
        let (specular, specular_kind) = specular.ok_or_else(|| missing("specular"))?;
        let (normals, normals_kind) = normals.ok_or_else(|| missing("normals"))?;
        let (rough_slot, how) = roughness.ok_or_else(|| missing("roughness"))?;
        let red_free = normals_kind == Normals::Oct24;
        let roughness = match (how.as_str(), rough_slot == normals) {
            ("a", true) if red_free => return Err(format!("roughness:{rough_slot}a conflicts with oct24 normals")),
            ("a", true) => Roughness::Packed,
            ("a", false) => return Err(format!("roughness:{rough_slot}a must match normals slot ({normals})")),
            (_, true) if !red_free => return Err(format!("roughness:{rough_slot} collides with plain normals")),
            ("gloss", _) => Roughness::Gloss(rough_slot),
            _ => Roughness::Slot(rough_slot),
        };
        let map = Map { pass, albedo, specular, specular_kind, normals, normals_kind, roughness, specular_motion };
        for (name, slot) in map.slots() {
            match map.pass.get(slot) {
                None => return Err(format!("{name}:{slot}: slot past pass length {}", map.pass.len())),
                Some(0) => return Err(format!("{name}:{slot}: null slot")),
                Some(&f) if typeless(f) => return Err(format!("{name}:{slot}: format {f} is typeless")),
                Some(_) => {}
            }
        }
        Ok(map)
    }

    pub(crate) fn slots(&self) -> Vec<(&'static str, usize)> {
        let mut slots = vec![("albedo", self.albedo), ("specular", self.specular), ("normals", self.normals)];
        if let Roughness::Slot(s) | Roughness::Gloss(s) = self.roughness {
            slots.push(("roughness", s));
        }
        if let Some(s) = self.specular_motion {
            slots.push(("specmv", s));
        }
        slots
    }

    pub(super) fn roughness_slot(&self) -> usize {
        match self.roughness {
            Roughness::Packed => self.normals,
            Roughness::Slot(s) | Roughness::Gloss(s) => s,
        }
    }

    pub(crate) fn converts(&self) -> bool {
        self.normals_kind != Normals::Plain
            || self.specular_kind != Specular::Albedo
            || matches!(self.roughness, Roughness::Gloss(_))
            || self.roughness_slot() == self.normals && self.roughness != Roughness::Packed
            || self.pass.get(self.albedo).is_some_and(|&f| srgb(f))
    }

    fn plain_normals_refused(&self, format: u32) -> Option<String> {
        (self.normals_kind == Normals::Plain && !matches!(format, 2 | 6 | 10))
            .then(|| format!("format {format} is not RGB16F, RGBA16F or RGBA32F"))
    }
}

pub(crate) fn map() -> Option<Result<&'static Map, String>> {
    static MAP: OnceLock<Option<Result<Map, String>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let raw = std::env::var("LARP_RR_GBUFFER")
            .or_else(|_| std::env::var("DARNER_RR_GBUFFER"))
            .ok();
        let spec = raw.as_deref().unwrap_or(BUILT_IN).trim();
        if spec.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(Map::parse(spec))
        }
    })
    .as_ref()
    .map(|r| r.as_ref().map_err(Clone::clone))
}

fn srgb(format: u32) -> bool {
    matches!(format, 29 | 72 | 75 | 78 | 91 | 93 | 99)
}

pub(crate) fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 83 | 90 | 92 | 94 | 97)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_world: [[f32; 4]; 4],
    pub position: [f32; 3],
    pub scale: [f32; 2],
}

impl View {
    pub(crate) fn of_constants(words: &[u32]) -> Option<View> {
        if words.len() < 51 {
            return None;
        }
        let w = |i: usize| f32::from_bits(words[i]);
        let block = |at: usize| -> [[f32; 4]; 4] { std::array::from_fn(|r| std::array::from_fn(|c| w(at + r * 4 + c))) };
        let (rotation, inverse) = (block(0), block(32));
        let dot = |a: &[f32; 4], b: &[f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let rotation_rows = (0..3).all(|i| {
            (0..3).all(|j| (dot(&rotation[i], &rotation[j]) - f32::from(u8::from(i == j))).abs() < 1e-3) && rotation[i][3] == 0.0
        });
        let no_translation = rotation[3] == [0.0, 0.0, 0.0, 1.0] && inverse[3] == [0.0, 0.0, 0.0, 1.0];
        let transposed = (0..3).all(|i| (0..3).all(|j| (rotation[i][j] - inverse[j][i]).abs() < 1e-4));
        let cross01 = [
            rotation[0][1] * rotation[1][2] - rotation[0][2] * rotation[1][1],
            rotation[0][2] * rotation[1][0] - rotation[0][0] * rotation[1][2],
            rotation[0][0] * rotation[1][1] - rotation[0][1] * rotation[1][0],
        ];
        let det = cross01[0] * rotation[2][0] + cross01[1] * rotation[2][1] + cross01[2] * rotation[2][2];
        let (sx, sy) = (w(16), w(21));
        if !(rotation_rows
            && no_translation
            && transposed
            && det > 0.5
            && sx.is_finite()
            && sx > 1e-4
            && sy.is_finite()
            && sy > 1e-4)
        {
            return None;
        }
        let scale = [sx, sy];
        let position = [w(48), w(49), w(50)];
        if !position.iter().all(|p| p.is_finite()) {
            return None;
        }
        let mut world_to_view = rotation;
        // Row-vector convention (`v_row * M`): row 3 holds `-pos * R` so `[pos, 1] * WTV == [0, 0, 0, 1]`.
        for j in 0..3 {
            world_to_view[3][j] = -(position[0] * rotation[0][j] + position[1] * rotation[1][j] + position[2] * rotation[2][j]);
        }
        world_to_view[3][3] = 1.0;
        if !world_to_view[3].iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(View { world_to_view, view_to_world: inverse, position, scale })
    }
}

pub(crate) fn note_view(words: &[u32]) {
    if let Some(view) = View::of_constants(words) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(forward = ?view.view_to_world[2], position = ?view.position, "Ray Reconstruction: captured camera view");
        }
        *VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some(view);
    }
}

pub(crate) fn note_hit_distance(resource: usize) {
    *HIT.lock().unwrap_or_else(|e| e.into_inner()) = Some((resource, crate::queue::presented() + 1));
}

/// Whether `LARP_RR_<name>` (or `DARNER_RR_<name>`) turns a part of the
/// guides off: read once, as the environment is the launch's.
fn turned_off(cell: &OnceLock<bool>, larp: &str, darner: Option<&str>) -> bool {
    *cell.get_or_init(|| env_flag(larp).or_else(|| darner.and_then(env_flag)) == Some(false))
}

fn camera_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "LARP_RR_CAMERA", None)
}

fn translation_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "LARP_RR_TRANSLATION", None)
}

fn hit_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    turned_off(&OFF, "LARP_RR_HIT", Some("DARNER_RR_HIT"))
}

pub(crate) fn view() -> Option<View> {
    if camera_off() {
        return None;
    }
    let mut v = (*VIEW.lock().unwrap_or_else(|e| e.into_inner()))?;
    if translation_off() {
        v.world_to_view[3] = [0.0, 0.0, 0.0, 1.0];
    }
    Some(v)
}

pub(crate) fn switching(by_rr: bool) -> bool {
    let want = if by_rr { 2 } else { 1 };
    let last = LAST_TAKEN.load(Relaxed);
    last != 0 && last != want
}

pub(crate) fn took(by_rr: bool) {
    let want = if by_rr { 2 } else { 1 };
    let before = LAST_TAKEN.swap(want, Relaxed);
    if before != 0 && before != want {
        let switches = SWITCHES.fetch_add(1, Relaxed) + 1;
        if switches <= 10 || switches.is_multiple_of(100) {
            tracing::info!(
                switches,
                to = if by_rr { "Ray Reconstruction" } else { "Super Resolution" },
                "upscaler: switched denoiser"
            );
        }
    }
}

pub(crate) fn eval_succeeded() {
    FAILED_IN_A_ROW.store(0, Relaxed);
    USED.fetch_add(1, Relaxed);
}

pub(crate) fn creation_failed() {
    let _ = fallback("NGX could not create the Ray Reconstruction feature");
}

pub(crate) fn release_targets() {
    convert::release_targets();
}

pub(crate) fn eval_failed(code: u32) {
    let _ = fallback(&format!("NGX EvaluateFeature refused Ray Reconstruction ({code:#x})"));
    if FAILED_IN_A_ROW.fetch_add(1, Relaxed) + 1 >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!(
            "Ray Reconstruction: {GIVE_UP_AFTER} consecutive NGX refusals; falling back to Super Resolution for this run"
        );
    }
}

pub(crate) struct Guides {
    pub albedo: ID3D12Resource,
    pub specular: ID3D12Resource,
    pub normals: ID3D12Resource,
    pub roughness: Option<ID3D12Resource>,
    pub hit: Option<ID3D12Resource>,
    pub reactive: Option<ID3D12Resource>,
    pub specular_mv: Option<ID3D12Resource>,
    pub packed: bool,
    pub converted: bool,
    pub view: Option<View>,
    /// Enhanced Barrier restores for title-owned textures kept in `LAYOUT_SHADER_RESOURCE`
    /// through `EvaluateFeature` (`color`, `specular_mv`, and direct `!map.converts()` guides).
    /// Must be flushed on EVERY exit path after `take_frame`.
    pub post_eval_restore: Vec<Texture>,
    /// Submit-boundary restore slots paired with `DeferredCopyOp::SrvGuardEnter`
    /// for cross-list title-owned textures; flushed as `SrvGuardExit` after evaluation.
    pub post_eval_deferred: Vec<crate::host::DeferredSrvRestore>,
    _held: Vec<crate::resource::Held>,
}

fn fallback(why: &str) -> Option<Guides> {
    FELL_BACK.fetch_add(1, Relaxed);
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        tracing::warn!(
            used = USED.load(Relaxed),
            fell_back = FELL_BACK.load(Relaxed),
            "Ray Reconstruction: {why}; Super Resolution upscales this frame"
        );
        why.clone_into(&mut last);
    }
    None
}

fn prepared_texture(
    list: &mut HostList,
    resource: usize,
    name: &str,
    held: &mut Vec<crate::resource::Held>,
    least: [u32; 2],
) -> Result<(ID3D12Resource, Option<Arc<HostTexture>>), String> {
    let Some(pinned) = crate::resource::held_texture(resource) else {
        return Err(format!("{name}: texture released"));
    };
    let this = pinned.get();
    held.push(pinned);
    let Some(tex) = crate::dlss::input_resource(list, this) else {
        return Err(format!("{name}: no host copy"));
    };
    // SAFETY: live D3D12 resource.
    let desc = unsafe { tex.GetDesc() };
    if desc.Width < u64::from(least[0]) || desc.Height < least[1] {
        return Err(format!("{name} is {}x{}, smaller than render {}x{}", desc.Width, desc.Height, least[0], least[1]));
    }
    list.keep(&tex);
    let host_tex = crate::resource::host_copy_made(this);
    Ok((tex, host_tex))
}

pub(crate) fn take_frame(
    list: &mut HostList,
    render: [u32; 2],
    flags: u32,
    color: Option<(&ID3D12Resource, Option<&Arc<HostTexture>>, Option<u32>)>,
    want_reactive: bool,
) -> Option<Guides> {
    if !ready() {
        return None;
    }
    let map = match map() {
        None => return fallback("LARP_RR_GBUFFER=none disables G-buffer detection"),
        Some(Err(why)) => return fallback(&format!("LARP_RR_GBUFFER invalid: {why}")),
        Some(Ok(map)) => map,
    };
    if flags & FFX_HDR == 0 {
        return fallback("colour input is not HDR");
    }
    let now = crate::queue::presented() + 1;
    let bound = if let Some(bound) = gbuffer::latest_for(render) {
        bound
    } else if let Some(other) = gbuffer::latest() {
        return fallback(&format!(
            "G-buffer size {}x{} != render {}x{}",
            other.size[0], other.size[1], render[0], render[1]
        ));
    } else {
        return fallback(&format!("G-buffer {} not yet seen", gbuffer::pass_key(&map.pass)));
    };
    if now.saturating_sub(bound.frame) > FRESH_FRAMES {
        return fallback(&format!("G-buffer {} not bound in the last {FRESH_FRAMES} frames", gbuffer::pass_key(&map.pass)));
    }
    let mut held = Vec::new();
    let mut hit_tex: Option<(ID3D12Resource, Option<Arc<HostTexture>>)> = None;
    if !hit_off() {
        let noted = *HIT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((res, frame)) = noted
            && now.saturating_sub(frame) <= FRESH_FRAMES
            && let Ok((tex, host_tex)) = prepared_texture(list, res, "specular hit distance", &mut held, [1, 1])
            && matches!(unsafe { tex.GetDesc() }.Format.0 as u32, 41 | 54)
        {
            hit_tex = Some((tex, host_tex));
        }
    }
    let mut slot_tex = |list: &mut HostList, slot: usize, name: &str| -> Result<(ID3D12Resource, Option<Arc<HostTexture>>), String> {
        let &addr = bound.slots.get(slot).ok_or_else(|| format!("{name}: slot {slot} missing"))?;
        prepared_texture(list, addr, name, &mut held, render)
    };
    let view = view();
    // Validate `color` for `rr/convert.rs` reactive-mask SRV creation: skipped when
    // the title already supplies its own reactive mask, or if not a non-MSAA Texture2D
    // with a concrete (non-typeless) format.
    let color_for_reactive = if want_reactive {
        color.and_then(|(tex, host, title_fmt)| {
            // SAFETY: live D3D12 resource.
            let desc = unsafe { tex.GetDesc() };
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1 {
                return None;
            }
            let format = convert::resolve_concrete_color_format(desc.Format.0 as u32, title_fmt)?;
            Some(convert::ColorInput { texture: tex, host, format })
        })
    } else {
        None
    };

    if map.converts() {
        let mut cache: Vec<(usize, ID3D12Resource, Option<Arc<HostTexture>>)> = Vec::new();
        let mut get_slot = |list: &mut HostList, slot: usize, name: &str| -> Result<(ID3D12Resource, Option<Arc<HostTexture>>), String> {
            if let Some((_, t, h)) = cache.iter().find(|(s, _, _)| *s == slot) {
                return Ok((t.clone(), h.clone()));
            }
            let (t, h) = slot_tex(list, slot, name)?;
            cache.push((slot, t.clone(), h.clone()));
            Ok((t, h))
        };
        let (albedo_in, albedo_host) = match get_slot(list, map.albedo, "albedo") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let (normals_in, normals_host) = match get_slot(list, map.normals, "normals") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let (rough_in, rough_host) = match get_slot(list, map.roughness_slot(), "roughness") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let (specular_in, specular_host) = match get_slot(list, map.specular, "specular") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let inputs = [
            convert::Input { texture: &albedo_in, host: albedo_host.as_ref(), view_format: map.pass[map.albedo] },
            convert::Input { texture: &normals_in, host: normals_host.as_ref(), view_format: map.pass[map.normals] },
            convert::Input { texture: &rough_in, host: rough_host.as_ref(), view_format: map.pass[map.roughness_slot()] },
            convert::Input { texture: &specular_in, host: specular_host.as_ref(), view_format: map.pass[map.specular] },
        ];
        if let Some(why) = map.plain_normals_refused(convert::view_format(&inputs[1]).0 as u32) {
            return fallback(&format!("normals: {why}"));
        }
        let specular_mv_pair = map
            .specular_motion
            .and_then(|slot| slot_tex(list, slot, "specular motion vectors").ok())
            .filter(|(t, _)| matches!(unsafe { t.GetDesc() }.Format.0, 16 | 34));
        let hit_arg = hit_tex.as_ref().map(|(t, h)| (t, h.as_ref()));
        let (made, mut post_eval_restore, mut post_eval_deferred, deferred_post_eval_hosts) = match convert::record(
            list,
            render,
            convert::Kinds::of(map),
            &inputs,
            hit_arg,
            color_for_reactive.as_ref(),
            view,
        ) {
            Ok(m) => m,
            Err(why) => return fallback(&why),
        };
        // Guard `specular_mv` (and `color` if skipped for reactive SRV) before
        // `EvaluateFeature`, deferring their restore until after evaluation.
        let mut extra_before = Vec::new();
        let mut extra_deferred = Vec::new();
        let mut guard_extra = |tex: &ID3D12Resource, host_tex: &Arc<HostTexture>| {
            if post_eval_restore.iter().any(|b| b.resource == tex.as_raw())
                || deferred_post_eval_hosts.iter().any(|h| Arc::ptr_eq(h, host_tex))
                || extra_deferred.iter().any(|(h, _): &(Arc<HostTexture>, [u32; 6])| Arc::ptr_eq(h, host_tex))
            {
                return;
            }
            match convert::guard_title_input(list, tex, host_tex) {
                convert::TitleGuard::None => {}
                convert::TitleGuard::Inline([to_srv, back]) => {
                    extra_before.push(to_srv);
                    post_eval_restore.push(back);
                }
                convert::TitleGuard::Deferred(sub) => {
                    list.note_named_read(host_tex);
                    extra_deferred.push((Arc::clone(host_tex), sub));
                }
            }
        };
        if let Some((tex, Some(host_tex))) = &specular_mv_pair {
            guard_extra(tex, host_tex);
        }
        if color_for_reactive.is_none()
            && let Some((tex, Some(host_tex), _)) = color
        {
            guard_extra(tex, host_tex);
        }
        if !extra_deferred.is_empty() {
            let restore = crate::host::new_deferred_srv_restore();
            list.split_for_deferred_copy(crate::host::DeferredCopyOp::SrvGuardEnter {
                inputs: extra_deferred,
                restore: Arc::clone(&restore),
            });
            post_eval_deferred.push(restore);
        }
        if !extra_before.is_empty() {
            list.mark_gpu_work();
        }
        record_textures(&list.list, &extra_before);
        // The hit distance and reactive mask are made only where their input is.
        let convert::Outputs { albedo, specular, normals, hit, reactive } = made;
        return Some(Guides {
            albedo,
            specular,
            normals,
            roughness: None,
            hit,
            reactive,
            specular_mv: specular_mv_pair.map(|(t, _)| t),
            packed: true,
            converted: true,
            view,
            post_eval_restore,
            post_eval_deferred,
            _held: held,
        });
    }
    let (albedo, albedo_host) = match slot_tex(list, map.albedo, "albedo") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let (specular, specular_host) = match slot_tex(list, map.specular, "specular") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let (normals, normals_host) = match slot_tex(list, map.normals, "normals") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let roughness_pair = match map.roughness {
        Roughness::Packed => None,
        Roughness::Slot(s) | Roughness::Gloss(s) => match slot_tex(list, s, "roughness") {
            Ok(t) => Some(t),
            Err(why) => return fallback(&why),
        },
    };
    let specular_mv_pair = map.specular_motion.and_then(|s| slot_tex(list, s, "specular motion vectors").ok());
    let hit_pair = hit_tex.filter(|(t, _)| {
        // SAFETY: live texture.
        let desc = unsafe { t.GetDesc() };
        desc.Width >= u64::from(render[0]) && desc.Height >= render[1]
    });

    // Direct (unconverted) title guides: guard any written Enhanced Barrier
    // layouts into `LAYOUT_SHADER_RESOURCE` for `EvaluateFeature` and restore
    // them strictly after evaluation via `post_eval_restore` / `post_eval_deferred`.
    let mut direct_before = Vec::new();
    let mut post_eval_restore = Vec::new();
    let mut direct_deferred = Vec::new();
    let mut seen: Vec<*mut std::ffi::c_void> = Vec::with_capacity(7);
    let mut guard_direct = |tex: &ID3D12Resource, host: Option<&Arc<HostTexture>>| {
        let Some(host_tex) = host else { return };
        let raw = tex.as_raw();
        if seen.contains(&raw) {
            return;
        }
        seen.push(raw);
        match convert::guard_title_input(list, tex, host_tex) {
            convert::TitleGuard::None => {}
            convert::TitleGuard::Inline([to_srv, back]) => {
                direct_before.push(to_srv);
                post_eval_restore.push(back);
            }
            convert::TitleGuard::Deferred(sub) => {
                list.note_named_read(host_tex);
                direct_deferred.push((Arc::clone(host_tex), sub));
            }
        }
    };
    if let Some((tex, host, _)) = color {
        guard_direct(tex, host);
    }
    guard_direct(&albedo, albedo_host.as_ref());
    guard_direct(&specular, specular_host.as_ref());
    guard_direct(&normals, normals_host.as_ref());
    if let Some((tex, host)) = &roughness_pair {
        guard_direct(tex, host.as_ref());
    }
    if let Some((tex, host)) = &hit_pair {
        guard_direct(tex, host.as_ref());
    }
    if let Some((tex, host)) = &specular_mv_pair {
        guard_direct(tex, host.as_ref());
    }
    let mut post_eval_deferred = Vec::new();
    if !direct_deferred.is_empty() {
        let restore = crate::host::new_deferred_srv_restore();
        list.split_for_deferred_copy(crate::host::DeferredCopyOp::SrvGuardEnter {
            inputs: direct_deferred,
            restore: Arc::clone(&restore),
        });
        post_eval_deferred.push(restore);
    }
    if !direct_before.is_empty() {
        list.mark_gpu_work();
    }
    record_textures(&list.list, &direct_before);

    Some(Guides {
        albedo,
        specular,
        normals,
        roughness: roughness_pair.map(|(t, _)| t),
        hit: hit_pair.map(|(t, _)| t),
        reactive: None,
        specular_mv: specular_mv_pair.map(|(t, _)| t),
        packed: map.roughness == Roughness::Packed,
        converted: false,
        view,
        post_eval_restore,
        post_eval_deferred,
        _held: held,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_map_matches_default_gbuffer() {
        let map = Map::parse(BUILT_IN).unwrap();
        assert_eq!(map.pass, vec![29, 28, 28, 28, 34, 28]);
        assert_eq!((map.albedo, map.specular, map.normals), (0, 2, 1));
        assert_eq!((map.normals_kind, map.specular_kind, map.roughness), (Normals::Oct24, Specular::F0Squared, Roughness::Gloss(1)));
        assert!(map.converts());
        assert_eq!(map.roughness_slot(), 1);
    }

    #[test]
    fn env_precedence_prefers_larp_dlss_rr_then_larp_rr_then_darner_rr() {
        assert!(!env_asked_from(None, None, None));
        assert!(env_asked_from(Some("1"), Some("0"), Some("0")));
        assert!(!env_asked_from(Some("off"), Some("1"), Some("1")));
        assert!(env_asked_from(None, Some("on"), Some("0")));
        assert!(env_asked_from(None, None, Some("true")));
        assert!(env_asked_from(Some("yes"), Some("no"), None));
        assert!(!env_asked_from(Some("no"), Some("yes"), None));
        assert!(!env_asked_from(Some("invalid"), Some("0"), Some("1")));
    }

    #[test]
    fn map_parse_rejects_typeless_mapped_slots() {
        let bad = "pass:27/28/28/28/34/28,albedo:0,specular:2f0sq,normals:1oct24,roughness:1gloss";
        let err = Map::parse(bad).unwrap_err();
        assert!(err.contains("typeless"), "{err}");
    }

    #[test]
    fn ask_some_true_clears_given_up_latch() {
        GIVEN_UP.store(true, Relaxed);
        FAILED_IN_A_ROW.store(GIVE_UP_AFTER, Relaxed);
        ask(Some(true));
        assert!(!GIVEN_UP.load(Relaxed));
        assert_eq!(FAILED_IN_A_ROW.load(Relaxed), 0);
        ask(None);
    }

    #[test]
    fn switching_triggers_reset_only_when_changing_mode() {
        LAST_TAKEN.store(0, Relaxed);
        assert!(!switching(true) && !switching(false));
        took(false);
        assert!(!switching(false));
        assert!(switching(true));
        took(true);
        assert!(!switching(true));
        assert!(switching(false));
        LAST_TAKEN.store(0, Relaxed);
    }

    #[test]
    fn default_rr_preset_is_f() {
        assert_eq!(preset(), 6);
    }

    #[test]
    fn view_world_to_view_maps_camera_position_to_origin() {
        // 90-deg yaw rotation around Z: view_to_world rows, world_to_view = transpose.
        let r = [
            [0.0f32, -1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let inv = [
            [0.0f32, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let pos = [12.5f32, -34.25, 7.75];
        let mut words = vec![0u32; 51];
        for row in 0..4 {
            for col in 0..4 {
                words[row * 4 + col] = r[row][col].to_bits();
                words[32 + row * 4 + col] = inv[row][col].to_bits();
            }
        }
        words[16] = 1.0f32.to_bits();
        words[21] = 1.0f32.to_bits();
        words[48] = pos[0].to_bits();
        words[49] = pos[1].to_bits();
        words[50] = pos[2].to_bits();

        let view = View::of_constants(&words).expect("valid camera constants");
        let p = [pos[0], pos[1], pos[2], 1.0f32];
        let mut transformed = [0.0f32; 4];
        for j in 0..4 {
            transformed[j] = (0..4).map(|i| p[i] * view.world_to_view[i][j]).sum();
        }
        for (actual, expected) in transformed.iter().zip([0.0f32, 0.0, 0.0, 1.0]) {
            assert!((actual - expected).abs() < 1e-5, "got {transformed:?}");
        }

        // Reflection matrix (det == -1) must be rejected.
        let mut reflected = words.clone();
        reflected[10] = (-1.0f32).to_bits();
        reflected[32 + 10] = (-1.0f32).to_bits();
        assert!(View::of_constants(&reflected).is_none());

        // Degenerate/zero projection scale must be rejected.
        let mut zero_scale = words.clone();
        zero_scale[16] = 0.0f32.to_bits();
        assert!(View::of_constants(&zero_scale).is_none());

        // Non-finite translation overflow (`pos = MAX` -> `-pos * R` overflows) must be rejected.
        let mut huge_pos = words.clone();
        huge_pos[48] = f32::MAX.to_bits();
        huge_pos[49] = f32::MAX.to_bits();
        // Rotate by 45 deg so `pos[0]*r00 + pos[1]*r10` overflows to Inf.
        let c = std::f32::consts::FRAC_1_SQRT_2;
        for (idx, val) in [
            (0, c), (1, c), (4, -c), (5, c),
            (32, c), (33, -c), (36, c), (37, c),
        ] {
            huge_pos[idx] = val.to_bits();
        }
        assert!(View::of_constants(&huge_pos).is_none());
    }
}
