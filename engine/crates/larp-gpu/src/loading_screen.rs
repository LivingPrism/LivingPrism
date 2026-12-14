//! Custom 5-image `LivingPrism` loading screen slideshow and 20-second top-right
//! `"By LivingPrism"` attribution toast pill, rendered over the swap-chain back
//! buffer right after display planes and before the layer overlay.
//!
//! Zero-overhead guarantees (AMDNR Sacred Golden Rule):
//! - Once the loading screen fades out (`300 ms`) and the 20 s attribution pill
//!   finishes (`Done`), [`any_active`] is two relaxed atomic loads returning
//!   `false`: **0 locks, 0 barriers, 0 draw calls, `0.000 ms`, `0 MB` VRAM**
//!   for the entire rest of 3D gameplay.
//! - All 5 slide GPU textures are decoded & uploaded lazily via Windows WIC
//!   only when `CLoadingScreens` becomes active, and returned to the caller
//!   (`host::present` / `dlssfg::show`) so they are retired STRICTLY AFTER the
//!   present command list submits (`0 MB` VRAM kept in 3D gameplay).
//! - Both the slideshow and the pill support SDR (`R8G8B8A8_UNORM`) AND
//!   HDR10 PQ (`R10G10B10A2_UNORM`) via `crate::hdr::paper_white()`.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// Embedded 5 custom `LivingPrism` loading artworks (`915.7 KB` total).
const SLIDES_JPG: [&[u8]; 5] = [
    include_bytes!("../assets/loading/slide_01.jpg"),
    include_bytes!("../assets/loading/slide_02.jpg"),
    include_bytes!("../assets/loading/slide_03.jpg"),
    include_bytes!("../assets/loading/slide_04.jpg"),
    include_bytes!("../assets/loading/slide_05.jpg"),
];

/// Timing constants (seconds).
const SLIDE_DURATION_S: f32 = 6.0;
const SLIDE_CROSSFADE_S: f32 = 1.2;
const SLIDE_FADE_OUT_S: f32 = 0.30;
const PILL_FADE_IN_S: f32 = 0.5;
const PILL_STEADY_END_S: f32 = 19.0; // 0.5s fade-in + 18.5s steady
const PILL_TOTAL_S: f32 = 20.0; // + 1.0s fade-out = 20.0s total
/// If a session never enters `CLoadingScreens` (e.g. direct-to-3D save/skip),
/// start the 20 s attribution pill automatically once 3D presents run steadily.
const PILL_NO_LOADING_FALLBACK_S: f32 = 8.0;

const PILL_PENDING: u8 = 0;
const PILL_ACTIVE: u8 = 1;
const PILL_DONE: u8 = 2;

static LOADING_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOADING_EVER_SEEN: AtomicBool = AtomicBool::new(false);
static SLIDE_VISIBLE: AtomicBool = AtomicBool::new(false);
static PILL_STATE: AtomicU8 = AtomicU8::new(PILL_PENDING);

fn parse_custom_loading(raw: Option<&str>) -> bool {
    match raw.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no"),
    }
}

fn custom_loading_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_custom_loading(std::env::var("LARP_CUSTOM_LOADING").ok().as_deref())
    })
}

/// Pure lifecycle state machine for the top-right `"By LivingPrism"` pill:
/// - Shows immediately during initial boot/save loading (`0.5 s` smooth fade-in,
///   then holds steady at `1.0`; post-load countdown NOT started yet).
/// - When loading finishes (`true -> false`), starts the exact `20.0 s` countdown
///   (`19.0 s` steady + `1.0 s` smooth fade-out -> `Done`).
/// - If another loading screen starts BEFORE `Done` (e.g. splash -> brief landing
///   -> save load), pauses/resets the post-load countdown until the real load ends.
/// - Once `Done`, NEVER re-activates on subsequent save loads (`0.000 ms` forever).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PillPhase {
    #[default]
    Pending,
    Loading {
        fade_in_at: Instant,
    },
    Countdown {
        fade_in_at: Instant,
        countdown_at: Instant,
    },
    Done,
}

impl PillPhase {
    fn on_loading_start(&mut self, now: Instant) -> bool {
        match *self {
            Self::Pending => {
                *self = Self::Loading { fade_in_at: now };
                true
            }
            Self::Countdown { fade_in_at, .. } => {
                *self = Self::Loading { fade_in_at };
                true
            }
            Self::Loading { .. } => true,
            Self::Done => false,
        }
    }

    fn on_loading_end(&mut self, now: Instant) -> bool {
        match *self {
            Self::Loading { fade_in_at } => {
                *self = Self::Countdown {
                    fade_in_at,
                    countdown_at: now,
                };
                true
            }
            Self::Pending => {
                *self = Self::Countdown {
                    fade_in_at: now,
                    countdown_at: now,
                };
                true
            }
            Self::Countdown { .. } => true,
            Self::Done => false,
        }
    }

    fn on_fallback_start(&mut self, now: Instant) -> bool {
        if *self == Self::Pending {
            *self = Self::Countdown {
                fade_in_at: now,
                countdown_at: now,
            };
            true
        } else {
            false
        }
    }

    /// Evaluates `(alpha, finished_now)` at timestamp `now`.
    fn eval(self, now: Instant) -> (f32, bool) {
        let smoothstep = |u: f32| {
            let c = u.clamp(0.0, 1.0);
            c * c * (3.0 - 2.0 * c)
        };
        match self {
            Self::Pending | Self::Done => (0.0, false),
            Self::Loading { fade_in_at } => {
                let fi = now.saturating_duration_since(fade_in_at).as_secs_f32();
                (smoothstep(fi / PILL_FADE_IN_S), false)
            }
            Self::Countdown {
                fade_in_at,
                countdown_at,
            } => {
                let cd = now.saturating_duration_since(countdown_at).as_secs_f32();
                if cd >= PILL_TOTAL_S {
                    return (0.0, true);
                }
                let fi = now.saturating_duration_since(fade_in_at).as_secs_f32();
                let fade_in = smoothstep(fi / PILL_FADE_IN_S);
                let fade_out = if cd <= PILL_STEADY_END_S {
                    1.0
                } else {
                    smoothstep((PILL_TOTAL_S - cd) / (PILL_TOTAL_S - PILL_STEADY_END_S))
                };
                (fade_in * fade_out, false)
            }
        }
    }
}

/// Lock-free update called once per present frame from `mousehook::present_tick`.
pub fn set_loading_screen_active(active: bool) {
    // Pure read-only fast path in 3D gameplay: zero LOCK XCHG writes when already inactive.
    if !active && !LOADING_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let was = LOADING_ACTIVE.swap(active, Ordering::AcqRel);
    if active {
        LOADING_EVER_SEEN.store(true, Ordering::Relaxed);
        if !was {
            let now = Instant::now();
            let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
            if custom_loading_enabled() {
                if st.slide_started.is_none() {
                    st.slide_started = Some(now);
                }
                st.fade_out_started = None;
                SLIDE_VISIBLE.store(true, Ordering::Release);
            }
            if st.pill_phase.on_loading_start(now) {
                PILL_STATE.store(PILL_ACTIVE, Ordering::Release);
            }
        }
    } else if was {
        let now = Instant::now();
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        if SLIDE_VISIBLE.load(Ordering::Relaxed) && st.fade_out_started.is_none() {
            st.fade_out_started = Some(now);
        }
        if st.pill_phase.on_loading_end(now) {
            PILL_STATE.store(PILL_ACTIVE, Ordering::Release);
        }
    }
}

/// Advances the fallback trigger for the 20-second `"By LivingPrism"` pill when
/// a run enters 3D gameplay without ever passing through `CLoadingScreens`.
pub(crate) fn on_present_frame(frame: u64) {
    if PILL_STATE.load(Ordering::Relaxed) != PILL_PENDING {
        return;
    }
    if LOADING_ACTIVE.load(Ordering::Relaxed) || LOADING_EVER_SEEN.load(Ordering::Relaxed) || frame < 30 {
        return;
    }
    let now = Instant::now();
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    let first = *st.first_non_loading_at.get_or_insert(now);
    if now.duration_since(first).as_secs_f32() >= PILL_NO_LOADING_FALLBACK_S
        && st.pill_phase.on_fallback_start(now)
    {
        PILL_STATE.store(PILL_ACTIVE, Ordering::Release);
    }
}

/// Suppresses `planes.rs` Matte Charcoal UI theme while our custom loading
/// slideshow or its `300 ms` fade-out is visible so artworks keep exact native colors.
pub(crate) fn suppress_ui_theme() -> bool {
    LOADING_ACTIVE.load(Ordering::Relaxed) || SLIDE_VISIBLE.load(Ordering::Relaxed)
}

/// Fast-path present check: two relaxed atomic loads -> `false` (`0.000 ms`) in 3D
/// once the loading screen fades out and the 20 s attribution pill finishes.
pub(crate) fn any_active() -> bool {
    SLIDE_VISIBLE.load(Ordering::Relaxed) || PILL_STATE.load(Ordering::Relaxed) == PILL_ACTIVE
}

/// Pure slideshow timing math for a 5-slide cycle (`6.0 s` per slide, `1.2 s`
/// smooth cosine cross-fade, `1.00 -> 1.045` Ken Burns zoom).
/// Returns `(idx_a, idx_b, blend, zoom_a, zoom_b)`.
fn slideshow_params(elapsed_s: f32) -> (usize, usize, f32, f32, f32) {
    let t = elapsed_s.max(0.0);
    let count = SLIDES_JPG.len();
    let cycle = t / SLIDE_DURATION_S;
    let idx_a = (cycle.floor() as usize) % count;
    let idx_b = (idx_a + 1) % count;
    let local = t % SLIDE_DURATION_S;
    let fade_start = SLIDE_DURATION_S - SLIDE_CROSSFADE_S;
    let blend = if local >= fade_start {
        let u = ((local - fade_start) / SLIDE_CROSSFADE_S).clamp(0.0, 1.0);
        0.5 - 0.5 * (u * std::f32::consts::PI).cos()
    } else {
        0.0
    };
    let zoom_a = 1.0 + 0.045 * (local / SLIDE_DURATION_S).clamp(0.0, 1.0);
    let zoom_b = if local >= fade_start {
        let u = ((local - fade_start) / SLIDE_CROSSFADE_S).clamp(0.0, 1.0);
        1.0 + 0.045 * (u * SLIDE_CROSSFADE_S / SLIDE_DURATION_S)
    } else {
        1.0
    };
    (idx_a, idx_b, blend, zoom_a, zoom_b)
}

/// Pure fade-out multiplier for the loading slideshow (`300 ms`, `1.0 -> 0.0`).
fn slide_fade_out_alpha(fade_elapsed_s: f32) -> f32 {
    if fade_elapsed_s <= 0.0 {
        1.0
    } else if fade_elapsed_s >= SLIDE_FADE_OUT_S {
        0.0
    } else {
        let u = 1.0 - (fade_elapsed_s / SLIDE_FADE_OUT_S);
        u * u * (3.0 - 2.0 * u)
    }
}

// ---- HLSL shaders (compiled once via FXC `vs_5_1` / `ps_5_1`; zero `larp-shader` impact) ----

const SLIDE_HLSL: &str = r#"
Texture2D<float4> slide_a : register(t0);
Texture2D<float4> slide_b : register(t1);
SamplerState lin_clamp : register(s0);

cbuffer SlideParams : register(b0) {
    float blend;
    float zoom_a;
    float zoom_b;
    float master_alpha;
    float aspect_out;
    float aspect_a;
    float aspect_b;
    float time_sec;
    float paper_white_nits;
    uint flags;
    float out_w;
    float out_h;
};

struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VsOut vs_main(uint i : SV_VertexID) {
    VsOut o;
    o.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    o.pos = float4(o.uv.x * 2.0 - 1.0, 1.0 - o.uv.y * 2.0, 0.0, 1.0);
    return o;
}

float2 cover_uv(float2 uv, float a_out, float a_img, float zoom) {
    float2 p = uv - 0.5;
    if (a_out > a_img) {
        p.y *= (a_img / max(a_out, 1e-4));
    } else {
        p.x *= (a_out / max(a_img, 1e-4));
    }
    p /= max(zoom, 1.0);
    return saturate(p + 0.5);
}

float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.8515625 * p), 78.84375);
}

float3 sdr_to_output(float3 srgb) {
    if ((flags & 1u) == 0u) {
        return saturate(srgb);
    }
    float3 lin709 = pow(saturate(srgb), 2.2);
    float3 lin2020 = float3(
        0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
        0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
        0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
    );
    return linear_to_pq(lin2020 * max(paper_white_nits, 80.0));
}

float4 ps_slide(VsOut inp) : SV_Target {
    float2 uva = cover_uv(inp.uv, aspect_out, aspect_a, zoom_a);
    float2 uvb = cover_uv(inp.uv, aspect_out, aspect_b, zoom_b);
    float3 ca = slide_a.Sample(lin_clamp, uva).rgb;
    float3 cb = slide_b.Sample(lin_clamp, uvb).rgb;
    float3 rgb = lerp(ca, cb, saturate(blend));

    // Subtle bottom Matte Charcoal vignette (#101114) for cinematic grounding.
    float vig = smoothstep(0.76, 1.0, inp.uv.y) * 0.62;
    rgb = lerp(rgb, float3(0.063, 0.067, 0.078), vig);

    // Subtle radial corner framing vignette.
    float2 d_ctr = (inp.uv - 0.5) * float2(1.15, 1.0);
    float edge_vig = smoothstep(0.42, 0.92, dot(d_ctr, d_ctr)) * 0.24;
    rgb = lerp(rgb, float3(0.055, 0.059, 0.070), edge_vig);

    // Crisp bottom-right Warm Gold (#E5A93C) animated Diamond Prism loading indicator.
    float scale = clamp(out_h / 1080.0, 0.75, 2.5);
    float2 px = inp.uv * float2(out_w, out_h);
    float2 center = float2(out_w - 52.0 * scale, out_h - 48.0 * scale);
    float2 p = (px - center) / scale;
    float ang = time_sec * 1.35;
    float s = sin(ang);
    float c = cos(ang);
    float2 pr = float2(p.x * c - p.y * s, p.x * s + p.y * c);

    float d_outer = abs(pr.x) + abs(pr.y);
    float ring = 1.0 - smoothstep(1.1, 2.3, abs(d_outer - 14.5));

    // Counter-rotating inner faceted diamond core with gentle pulse.
    float pulse = 0.85 + 0.15 * sin(time_sec * 3.1);
    float ang2 = -time_sec * 0.85;
    float s2 = sin(ang2);
    float c2 = cos(ang2);
    float2 pr2 = float2(p.x * c2 - p.y * s2, p.x * s2 + p.y * c2);
    float d_inner = abs(pr2.x) + abs(pr2.y);
    float core = 1.0 - smoothstep(5.8 * pulse, 7.2 * pulse, d_inner);

    // Soft warm-gold halo behind prism.
    float glow = exp(-dot(p, p) / 360.0) * 0.24 * pulse;

    float3 gold = float3(0.898, 0.663, 0.235);
    float3 gold_hi = float3(0.976, 0.835, 0.490);
    float3 badge_bg = float3(0.063, 0.067, 0.078);
    float disc = 1.0 - smoothstep(20.0, 23.0, length(p));
    rgb = lerp(rgb, badge_bg, disc * 0.55);
    rgb += gold * glow;
    rgb = lerp(rgb, gold, saturate(ring * 0.92));
    rgb = lerp(rgb, gold_hi, saturate(core * 0.95));

    return float4(sdr_to_output(rgb), saturate(master_alpha));
}
"#;

const PILL_HLSL: &str = r#"
Texture2D<float4> pill_tex : register(t0);
SamplerState lin_clamp : register(s0);

cbuffer PillParams : register(b0) {
    float alpha_mul;
    float paper_white_nits;
    uint flags;
    uint _pad;
};

struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VsOut vs_main(uint i : SV_VertexID) {
    VsOut o;
    o.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    o.pos = float4(o.uv.x * 2.0 - 1.0, 1.0 - o.uv.y * 2.0, 0.0, 1.0);
    return o;
}

float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.8515625 * p), 78.84375);
}

float4 ps_pill(VsOut inp) : SV_Target {
    float4 tex = pill_tex.Sample(lin_clamp, saturate(inp.uv));
    float3 rgb = tex.rgb;
    if ((flags & 1u) != 0u) {
        float3 lin709 = pow(saturate(rgb), 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        rgb = linear_to_pq(lin2020 * max(paper_white_nits, 80.0));
    }
    return float4(rgb, tex.a * saturate(alpha_mul));
}
"#;

// ---- Lazy WIC JPEG decoder ----

/// Decodes a JPEG byte slice to tightly packed `R8G8B8A8_UNORM` via Windows WIC.
fn decode_jpeg_rgba(jpeg: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: paired 1:1 with a succeeding `CoInitializeEx` on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    // SAFETY: `_com` is declared strictly before all WIC COM objects so every COM
    // interface is released before `CoUninitialize()`; `jpeg` outlives `stream` & `decoder`.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _com = if hr.is_ok() {
            ComGuard(true)
        } else if hr == RPC_E_CHANGED_MODE {
            ComGuard(false)
        } else {
            return None;
        };
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(jpeg).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        converter.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return None;
        }
        let stride = w.checked_mul(4)?;
        let total = (stride as usize).checked_mul(h as usize)?;
        let mut rgba = vec![0u8; total];
        converter.CopyPixels(std::ptr::null(), stride, &mut rgba).ok()?;
        Some((w, h, rgba))
    }
}

// ---- Top-right `"By LivingPrism"` pill rasterizer (2x supersampled crisp Matte Charcoal + Warm Gold) ----

/// Paints the `"By LivingPrism"` rounded Matte Charcoal (`#101114`, ~88% alpha)
/// pill with a `1 px` Warm Gold (`#E5A93C`) border, Gold Diamond Prism emblem,
/// and crisp anti-aliased text (`2x` HiDPI logical resolution `448 x 76` -> drawn
/// at `224 x 38` @ 1080p, scaled smoothly by resolution).
fn paint_livingprism_pill_rgba() -> (u32, u32, Vec<u8>) {
    const W: u32 = 448;
    const H: u32 = 76;
    let mut rgba = vec![0u8; (W * H * 4) as usize];
    let hw = W as f32 * 0.5;
    let hh = H as f32 * 0.5;
    let radius = hh - 2.0; // full pill cap
    let box_hx = hw - radius - 2.0;

    // 1. Rounded pill background (#101114 @ ~88% alpha) + 2px supersampled (=1px screen) Warm Gold border (#E5A93C).
    for y in 0..H {
        for x in 0..W {
            let px = x as f32 + 0.5 - hw;
            let py = y as f32 + 0.5 - hh;
            let qx = px.abs() - box_hx;
            let dist = (qx.max(0.0).hypot(py)) + qx.min(0.0).max(py.abs() - radius).min(0.0) - radius;
            let fill_cov = (0.5 - dist).clamp(0.0, 1.0);
            if fill_cov <= 0.0 {
                continue;
            }
            // Border band: [-2.2 .. 0.0] (renders as crisp 1 px at 1080p, 1.3 px at 1440p, 2 px at 4K).
            let border_cov = ((dist + 2.2) / 1.2).clamp(0.0, 1.0) * fill_cov;
            let bg_a = 0.88 * fill_cov;
            let br_a = 0.92 * border_cov;
            let out_a = (bg_a + br_a * (1.0 - bg_a)).clamp(0.0, 1.0);
            let blend_b = if out_a > 1e-4 { br_a / out_a } else { 0.0 };
            let r = (16.0 * (1.0 - blend_b) + 229.0 * blend_b).round() as u8;
            let g = (17.0 * (1.0 - blend_b) + 169.0 * blend_b).round() as u8;
            let b = (20.0 * (1.0 - blend_b) + 60.0 * blend_b).round() as u8;
            let a = (out_a * 255.0).round() as u8;
            let idx = ((y * W + x) * 4) as usize;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = a;
        }
    }

    // 2. Left Warm Gold Diamond Prism mark (center x=44, y=38).
    let cx = 44.0f32;
    let cy = hh;
    for y in 14..62 {
        for x in 20..68 {
            let dx = (x as f32 + 0.5 - cx).abs();
            let dy = (y as f32 + 0.5 - cy).abs();
            let manhattan = dx + dy;
            let outer = (17.5 - manhattan).clamp(0.0, 1.0);
            if outer <= 0.0 {
                continue;
            }
            let inner_ring = (manhattan - 11.2).clamp(0.0, 1.0);
            let core = (7.2 - manhattan).clamp(0.0, 1.0);
            let facet = ((outer * inner_ring) + core).clamp(0.0, 1.0);
            if facet <= 0.0 {
                continue;
            }
            let hi = core * 0.55;
            let gr = 229.0 * (1.0 - hi) + 250.0 * hi;
            let gg = 169.0 * (1.0 - hi) + 216.0 * hi;
            let gb = 60.0 * (1.0 - hi) + 132.0 * hi;
            let idx = ((y * W + x) * 4) as usize;
            let br = rgba[idx] as f32;
            let bg = rgba[idx + 1] as f32;
            let bb = rgba[idx + 2] as f32;
            rgba[idx] = (br * (1.0 - facet) + gr * facet).round() as u8;
            rgba[idx + 1] = (bg * (1.0 - facet) + gg * facet).round() as u8;
            rgba[idx + 2] = (bb * (1.0 - facet) + gb * facet).round() as u8;
            rgba[idx + 3] = rgba[idx + 3].max((facet * 245.0).round() as u8);
        }
    }

    // 3. Crisp `"By LivingPrism"` text via GDI `Segoe UI` (falls back to built-in bitmap font if GDI unavailable).
    if !paint_pill_text_gdi(&mut rgba, W, H) {
        paint_pill_text_fallback(&mut rgba, W, H);
    }

    (W, H, rgba)
}

/// Composites crisp anti-aliased GDI `Segoe UI` `"By "` (warm off-white) +
/// `"LivingPrism"` (Warm Gold `#E5A93C`) onto the pill RGBA buffer.
fn paint_pill_text_gdi(rgba: &mut [u8], w: u32, h: u32) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{
        ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC,
        CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DeleteDC, DeleteObject, FW_NORMAL,
        FW_SEMIBOLD, GdiFlush, GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor,
        TRANSPARENT, TextOutW,
    };

    let render_word = |text: &str, weight: i32| -> Option<(i32, i32, Vec<u8>)> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: self-contained memory DC + 32bpp DIB section, all handles restored & freed before return.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            let font = CreateFontW(
                -34,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                0,
                0,
                0,
                ANTIALIASED_QUALITY as u32,
                0,
                face.as_ptr(),
            );
            if font.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old_font = SelectObject(dc, font);
            let mut sz = windows_sys::Win32::Foundation::SIZE { cx: 0, cy: 0 };
            let ok_sz = GetTextExtentPoint32W(dc, wide.as_ptr(), wide.len() as i32, &mut sz);
            if ok_sz == 0 || sz.cx <= 0 || sz.cy <= 0 {
                SelectObject(dc, old_font);
                DeleteObject(font);
                DeleteDC(dc);
                return None;
            }
            let bw = sz.cx + 8;
            let bh = sz.cy + 8;
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: bw,
                    biHeight: -bh, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..std::mem::zeroed()
                },
                ..std::mem::zeroed()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                if !bmp.is_null() {
                    DeleteObject(bmp);
                }
                SelectObject(dc, old_font);
                DeleteObject(font);
                DeleteDC(dc);
                return None;
            }
            let old_bmp = SelectObject(dc, bmp);
            let byte_len = (bw as usize) * (bh as usize) * 4;
            std::ptr::write_bytes(bits.cast::<u8>(), 0, byte_len);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF); // pure white mask on black bg
            let _ = TextOutW(dc, 2, 2, wide.as_ptr(), wide.len() as i32);
            let _ = GdiFlush();
            let mask_bgra = std::slice::from_raw_parts(bits.cast::<u8>(), byte_len).to_vec();
            SelectObject(dc, old_bmp);
            SelectObject(dc, old_font);
            DeleteObject(bmp);
            DeleteObject(font);
            DeleteDC(dc);
            Some((bw, bh, mask_bgra))
        }
    };

    let Some((w1, h1, m1)) = render_word("By ", FW_NORMAL as i32) else {
        return false;
    };
    let Some((w2, h2, m2)) = render_word("LivingPrism", FW_SEMIBOLD as i32) else {
        return false;
    };
    let total_w = (w1 - 8) + (w2 - 8);
    let left_area = 80i32;
    let avail = (w as i32 - left_area - 26).max(total_w);
    let start_x = left_area + ((avail - total_w) / 2).max(0);
    let mut blit = |x0: i32, bw: i32, bh: i32, mask: &[u8], color: [f32; 3]| {
        let y0 = (h as i32 - bh) / 2;
        for py in 0..bh {
            let dy = y0 + py;
            if dy < 0 || dy >= h as i32 {
                continue;
            }
            for px in 0..bw {
                let dx = x0 + px;
                if dx < 0 || dx >= w as i32 {
                    continue;
                }
                let si = ((py * bw + px) * 4) as usize;
                let cov = mask[si + 1] as f32 / 255.0; // green channel of white-on-black mask
                if cov <= 0.01 {
                    continue;
                }
                let di = ((dy as u32 * w + dx as u32) * 4) as usize;
                rgba[di] = (rgba[di] as f32 * (1.0 - cov) + color[0] * cov).round() as u8;
                rgba[di + 1] = (rgba[di + 1] as f32 * (1.0 - cov) + color[1] * cov).round() as u8;
                rgba[di + 2] = (rgba[di + 2] as f32 * (1.0 - cov) + color[2] * cov).round() as u8;
                rgba[di + 3] = rgba[di + 3].max((cov * 255.0).round() as u8);
            }
        }
    };
    blit(start_x - 2, w1, h1, &m1, [238.0, 234.0, 224.0]); // crisp warm off-white "By "
    blit(start_x + (w1 - 8) - 2, w2, h2, &m2, [242.0, 185.0, 74.0]); // crisp Warm Gold "LivingPrism"
    true
}

/// Software fallback if GDI ever fails (uses `overlay`'s built-in bitmap font).
fn paint_pill_text_fallback(rgba: &mut [u8], w: u32, h: u32) {
    let text = "By LivingPrism";
    let scale = 2u32;
    let char_w = 12 * scale;
    let start_x = 84u32;
    let start_y = (h.saturating_sub(18 * scale)) / 2;
    for (ci, ch) in text.chars().enumerate() {
        let color = if ci < 3 { [238u8, 234, 224] } else { [242u8, 185, 74] };
        let glyph = crate::overlay::glyph_bits_for_pill(ch);
        for gy in 0..18u32 {
            for gx in 0..10u32 {
                if !glyph[gy as usize * 10 + gx as usize] {
                    continue;
                }
                for sy in 0..scale {
                    for sx in 0..scale {
                        let dx = start_x + ci as u32 * char_w + gx * scale + sx;
                        let dy = start_y + gy * scale + sy;
                        if dx < w && dy < h {
                            let idx = ((dy * w + dx) * 4) as usize;
                            rgba[idx] = color[0];
                            rgba[idx + 1] = color[1];
                            rgba[idx + 2] = color[2];
                            rgba[idx + 3] = 255;
                        }
                    }
                }
            }
        }
    }
}

// ---- GPU resources & rendering pass ----

/// Descriptor slots inside our private `SHADER_VISIBLE` heap:
/// 4 rotating generations x 6 slots (`0..5` = 5 slide SRVs, `5` = pill SRV)
/// so re-uploading on a later save-load can NEVER overwrite descriptors still
/// referenced by in-flight present lists.
const SLOTS_PER_GEN: u32 = 6;
const GEN_COUNT: u32 = 4;
const HEAP_SLOTS: u32 = SLOTS_PER_GEN * GEN_COUNT;
const PILL_OFFSET: u32 = 5;

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    slide_root: ID3D12RootSignature,
    pill_root: ID3D12RootSignature,
    slide_psos: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
    pill_psos: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 device-owned immutable objects & Mutex-guarded caches.
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range_t0 = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let range_t1 = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 1,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let slide_params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range_t0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range_t1,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 12,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let pill_params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range_t0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];

        let make_root = |params: &[D3D12_ROOT_PARAMETER]| -> windows::core::Result<ID3D12RootSignature> {
            let desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            };
            unsafe {
                let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
                D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
                let blob = blob.ok_or_else(windows::core::Error::empty)?;
                let bytes = std::slice::from_raw_parts(
                    blob.GetBufferPointer().cast::<u8>(),
                    blob.GetBufferSize(),
                );
                device.CreateRootSignature(0, bytes)
            }
        };

        let slide_root = make_root(&slide_params)?;
        let pill_root = make_root(&pill_params)?;
        let views: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: HEAP_SLOTS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?
        };
        let (cpu, gpu, step) = unsafe {
            (
                views.GetCPUDescriptorHandleForHeapStart().ptr,
                views.GetGPUDescriptorHandleForHeapStart().ptr,
                device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        Ok(Self {
            views,
            cpu,
            gpu,
            step,
            slide_root,
            pill_root,
            slide_psos: Mutex::default(),
            pill_psos: Mutex::default(),
        })
    }

    fn cpu_slot(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + (slot * self.step) as usize,
        }
    }

    fn gpu_slot(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu + u64::from(slot * self.step),
        }
    }

    fn make_pso(
        device: &ID3D12Device,
        root: &ID3D12RootSignature,
        src: &str,
        ps_entry: windows::core::PCSTR,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(src, s!("vs_main"), s!("vs_5_1"))?;
        let ps = crate::host::compile(src, ps_entry, s!("ps_5_1"))?;
        let code = |b: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: b.as_ptr().cast(),
            BytecodeLength: b.len(),
        };
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D12_BLEND_SRC_ALPHA,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(root),
                VS: code(&vs),
                PS: code(&ps),
                BlendState: blend,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }

    fn slide_pso(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut cache = self.slide_psos.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pso)) = cache.iter().find(|(f, _)| *f == format.0) {
            return pso.clone();
        }
        let pso = Self::make_pso(device, &self.slide_root, SLIDE_HLSL, windows::core::s!("ps_slide"), format)
            .map_err(|e| tracing::warn!(error = %e, format = format.0, "loading_screen: slide PSO creation failed"))
            .ok();
        cache.push((format.0, pso.clone()));
        pso
    }

    fn pill_pso(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut cache = self.pill_psos.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pso)) = cache.iter().find(|(f, _)| *f == format.0) {
            return pso.clone();
        }
        let pso = Self::make_pso(device, &self.pill_root, PILL_HLSL, windows::core::s!("ps_pill"), format)
            .map_err(|e| tracing::warn!(error = %e, format = format.0, "loading_screen: pill PSO creation failed"))
            .ok();
        cache.push((format.0, pso.clone()));
        pso
    }
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "loading_screen: pass creation failed");
            None
        }
    })
    .as_ref()
}

struct GpuTexture {
    resource: ID3D12Resource,
    slot: u32,
    width: u32,
    height: u32,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for GpuTexture {}

/// `Send`-safe bundle of D3D12 resources returned from [`record`] so the caller
/// (`host::present` or `dlssfg::show`) retires them STRICTLY AFTER submitting
/// the command list on its own queue fence.
#[derive(Default)]
pub(crate) struct RetiredResources(Vec<ID3D12Resource>);

// SAFETY: D3D12 COM resources are free-threaded and only dropped after GPU fence completion.
unsafe impl Send for RetiredResources {}

impl RetiredResources {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, resource: ID3D12Resource) {
        self.0.push(resource);
    }
}

/// Uploads an `R8G8B8A8_UNORM` image to a `DEFAULT`-heap texture, records the
/// copy & transition to `PIXEL_SHADER_RESOURCE` on `list`, writes its SRV into
/// `pass`'s `slot`, and returns `(GpuTexture, staging)` so the caller retires
/// `staging` strictly AFTER command-list submission.
fn upload_rgba_texture(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    pass: &Pass,
    slot: u32,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> windows::core::Result<(GpuTexture, ID3D12Resource)> {
    let row_bytes = (width as usize) * 4;
    let row_pitch = (row_bytes + 255) & !255;
    let upload_size = (row_pitch * height as usize) as u64;

    let default_heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let tex_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        ..Default::default()
    };
    let upload_heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_UPLOAD,
        ..Default::default()
    };
    let buf_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: upload_size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };

    unsafe {
        let mut tex: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &default_heap,
            D3D12_HEAP_FLAG_NONE,
            &tex_desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut tex,
        )?;
        let tex = tex.ok_or_else(windows::core::Error::empty)?;

        let mut staging: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &upload_heap,
            D3D12_HEAP_FLAG_NONE,
            &buf_desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut staging,
        )?;
        let staging = staging.ok_or_else(windows::core::Error::empty)?;

        let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
        let read_none = D3D12_RANGE { Begin: 0, End: 0 };
        staging.Map(0, Some(&read_none), Some(&mut mapped))?;
        let dst_base = mapped.cast::<u8>();
        for y in 0..height as usize {
            std::ptr::copy_nonoverlapping(
                rgba.as_ptr().add(y * row_bytes),
                dst_base.add(y * row_pitch),
                row_bytes,
            );
        }
        staging.Unmap(0, None);

        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&tex),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&staging),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: width,
                        Height: height,
                        Depth: 1,
                        RowPitch: row_pitch as u32,
                    },
                },
            },
        };
        list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(&tex),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                }),
            },
        };
        list.ResourceBarrier(&[barrier]);

        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        device.CreateShaderResourceView(&tex, Some(&srv), pass.cpu_slot(slot));

        Ok((
            GpuTexture {
                resource: tex,
                slot,
                width,
                height,
            },
            staging,
        ))
    }
}

#[derive(Default)]
struct RuntimeState {
    slide_started: Option<Instant>,
    fade_out_started: Option<Instant>,
    slides_gpu: Option<Vec<GpuTexture>>,
    slide_gen: u32,
    slides_failed: bool,
    pill_phase: PillPhase,
    first_non_loading_at: Option<Instant>,
    pill_gpu: Option<GpuTexture>,
    pill_gen: u32,
    pill_failed: bool,
}

fn state() -> &'static Mutex<RuntimeState> {
    static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RuntimeState::default()))
}

/// Records the custom 5-image `LivingPrism` loading slideshow and/or the
/// 20-second top-right `"By LivingPrism"` pill onto `back` (which MUST already
/// be in `D3D12_RESOURCE_STATE_RENDER_TARGET`).
///
/// Returns every temporary upload buffer and released GPU texture inside
/// [`RetiredResources`] so the caller (`host::present` or `dlssfg::show`)
/// retires them STRICTLY AFTER command-list submission onto its queue fence.
pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> RetiredResources {
    let mut retired = RetiredResources::default();
    if size[0] == 0 || size[1] == 0 {
        return retired;
    }
    let Some(pass) = pass(&host.device) else {
        // Fail cleanly: never leave `any_active()` or `suppress_ui_theme()` stuck.
        SLIDE_VISIBLE.store(false, Ordering::Release);
        PILL_STATE.store(PILL_DONE, Ordering::Release);
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.fade_out_started = None;
        st.slide_started = None;
        st.pill_phase = PillPhase::Done;
        if let Some(old_slides) = st.slides_gpu.take() {
            for t in old_slides {
                retired.push(t.resource);
            }
        }
        if let Some(old_pill) = st.pill_gpu.take() {
            retired.push(old_pill.resource);
        }
        return retired;
    };
    let now = Instant::now();
    let hdr_flags = u32::from(crate::hdr::hdr_active());
    let paper_white = crate::hdr::paper_white();
    let target = host.rtv(0, Some(back), None);

    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());

    // 1. Custom 5-image cross-fading Loading Screen slideshow.
    if SLIDE_VISIBLE.load(Ordering::Acquire) {
        let alpha = match st.fade_out_started {
            None => 1.0f32,
            Some(f0) => slide_fade_out_alpha(now.duration_since(f0).as_secs_f32()),
        };
        if alpha <= 0.001 || st.slides_failed {
            // Fade-out complete (or failed): mark invisible and return all 5 GPU textures for post-submit retirement.
            SLIDE_VISIBLE.store(false, Ordering::Release);
            st.fade_out_started = None;
            st.slide_started = None;
            if let Some(old_slides) = st.slides_gpu.take() {
                for t in old_slides {
                    retired.push(t.resource);
                }
            }
        } else {
            if st.slides_gpu.is_none() {
                let gen_base = (st.slide_gen % GEN_COUNT) * SLOTS_PER_GEN;
                st.slide_gen = st.slide_gen.wrapping_add(1);
                let mut uploaded = Vec::with_capacity(SLIDES_JPG.len());
                for (i, jpg) in SLIDES_JPG.iter().enumerate() {
                    let Some((w, h, rgba)) = decode_jpeg_rgba(jpg) else {
                        tracing::warn!(slide = i, "loading_screen: WIC JPEG decode failed");
                        st.slides_failed = true;
                        break;
                    };
                    match upload_rgba_texture(&host.device, list, pass, gen_base + i as u32, w, h, &rgba) {
                        Ok((tex, staging)) => {
                            retired.push(staging);
                            uploaded.push(tex);
                        }
                        Err(e) => {
                            tracing::warn!(slide = i, error = %e, "loading_screen: slide GPU upload failed");
                            st.slides_failed = true;
                            break;
                        }
                    }
                }
                if !st.slides_failed && uploaded.len() == SLIDES_JPG.len() {
                    st.slides_gpu = Some(uploaded);
                } else {
                    SLIDE_VISIBLE.store(false, Ordering::Release);
                    for t in uploaded {
                        retired.push(t.resource);
                    }
                }
            }
            if let Some(slides) = st.slides_gpu.as_ref() {
                if let Some(pso) = pass.slide_pso(&host.device, format) {
                    let elapsed = st
                        .slide_started
                        .map_or(0.0, |t0| now.duration_since(t0).as_secs_f32());
                    let (idx_a, idx_b, blend, zoom_a, zoom_b) = slideshow_params(elapsed);
                    let aspect_out = size[0] as f32 / size[1] as f32;
                    let aspect_a = slides[idx_a].width as f32 / slides[idx_a].height.max(1) as f32;
                    let aspect_b = slides[idx_b].width as f32 / slides[idx_b].height.max(1) as f32;
                    let constants: [u32; 12] = [
                        blend.to_bits(),
                        zoom_a.to_bits(),
                        zoom_b.to_bits(),
                        alpha.to_bits(),
                        aspect_out.to_bits(),
                        aspect_a.to_bits(),
                        aspect_b.to_bits(),
                        elapsed.to_bits(),
                        paper_white.to_bits(),
                        hdr_flags,
                        (size[0] as f32).to_bits(),
                        (size[1] as f32).to_bits(),
                    ];
                    let vp = D3D12_VIEWPORT {
                        TopLeftX: 0.0,
                        TopLeftY: 0.0,
                        Width: size[0] as f32,
                        Height: size[1] as f32,
                        MinDepth: 0.0,
                        MaxDepth: 1.0,
                    };
                    unsafe {
                        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                        list.SetGraphicsRootSignature(&pass.slide_root);
                        list.SetPipelineState(&pso);
                        list.SetGraphicsRootDescriptorTable(0, pass.gpu_slot(slides[idx_a].slot));
                        list.SetGraphicsRootDescriptorTable(1, pass.gpu_slot(slides[idx_b].slot));
                        list.SetGraphicsRoot32BitConstants(2, constants.len() as u32, constants.as_ptr().cast(), 0);
                        list.OMSetRenderTargets(1, Some(&target), false, None);
                        list.RSSetViewports(&[vp]);
                        list.RSSetScissorRects(&[RECT {
                            left: 0,
                            top: 0,
                            right: size[0] as i32,
                            bottom: size[1] as i32,
                        }]);
                        list.IASetPrimitiveTopology(
                            windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
                        );
                        list.DrawInstanced(3, 1, 0, 0);
                    }
                } else {
                    st.slides_failed = true;
                    SLIDE_VISIBLE.store(false, Ordering::Release);
                    if let Some(old_slides) = st.slides_gpu.take() {
                        for t in old_slides {
                            retired.push(t.resource);
                        }
                    }
                }
            }
        }
    }

    // 2. Top-right `"By LivingPrism"` attribution toast pill:
    //    visible throughout initial boot/save loading, then runs exact 20.0s
    //    post-load countdown (19.0s steady + 1.0s fade-out -> permanently Done).
    if PILL_STATE.load(Ordering::Acquire) == PILL_ACTIVE {
        let (alpha, finished) = st.pill_phase.eval(now);
        if finished || st.pill_failed {
            st.pill_phase = PillPhase::Done;
            PILL_STATE.store(PILL_DONE, Ordering::Release);
            if let Some(old_pill) = st.pill_gpu.take() {
                retired.push(old_pill.resource);
            }
        } else if alpha > 0.001 {
            if st.pill_gpu.is_none() {
                let pill_slot = (st.pill_gen % GEN_COUNT) * SLOTS_PER_GEN + PILL_OFFSET;
                st.pill_gen = st.pill_gen.wrapping_add(1);
                let (pw, ph, rgba) = paint_livingprism_pill_rgba();
                match upload_rgba_texture(&host.device, list, pass, pill_slot, pw, ph, &rgba) {
                    Ok((tex, staging)) => {
                        retired.push(staging);
                        st.pill_gpu = Some(tex);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "loading_screen: pill GPU upload failed");
                        st.pill_failed = true;
                        st.pill_phase = PillPhase::Done;
                        PILL_STATE.store(PILL_DONE, Ordering::Release);
                    }
                }
            }
            if let Some(pill) = st.pill_gpu.as_ref() {
                if let Some(pso) = pass.pill_pso(&host.device, format) {
                    let ui_scale = (size[1] as f32 / 1080.0).clamp(0.85, 2.25);
                    let draw_w = (pill.width as f32 * 0.5 * ui_scale).round();
                    let draw_h = (pill.height as f32 * 0.5 * ui_scale).round();
                    let margin_r = (24.0 * ui_scale).round();
                    let margin_t = (20.0 * ui_scale).round();
                    let left = (size[0] as f32 - margin_r - draw_w).max(0.0);
                    let top = margin_t.min((size[1] as f32 - draw_h).max(0.0));
                    let vp = D3D12_VIEWPORT {
                        TopLeftX: left,
                        TopLeftY: top,
                        Width: draw_w,
                        Height: draw_h,
                        MinDepth: 0.0,
                        MaxDepth: 1.0,
                    };
                    let constants: [u32; 4] = [
                        alpha.to_bits(),
                        paper_white.to_bits(),
                        hdr_flags,
                        0,
                    ];
                    unsafe {
                        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                        list.SetGraphicsRootSignature(&pass.pill_root);
                        list.SetPipelineState(&pso);
                        list.SetGraphicsRootDescriptorTable(0, pass.gpu_slot(pill.slot));
                        list.SetGraphicsRoot32BitConstants(
                            1,
                            constants.len() as u32,
                            constants.as_ptr().cast(),
                            0,
                        );
                        list.OMSetRenderTargets(1, Some(&target), false, None);
                        list.RSSetViewports(&[vp]);
                        list.RSSetScissorRects(&[RECT {
                            left: left as i32,
                            top: top as i32,
                            right: (left + draw_w).ceil() as i32,
                            bottom: (top + draw_h).ceil() as i32,
                        }]);
                        list.IASetPrimitiveTopology(
                            windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
                        );
                        list.DrawInstanced(3, 1, 0, 0);
                    }
                } else {
                    st.pill_failed = true;
                    st.pill_phase = PillPhase::Done;
                    PILL_STATE.store(PILL_DONE, Ordering::Release);
                    if let Some(old_pill) = st.pill_gpu.take() {
                        retired.push(old_pill.resource);
                    }
                }
            }
        }
    }

    retired
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_loading_env_defaults_on_and_opt_out_works() {
        assert!(parse_custom_loading(None));
        assert!(parse_custom_loading(Some("")));
        assert!(parse_custom_loading(Some("1")));
        assert!(!parse_custom_loading(Some("0")));
        assert!(!parse_custom_loading(Some("off")));
        assert!(!parse_custom_loading(Some("false")));
    }

    #[test]
    fn slideshow_timing_crossfades_and_cycles_five_slides() {
        let (a0, b0, blend0, za0, _) = slideshow_params(0.0);
        assert_eq!((a0, b0), (0, 1));
        assert_eq!(blend0, 0.0);
        assert!((za0 - 1.0).abs() < 1e-5);

        // Mid-crossfade of slide 0 -> 1 at 5.4 s (fade window 4.8..6.0).
        let (a1, b1, blend1, za1, zb1) = slideshow_params(5.4);
        assert_eq!((a1, b1), (0, 1));
        assert!((blend1 - 0.5).abs() < 1e-4);
        assert!(za1 > 1.03 && za1 <= 1.045);
        assert!(zb1 > 1.0 && zb1 < 1.02);

        // Slide 4 wraps smoothly back to slide 0 at 29.4 s.
        let (a4, b4, blend4, _, _) = slideshow_params(29.4);
        assert_eq!((a4, b4), (4, 0));
        assert!((blend4 - 0.5).abs() < 1e-4);

        // 300ms fade-out curve.
        assert_eq!(slide_fade_out_alpha(0.0), 1.0);
        assert!((slide_fade_out_alpha(0.15) - 0.5).abs() < 1e-4);
        assert_eq!(slide_fade_out_alpha(0.30), 0.0);
    }

    #[test]
    fn pill_lifecycle_spans_splash_gap_save_load_20s_post_load_then_stays_done_forever() {
        use std::time::Duration;
        let t0 = Instant::now();
        let mut p = PillPhase::Pending;
        assert_eq!(p.eval(t0), (0.0, false));

        // 1. Initial splash load begins -> fades in over 0.5s, holds steady at 1.0.
        assert!(p.on_loading_start(t0));
        assert_eq!(p.eval(t0), (0.0, false));
        let (a_mid, done_mid) = p.eval(t0 + Duration::from_millis(250));
        assert!(!done_mid && (a_mid - 0.5).abs() < 1e-4);
        assert_eq!(p.eval(t0 + Duration::from_secs(1)), (1.0, false));
        assert_eq!(p.eval(t0 + Duration::from_secs(11)), (1.0, false));

        // 2. Splash briefly ends at t=11s (landing menu gap): countdown starts, still steady at t=18s.
        assert!(p.on_loading_end(t0 + Duration::from_secs(11)));
        assert_eq!(p.eval(t0 + Duration::from_secs(18)), (1.0, false));

        // 3. Save load begins at t=18s before 20s expired -> pauses/resets countdown, stays steady 1.0!
        assert!(p.on_loading_start(t0 + Duration::from_secs(18)));
        assert_eq!(p.eval(t0 + Duration::from_secs(38)), (1.0, false));

        // 4. Save load ends at t=38s -> exact 20.0s post-load timer runs in 3D (19.0s steady + 1.0s fade-out).
        let t_3d = t0 + Duration::from_secs(38);
        assert!(p.on_loading_end(t_3d));
        assert_eq!(p.eval(t_3d), (1.0, false));
        assert_eq!(p.eval(t_3d + Duration::from_secs(10)), (1.0, false));
        assert_eq!(p.eval(t_3d + Duration::from_secs(19)), (1.0, false));
        let (a_fade, done_fade) = p.eval(t_3d + Duration::from_millis(19_500));
        assert!(!done_fade && (a_fade - 0.5).abs() < 1e-4);
        assert_eq!(p.eval(t_3d + Duration::from_secs(20)), (0.0, true));

        // 5. Transition to Done -> NEVER re-activates on any later save load!
        p = PillPhase::Done;
        assert!(!p.on_loading_start(t_3d + Duration::from_secs(120)));
        assert!(!p.on_loading_end(t_3d + Duration::from_secs(140)));
        assert!(!p.on_fallback_start(t_3d + Duration::from_secs(150)));
        assert_eq!(p.eval(t_3d + Duration::from_secs(150)), (0.0, false));

        // 6. Direct fallback (no loading screen ever): 0.5s fade-in + 18.5s steady + 1.0s fade-out -> Done.
        let mut fb = PillPhase::Pending;
        assert!(fb.on_fallback_start(t0));
        assert!((fb.eval(t0 + Duration::from_millis(250)).0 - 0.5).abs() < 1e-4);
        assert_eq!(fb.eval(t0 + Duration::from_millis(500)), (1.0, false));
        assert_eq!(fb.eval(t0 + Duration::from_secs(19)), (1.0, false));
        assert!((fb.eval(t0 + Duration::from_millis(19_500)).0 - 0.5).abs() < 1e-4);
        assert_eq!(fb.eval(t0 + Duration::from_secs(20)), (0.0, true));
    }

    #[test]
    fn embedded_five_jpegs_decode_via_wic_and_hlsl_shaders_compile() {
        use windows::core::s;
        for (i, jpg) in SLIDES_JPG.iter().enumerate() {
            let (w, h, rgba) = decode_jpeg_rgba(jpg).unwrap_or_else(|| panic!("slide {i} WIC decode failed"));
            assert!(w >= 1280 && h >= 720, "slide {i} unexpectedly small: {w}x{h}");
            assert_eq!(rgba.len(), (w * h * 4) as usize);
        }
        let (pw, ph, pill_rgba) = paint_livingprism_pill_rgba();
        assert_eq!((pw, ph), (448, 76));
        assert_eq!(pill_rgba.len(), (pw * ph * 4) as usize);
        // Verify non-empty gold border + text pixels were rasterized.
        assert!(pill_rgba.chunks_exact(4).any(|p| p[0] > 200 && p[1] > 140 && p[3] > 200));

        let vs_s = crate::host::compile(SLIDE_HLSL, s!("vs_main"), s!("vs_5_1")).expect("slide vs compiles");
        let ps_s = crate::host::compile(SLIDE_HLSL, s!("ps_slide"), s!("ps_5_1")).expect("slide ps compiles");
        let vs_p = crate::host::compile(PILL_HLSL, s!("vs_main"), s!("vs_5_1")).expect("pill vs compiles");
        let ps_p = crate::host::compile(PILL_HLSL, s!("ps_pill"), s!("ps_5_1")).expect("pill ps compiles");
        assert!(!vs_s.is_empty() && !ps_s.is_empty() && !vs_p.is_empty() && !ps_p.is_empty());
    }
}
