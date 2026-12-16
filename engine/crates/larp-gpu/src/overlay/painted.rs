//! Background 4 Hz (`250 ms`) off-thread painter for all three active
//! `LivingPrism` Performance HUD modes (`FpsOnly`, `Compact`, `Detailed`) plus
//! the top-center `"Optimizing Shaders"` card painter.
//!
//! Zero recording-thread locks; DXGI VRAM & process commit queries run strictly
//! on the background `larp-perf-panel` thread so the present thread only records
//! frame timestamps.

mod canvas;
mod paint;
mod small;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paint::Snapshot;

use super::perf::Size;

/// HUD repaint cadence (`4 Hz` / `250 ms`).
const EVERY: Duration = Duration::from_millis(250);
/// Rolling window for 1% low calculations.
const MINUTE_MS: f64 = 60_000.0;
/// Number of recent frame times kept for the `Detailed` frametime sparkline.
const SPARKLINE_SAMPLES: usize = 90;
/// Warmup period after opening the HUD before frames count toward 1% low.
const WARM_MS: f64 = 2000.0;
/// Shortest sampling window used to compute a rate.
const MIN_RATE_MS: f64 = 100.0;

/// Last known swap-chain output dimensions (`width << 32 | height`, `0` until first show).
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// Frame timing recorder owned while any active HUD mode is showing.
struct Recorder {
    session: u32,
    start: Instant,
    /// Last minute's counted frames `(ended_ms_since_start, duration_ms)`.
    minute: VecDeque<(f64, f32)>,
    /// Last ~90 frame durations (ms) for the sparkline.
    history: VecDeque<f32>,
    /// `(presents_at_last_paint, ms_at_last_paint, title_frames_since)`.
    counts: (u64, f64, u32),
    last_paint: f64,
    last_frame: Option<Instant>,
    to_paint: Sender<Snapshot>,
}

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

/// Records one title frame on the present path when any HUD mode is active.
pub(super) fn frame(presents: u64, expected_mode: Size) {
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    let mode = super::perf::size();
    if mode == Size::Off || mode != expected_mode {
        return;
    }
    super::perf::sync_gpu_load(mode);
    let cur_session = super::perf::session();
    if held.as_ref().is_some_and(|r| r.session != cur_session) {
        *held = None;
    }
    let r = held.get_or_insert_with(|| Recorder {
        session: cur_session,
        start: Instant::now(),
        minute: VecDeque::new(),
        history: VecDeque::with_capacity(SPARKLINE_SAMPLES + 1),
        counts: (presents, 0.0, 0),
        last_paint: -1e9,
        last_frame: None,
        to_paint: painter(),
    });
    let at = Instant::now();
    let now = at.duration_since(r.start).as_secs_f64() * 1000.0;
    let ms = r
        .last_frame
        .replace(at)
        .map_or(0.0, |last| at.duration_since(last).as_secs_f32() * 1000.0);
    r.counts.2 += 1;
    if ms > 0.0 {
        r.history.push_back(ms);
        while r.history.len() > SPARKLINE_SAMPLES {
            r.history.pop_front();
        }
        if now >= WARM_MS {
            r.minute.push_back((now, ms));
            while r.minute.front().is_some_and(|f| now - f.0 > MINUTE_MS) {
                r.minute.pop_front();
            }
        }
    }
    if now - r.last_paint < EVERY.as_secs_f64() * 1000.0 || now - r.counts.1 < MIN_RATE_MS {
        return;
    }
    r.last_paint = now;
    let snapshot = r.snapshot(now, presents, mode);
    let _ = r.to_paint.send(snapshot);
}

/// Synchronizes the recorder and painter thread whenever the user switches HUD mode.
pub(super) fn sized(size: Size) {
    super::perf::sync_gpu_load(size);
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    if size == Size::Off {
        *held = None;
        super::hide_corner();
    } else if let Some(r) = held.as_mut() {
        // Trigger an immediate repaint in the newly selected mode on the next frame
        // while keeping the active session's 1% low & sparkline history intact!
        r.last_paint = -1e9;
    }
}

impl Recorder {
    fn snapshot(&mut self, now: f64, presents: u64, mode: Size) -> Snapshot {
        let (presents0, at0, frames) = self.counts;
        let secs = ((now - at0) / 1000.0).max(0.001);
        let title = f64::from(frames) / secs;
        let screen = presents.saturating_sub(presents0) as f64 / secs;
        self.counts = (presents, now, 0);
        let lows = super::perf::frame_lows(self.minute.iter().map(|f| f.1));
        let (times, _, amd, streamline) = super::perf::generation();
        let snap_output = output();
        Snapshot {
            mode,
            fps: title,
            frame_ms: if title > 0.0 { 1000.0 / title } else { 0.0 },
            low1_fps: lows.map_or(0.0, |[ms, _, _]| 1000.0 / f64::from(ms)),
            generation: (times, amd),
            screen_fps: if times > 1 && streamline {
                title * f64::from(times)
            } else if times > 1 {
                screen
            } else {
                title
            },
            counted: lows.is_some(),
            gpu_busy_pct: None,
            copy_mb: 0.0,
            vram_used_bytes: 0,
            vram_budget_bytes: 0,
            ram_bytes: 0,
            history_ms: if mode == Size::Detailed {
                self.history.iter().copied().collect()
            } else {
                Vec::new()
            },
            output: snap_output,
        }
    }
}

fn output() -> (u32, u32) {
    match OUTPUT.load(Ordering::Relaxed) {
        0 => (1920, 1080),
        v => ((v >> 32) as u32, v as u32),
    }
}

/// A painted picture: its size and straight-alpha pixels.
type Strip = Arc<(u32, u32, Vec<[u8; 4]>)>;

/// Starts the background painting thread; exits automatically when `Recorder` drops.
fn painter() -> Sender<Snapshot> {
    let (to, from) = std::sync::mpsc::channel::<Snapshot>();
    let _ = std::thread::Builder::new()
        .name("larp-perf-panel".into())
        .spawn(move || paint_loop(from));
    to
}

fn paint_loop(from: Receiver<Snapshot>) {
    while let Ok(mut s) = from.recv() {
        while let Ok(newer) = from.try_recv() {
            s = newer;
        }
        if RECORDER.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            continue;
        }
        // Populate GPU busy%, copy MB/f, VRAM, and RAM strictly on the background
        // painter thread (zero present-thread queries or locks).
        if matches!(s.mode, Size::Compact | Size::Detailed) {
            let (gpu_busy_pct, copy_mb) = super::perf::last_second();
            s.gpu_busy_pct = gpu_busy_pct;
            s.copy_mb = copy_mb;
            if let Some(g) = super::perf::panel_vram() {
                s.vram_budget_bytes = g[0][0];
                s.vram_used_bytes = g[0][1];
            }
            if s.mode == Size::Detailed && !super::perf::panel_readings_off() {
                s.ram_bytes = crate::host::private_bytes();
            }
        }
        let canvas = small::paint_hud(&s, s.output.1);
        let strip = Arc::new((canvas.w, canvas.h, straight(&canvas.px)));
        let held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
        let live_mode = super::perf::size();
        if held.is_some() && live_mode != Size::Off && live_mode == s.mode {
            super::show_painted_in_corner(shows(strip, s.output));
        }
    }
}

/// Builds an alpha-blended `Painter` for the top-center `"Optimizing Shaders"` card.
pub(super) fn pipeline_card_painter(made: u64, of: u64, loading_cache: bool) -> super::Painter {
    Arc::new(move |_w, h| {
        let canvas = small::paint_pipeline_card(made, of, loading_cache, h.max(1));
        Some((canvas.w, canvas.h, straight(&canvas.px)))
    })
}

/// Premultiplied RGBA bytes as straight-alpha pixels.
fn straight(px: &[u8]) -> Vec<[u8; 4]> {
    px.chunks_exact(4)
        .map(|p| {
            let a = p[3];
            if a == 0 {
                [0, 0, 0, 0]
            } else {
                let un =
                    |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                [un(p[0]), un(p[1]), un(p[2]), a]
            }
        })
        .collect()
}

/// A painter for the overlay giving `strip`, only when the output still matches
/// the exact `(width, height)` the strip was painted for (`painted_for`).
fn shows(strip: Strip, painted_for: (u32, u32)) -> super::Painter {
    Arc::new(move |w, h| {
        OUTPUT.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
        ((w, h) == painted_for && strip.1 > 0).then(|| (strip.0, strip.1, strip.2.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder_with(frames: usize) -> Recorder {
        let (to_paint, _) = std::sync::mpsc::channel();
        Recorder {
            session: 0,
            start: Instant::now(),
            minute: (0..frames).map(|i| (i as f64, 10.0)).collect(),
            history: (0..frames.min(SPARKLINE_SAMPLES)).map(|_| 10.0).collect(),
            counts: (0, 0.0, 0),
            last_paint: -1e9,
            last_frame: None,
            to_paint,
        }
    }

    #[test]
    fn low_needs_enough_frames() {
        assert!(!recorder_with(0).snapshot(1000.0, 0, Size::Compact).counted);
        assert!(!recorder_with(1).snapshot(1000.0, 0, Size::Compact).counted);
        assert!(!recorder_with(99).snapshot(1000.0, 0, Size::Compact).counted);
        assert!(recorder_with(100).snapshot(1000.0, 0, Size::Compact).counted);
        let mut r = recorder_with(200);
        r.minute[0].1 = 90.0;
        assert_eq!(r.snapshot(2000.0, 0, Size::Detailed).low1_fps, 20.0);
    }

    #[test]
    fn format_commas_groups_thousands_cleanly() {
        assert_eq!(small::format_commas(0), "0");
        assert_eq!(small::format_commas(999), "999");
        assert_eq!(small::format_commas(1_000), "1,000");
        assert_eq!(small::format_commas(62_410), "62,410");
        assert_eq!(small::format_commas(84_705), "84,705");
        assert_eq!(small::format_commas(1_234_567), "1,234,567");
    }

    /// Minimal lossless RGBA PNG writer (stored DEFLATE blocks) for offline visual QA.
    fn encode_rgba_png(w: u32, h: u32, rgba: &[[u8; 4]]) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
                }
            }
            !crc
        }
        fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let crc = crc32(&out[start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }
        let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 4));
        for y in 0..h as usize {
            raw.push(0); // filter = None
            for x in 0..w as usize {
                raw.extend_from_slice(&rgba[y * w as usize + x]);
            }
        }
        // Zlib wrapper with uncompressed DEFLATE blocks (max 65535 bytes per block).
        let mut z = Vec::with_capacity(raw.len() + 64);
        z.extend_from_slice(&[0x78, 0x01]);
        let mut pos = 0usize;
        while pos < raw.len() {
            let chunk = (raw.len() - pos).min(65_535);
            let is_last = pos + chunk == raw.len();
            z.push(u8::from(is_last));
            let len = chunk as u16;
            z.extend_from_slice(&len.to_le_bytes());
            z.extend_from_slice(&(!len).to_le_bytes());
            z.extend_from_slice(&raw[pos..pos + chunk]);
            pos += chunk;
        }
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in &raw {
            s1 = (s1 + u32::from(b)) % 65_521;
            s2 = (s2 + s1) % 65_521;
        }
        z.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

        let mut png = Vec::with_capacity(z.len() + 128);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        push_chunk(&mut png, b"IHDR", &ihdr);
        push_chunk(&mut png, b"IDAT", &z);
        push_chunk(&mut png, b"IEND", &[]);
        png
    }

    /// Composites a painted straight-RGBA card over a dark dusk game-like backdrop
    /// with generous margin so borders, rounded corners, and translucency inspect cleanly.
    fn composite_preview(card: &canvas::Canvas, pad: u32) -> (u32, u32, Vec<[u8; 4]>) {
        let shown = straight(&card.px);
        let w = card.w + pad * 2;
        let h = card.h + pad * 2;
        let mut bg = vec![[0u8; 4]; (w * h) as usize];
        for y in 0..h {
            let fy = y as f32 / h.max(1) as f32;
            for x in 0..w {
                let fx = x as f32 / w.max(1) as f32;
                // Subtle dusk sunset horizon backdrop resembling Leonida twilight gameplay.
                let r = (36.0 + 38.0 * fy + 16.0 * fx) as u8;
                let g = (42.0 + 26.0 * fy + 10.0 * (1.0 - fx)) as u8;
                let b = (58.0 + 18.0 * (1.0 - fy) + 12.0 * fx) as u8;
                bg[(y * w + x) as usize] = [r, g, b, 255];
            }
        }
        for y in 0..card.h {
            for x in 0..card.w {
                let [sr, sg, sb, sa] = shown[(y * card.w + x) as usize];
                let d = &mut bg[((y + pad) * w + (x + pad)) as usize];
                let a = u32::from(sa);
                let inv = 255 - a;
                d[0] = ((u32::from(sr) * a + u32::from(d[0]) * inv) / 255) as u8;
                d[1] = ((u32::from(sg) * a + u32::from(d[1]) * inv) / 255) as u8;
                d[2] = ((u32::from(sb) * a + u32::from(d[2]) * inv) / 255) as u8;
                d[3] = 255;
            }
        }
        (w, h, bg)
    }

    /// Renders all four 1080p LivingPrism HUD designs and verifies non-empty
    /// RGBA pixels, dimensions, transparent rounded corners, and optional PNG export
    /// when `LARP_HUD_PREVIEW_DIR` is set.
    #[test]
    fn renders_all_four_livingprism_hud_designs_cleanly() {
        let history: Vec<f32> = (0..90)
            .map(|i| {
                let base = 16.6 + (i as f32 * 0.24).sin() * 1.4 + (i as f32 * 0.09).cos() * 0.8;
                if i == 32 {
                    25.5
                } else if i == 68 {
                    21.8
                } else {
                    base
                }
            })
            .collect();
        let make_snap = |mode: Size| Snapshot {
            mode,
            fps: 60.0,
            screen_fps: 60.0,
            generation: (0, false),
            frame_ms: 16.7,
            low1_fps: 52.0,
            counted: true,
            gpu_busy_pct: Some(91),
            copy_mb: 0.3,
            vram_used_bytes: (8.4 * (1u64 << 30) as f64) as u64,
            vram_budget_bytes: (15.2 * (1u64 << 30) as f64) as u64,
            ram_bytes: (11.2 * (1u64 << 30) as f64) as u64,
            history_ms: history.clone(),
            output: (1920, 1080),
        };

        let c_fps = small::paint_hud(&make_snap(Size::FpsOnly), 1080);
        let c_compact = small::paint_hud(&make_snap(Size::Compact), 1080);
        let c_detailed = small::paint_hud(&make_snap(Size::Detailed), 1080);
        let c_shaders = small::paint_pipeline_card(62_410, 84_705, false, 1080);

        for (name, c) in [
            ("fps", &c_fps),
            ("compact", &c_compact),
            ("detailed", &c_detailed),
            ("shaders", &c_shaders),
        ] {
            assert!(c.w >= 90 && c.h >= 32, "{name} unexpectedly small: {}x{}", c.w, c.h);
            // Outer-most corner pixel (0,0) must stay transparent for rounded corners.
            assert_eq!(c.px[3], 0, "{name} corner (0,0) must be transparent");
            // Warm Gold accent pixels must be present.
            let straight_px = straight(&c.px);
            assert!(
                straight_px.iter().any(|p| p[0] > 200 && p[1] > 140 && p[2] < 120 && p[3] > 200),
                "{name} missing signature Warm Gold pixels"
            );
        }

        if let Some(dir) = std::env::var_os("LARP_HUD_PREVIEW_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            for (file, card) in [
                ("hud_preview_fps.png", &c_fps),
                ("hud_preview_compact.png", &c_compact),
                ("hud_preview_detailed.png", &c_detailed),
                ("hud_preview_shaders.png", &c_shaders),
            ] {
                let (pw, ph, rgba) = composite_preview(card, 20);
                std::fs::write(dir.join(file), encode_rgba_png(pw, ph, &rgba))
                    .expect("write hud preview png");
            }
        }
    }

    #[test]
    fn non_finite_alpha_and_sparkline_inputs_and_resize_mismatch_are_guarded() {
        // 1. Canvas::put ignores NaN / infinite alpha without corrupting pixels.
        let mut c = canvas::Canvas::new(32, 32);
        c.put(4, 4, [255, 255, 255], f32::NAN);
        c.put(4, 4, [255, 255, 255], f32::INFINITY);
        c.put(4, 4, [255, 255, 255], f32::NEG_INFINITY);
        assert_eq!(&c.px[((4 * 32 + 4) * 4)..((4 * 32 + 4) * 4 + 4)], &[0, 0, 0, 0]);

        // 2. draw_sparkline rejects non-finite y_max and sanitizes NaN/Inf samples cleanly.
        c.draw_sparkline(2.0, 2.0, 28.0, 20.0, 4.0, 4.0, &[16.0, 17.0], f32::NAN, 1.5, [229, 169, 60], [248, 218, 134], [229, 169, 60]);
        assert!(c.px.iter().all(|&b| b == 0));
        c.draw_sparkline(2.0, 2.0, 28.0, 20.0, 4.0, 4.0, &[16.0, f32::NAN, f32::INFINITY, -5.0, 18.0], 40.0, 1.5, [229, 169, 60], [248, 218, 134], [229, 169, 60]);
        assert!(c.px.iter().any(|&b| b > 0));

        // 3. `shows` rejects mismatched resize dimensions rather than displaying wrong-scale strip.
        let strip: Strip = Arc::new((10, 10, vec![[255, 255, 255, 255]; 100]));
        let painter = shows(strip, (1920, 1080));
        assert!(painter(1920, 1080).is_some());
        assert!(painter(2560, 1440).is_none());
    }

    #[test]
    fn arabic_pipeline_card_renders_rtl_title_and_subtitle_cleanly() {
        for loading in [false, true] {
            let card = small::paint_pipeline_card_lang(12_345, 20_500, loading, 1080, true);
            assert_eq!((card.w, card.h), (436, 70));
            assert_eq!(card.px[3], 0, "rounded corner (0,0) must remain transparent");
            let px = straight(&card.px);
            let w = card.w as usize;
            // Bright white glyph pixels must appear in the top-right Arabic title band.
            let title_glyphs = (10..30)
                .flat_map(|y| (240..405).map(move |x| (x, y)))
                .map(|(x, y)| px[y * w + x])
                .filter(|p| p[0] > 180 && p[1] > 180 && p[2] > 180)
                .count();
            assert!(
                title_glyphs > 20,
                "expected rendered Arabic title glyphs (loading={loading}), found {title_glyphs}"
            );
            // Muted/light glyph pixels must appear in the bottom-right Arabic subtitle band.
            let sub_glyphs = (46..64)
                .flat_map(|y| (220..420).map(move |x| (x, y)))
                .map(|(x, y)| px[y * w + x])
                .filter(|p| p[0] > 110 && p[1] > 110 && p[2] > 110)
                .count();
            assert!(
                sub_glyphs > 20,
                "expected rendered Arabic subtitle glyphs (loading={loading}), found {sub_glyphs}"
            );
        }
    }
}
