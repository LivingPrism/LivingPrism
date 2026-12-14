//! Bespoke `LivingPrism` Matte Charcoal & Warm Gold painters for:
//! - Performance HUD: `FpsOnly`, `Compact`, and `Detailed`
//! - Top-center `"Optimizing Shaders"` / `"Loading Shader Cache"` warm-up card

use super::super::panels;
use super::super::perf::Size;
use super::canvas::{Align, Canvas, Face};
use super::paint::*;

/// Reference display height (1080p = `1.0x` scale).
const REF_H: f32 = 1080.0;

pub(super) fn scale(height: u32) -> f32 {
    (height as f32 / REF_H).max(0.5)
}

/// Formats an integer with ASCII thousands separators (`62410` -> `"62,410"`).
pub(super) fn format_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// Dispatches to the requested `LivingPrism` HUD card layout.
pub(super) fn paint_hud(s: &Snapshot, height: u32) -> Canvas {
    match s.mode {
        Size::FpsOnly => paint_fps_only(s, height),
        Size::Compact => paint_compact(s, height),
        Size::Detailed => paint_detailed(s, height),
        Size::Off => Canvas::new(1, 1),
    }
}

/// Mode 1: **`FpsOnly`** (`~124×36` @ 1080p, expands smoothly if FG active).
/// Rounded Matte Charcoal glass pill, 3 px Warm Gold left accent bar, Gold
/// Diamond Prism `◆`, bold FPS figure + muted `FPS` (+ `· 120 FG` if FG active).
fn paint_fps_only(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let probe = Canvas::new(1, 1);

    let fps_str = if s.fps > 0.05 {
        format!("{:.0}", s.fps.round())
    } else {
        "--".to_owned()
    };
    let fg_active = s.generation.0 > 1;
    let fg_str = if fg_active {
        format!("{:.0}", s.screen_fps.round())
    } else {
        String::new()
    };

    let fps_sz = 20.5 * k;
    let lbl_sz = 12.0 * k;
    let fg_sz = 16.5 * k;
    let fg_lbl_sz = 10.5 * k;

    let (w_fps, asc_fps, lead_fps) = probe.measure(Face::Numbers, fps_sz, 700, true, &fps_str);
    let (w_lbl, _, _) = probe.measure(Face::Plain, lbl_sz, 600, false, "FPS");
    let (w_fg, _, _) = if fg_active {
        probe.measure(Face::Numbers, fg_sz, 700, true, &fg_str)
    } else {
        (0.0, 0.0, 0.0)
    };
    let (w_fg_lbl, _, _) = if fg_active {
        probe.measure(Face::Plain, fg_lbl_sz, 600, false, "FG")
    } else {
        (0.0, 0.0, 0.0)
    };

    let h_f = (36.0 * k).round();
    let pad_l = 14.0 * k;
    let pad_r = 16.0 * k;
    let diam_r = 4.6 * k;
    let content_x = pad_l + diam_r * 2.0 + 9.0 * k;
    let mut end_x = content_x + w_fps + 6.0 * k + w_lbl;
    if fg_active {
        end_x += 18.0 * k + w_fg + 4.5 * k + w_fg_lbl;
    }
    let w_f = (end_x + pad_r).max(96.0 * k).ceil();
    let mut c = Canvas::new(w_f as u32, h_f as u32);

    let card_r = 8.0 * k;
    let inset = 0.5;
    let cw = w_f - 1.0;
    let ch = h_f - 1.0;
    c.fill_rounded_rect_vgrad(inset, inset, cw, ch, card_r, LP_GLASS_TOP, LP_GLASS_BOT, LP_GLASS_ALPHA);
    c.fill_left_accent(inset, inset, cw, ch, card_r, 3.0 * k, LP_GOLD, 0.96);
    c.stroke_rounded_rect(inset, inset, cw, ch, card_r, (1.0 * k).max(1.0), LP_GOLD, LP_BORDER_ALPHA);

    let cy = h_f * 0.5;
    let baseline = cy + (asc_fps - lead_fps) * 0.5;

    // Gold Diamond Prism emblem.
    c.draw_diamond_prism(pad_l + diam_r, cy, diam_r, LP_GOLD, LP_GOLD_TIP, 0.98);

    // Bold FPS readout + baseline-aligned FPS label.
    let mut x = content_x;
    x += c.text_baseline(x, baseline, Face::Numbers, fps_sz, 700, true, fps_color(s.fps), 1.0, Align::Left, &fps_str);
    x += 6.0 * k;
    x += c.text_baseline(x, baseline, Face::Plain, lbl_sz, 600, false, LP_SLATE, 0.95, Align::Left, "FPS");

    if fg_active {
        let dot_x = x + 9.0 * k;
        c.draw_glow_dot(dot_x, cy, 2.0 * k, LP_GOLD, 0.70);
        x = dot_x + 9.0 * k;
        x += c.text_baseline(x, baseline, Face::Numbers, fg_sz, 700, true, LP_GOLD_BRIGHT, 0.98, Align::Left, &fg_str);
        x += 4.5 * k;
        c.text_baseline(x, baseline, Face::Plain, fg_lbl_sz, 600, false, LP_SLATE, 0.92, Align::Left, "FG");
    }

    c
}

/// Mode 2: **`Compact`** (`~448×36` @ 1080p, single-row sleek glass bar).
/// `◆  60 FPS  │  16.7 ms  │  1% 52  │  GPU 91%  │  VRAM 8.4 GB`
fn paint_compact(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let probe = Canvas::new(1, 1);

    let fps_str = if s.fps > 0.05 { format!("{:.0}", s.fps.round()) } else { "--".to_owned() };
    let ms_str = if s.frame_ms > 0.01 { format!("{:.1}", s.frame_ms) } else { "--".to_owned() };
    let low_str = if s.counted { format!("{:.0}", s.low1_fps.round()) } else { "--".to_owned() };
    let gpu_str = s.gpu_busy_pct.map(|p| format!("{p}%"));
    let vram_str = (s.vram_used_bytes > 0).then(|| format!("{:.1} GB", gb(s.vram_used_bytes)));
    let fg_str = (s.generation.0 > 1).then(|| format!("{:.0}", s.screen_fps.round()));

    // Each segment is a list of `(text, face, size, weight, tabular, color, gap_before)`.
    type Token = (String, Face, f32, i32, bool, [u8; 3], f32);
    let mut segs: Vec<Vec<Token>> = Vec::with_capacity(5);

    let mut seg_fps: Vec<Token> = vec![
        (fps_str, Face::Numbers, 16.5 * k, 700, true, fps_color(s.fps), 0.0),
        ("FPS".to_owned(), Face::Plain, 11.0 * k, 600, false, LP_SLATE, 4.5 * k),
    ];
    if let Some(fg) = fg_str {
        seg_fps.push(("·".to_owned(), Face::Plain, 12.0 * k, 600, false, LP_GOLD, 6.0 * k));
        seg_fps.push((fg, Face::Numbers, 15.0 * k, 700, true, LP_GOLD_BRIGHT, 5.0 * k));
        seg_fps.push(("FG".to_owned(), Face::Plain, 10.5 * k, 600, false, LP_SLATE, 3.5 * k));
    }
    segs.push(seg_fps);

    segs.push(vec![
        (ms_str, Face::Numbers, 15.0 * k, 600, true, LP_WHITE, 0.0),
        ("ms".to_owned(), Face::Plain, 11.0 * k, 500, false, LP_SLATE, 4.0 * k),
    ]);

    segs.push(vec![
        ("1%".to_owned(), Face::Plain, 11.0 * k, 600, false, LP_SLATE, 0.0),
        (low_str, Face::Numbers, 15.0 * k, 600, true, LP_WHITE, 5.0 * k),
    ]);

    if let Some(gpu) = gpu_str {
        let col = if s.gpu_busy_pct.unwrap_or(0) >= 95 { LP_GOLD_BRIGHT } else { LP_WHITE };
        segs.push(vec![
            ("GPU".to_owned(), Face::Plain, 11.0 * k, 600, false, LP_SLATE, 0.0),
            (gpu, Face::Numbers, 15.0 * k, 600, true, col, 5.0 * k),
        ]);
    }

    if let Some(vram) = vram_str {
        segs.push(vec![
            ("VRAM".to_owned(), Face::Plain, 11.0 * k, 600, false, LP_SLATE, 0.0),
            (vram, Face::Numbers, 15.0 * k, 600, true, LP_WHITE, 5.0 * k),
        ]);
    }

    let h_f = (36.0 * k).round();
    let pad_l = 14.0 * k;
    let pad_r = 15.0 * k;
    let diam_r = 4.4 * k;
    let div_gap = 11.0 * k;
    let div_w = (1.0 * k).max(1.0);

    let seg_widths: Vec<f32> = segs
        .iter()
        .map(|seg| {
            seg.iter()
                .map(|(txt, face, sz, wt, tab, _, gap)| gap + probe.measure(*face, *sz, *wt, *tab, txt).0)
                .sum()
        })
        .collect();
    let total_segs: f32 = seg_widths.iter().sum();
    let total_divs = if segs.len() > 1 {
        (segs.len() - 1) as f32 * (div_gap * 2.0 + div_w)
    } else {
        0.0
    };
    let start_x = pad_l + diam_r * 2.0 + 9.0 * k;
    let w_f = (start_x + total_segs + total_divs + pad_r).ceil();
    let mut c = Canvas::new(w_f as u32, h_f as u32);

    let card_r = 8.0 * k;
    let inset = 0.5;
    let cw = w_f - 1.0;
    let ch = h_f - 1.0;
    c.fill_rounded_rect_vgrad(inset, inset, cw, ch, card_r, LP_GLASS_TOP, LP_GLASS_BOT, LP_GLASS_ALPHA);
    c.fill_left_accent(inset, inset, cw, ch, card_r, 3.0 * k, LP_GOLD, 0.96);
    c.stroke_rounded_rect(inset, inset, cw, ch, card_r, (1.0 * k).max(1.0), LP_GOLD, LP_BORDER_ALPHA);

    let cy = h_f * 0.5;
    let (_, asc_ref, lead_ref) = probe.measure(Face::Numbers, 16.5 * k, 700, true, "60");
    let baseline = cy + (asc_ref - lead_ref) * 0.5;

    c.draw_diamond_prism(pad_l + diam_r, cy, diam_r, LP_GOLD, LP_GOLD_TIP, 0.98);

    let mut x = start_x;
    let div_h = 16.0 * k;
    for (idx, seg) in segs.iter().enumerate() {
        if idx > 0 {
            x += div_gap;
            c.fill_rect(x, cy - div_h * 0.5, div_w, div_h, LP_GOLD, LP_DIVIDER_ALPHA);
            x += div_w + div_gap;
        }
        for (txt, face, sz, wt, tab, col, gap) in seg {
            x += gap;
            x += c.text_baseline(x, baseline, *face, *sz, *wt, *tab, *col, 1.0, Align::Left, txt);
        }
    }

    c
}

/// Mode 3: **`Detailed`** (`320×152` @ 1080p floating Matte Charcoal luxury card).
/// Header (`◆ LIVINGPRISM` + `GPU %`), Hero (`60 FPS` + `16.7 ms` / `1% LOW 52`),
/// Recessed Frametime Sparkline (`292×42` with 16.7/33.3 ms dashed guides +
/// smooth anti-aliased Warm Gold polyline + vertical amber gradient fill),
/// VRAM progress bar + compact RAM / COPY telemetry footer.
fn paint_detailed(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let w_f = (320.0 * k).round();
    let h_f = (152.0 * k).round();
    let mut c = Canvas::new(w_f as u32, h_f as u32);

    let card_r = 10.0 * k;
    let inset = 0.5;
    let cw = w_f - 1.0;
    let ch = h_f - 1.0;
    c.fill_rounded_rect_vgrad(inset, inset, cw, ch, card_r, LP_GLASS_TOP, LP_GLASS_BOT, LP_GLASS_ALPHA);
    c.fill_top_accent(inset, inset, cw, ch, card_r, (2.0 * k).max(2.0), LP_GOLD_DARK, LP_GOLD, LP_GOLD_TIP, 0.96);
    c.stroke_rounded_rect(inset, inset, cw, ch, card_r, (1.0 * k).max(1.0), LP_GOLD, LP_BORDER_ALPHA);

    let pad = 14.0 * k;
    let right_x = w_f - pad;

    // --- Header row ---
    let hdr_cy = 16.5 * k;
    let diam_r = 3.8 * k;
    c.draw_diamond_prism(pad + diam_r, hdr_cy, diam_r, LP_GOLD, LP_GOLD_TIP, 0.98);
    c.text_centered_y(
        pad + diam_r * 2.0 + 6.0 * k,
        hdr_cy,
        Face::Plain,
        10.0 * k,
        700,
        false,
        LP_SLATE,
        0.95,
        Align::Left,
        "LIVINGPRISM",
    );

    // Right header telemetry: `FG 2x · GPU 91%` or `GPU 91%`
    let mut rx = right_x;
    if let Some(gpu) = s.gpu_busy_pct {
        let gpu_val = format!("{gpu}%");
        let gpu_col = if gpu >= 95 { LP_GOLD_BRIGHT } else { LP_WHITE };
        rx -= c.text_centered_y(rx, hdr_cy, Face::Numbers, 11.5 * k, 700, true, gpu_col, 0.98, Align::Right, &gpu_val);
        rx -= 4.0 * k;
        rx -= c.text_centered_y(rx, hdr_cy, Face::Plain, 10.0 * k, 600, false, LP_SLATE, 0.92, Align::Right, "GPU");
        if s.generation.0 > 1 {
            rx -= 6.0 * k;
            rx -= c.text_centered_y(rx, hdr_cy, Face::Plain, 10.0 * k, 600, false, LP_GOLD, 0.70, Align::Right, "·");
            rx -= 6.0 * k;
        }
    }
    if s.generation.0 > 1 {
        let fg_tag = format!("FG {}x", s.generation.0);
        c.text_centered_y(rx, hdr_cy, Face::Plain, 10.0 * k, 700, true, LP_GOLD_BRIGHT, 0.95, Align::Right, &fg_tag);
    }

    // Subtle hairline separator beneath header.
    c.fill_rect(pad, 26.5 * k, w_f - 2.0 * pad, (1.0 * k).max(1.0), LP_GOLD, 0.14);

    // --- Hero row ---
    let hero_base = 57.5 * k;
    let fps_str = if s.fps > 0.05 { format!("{:.0}", s.fps.round()) } else { "--".to_owned() };
    let mut hx = pad;
    hx += c.text_baseline(hx, hero_base, Face::Numbers, 32.0 * k, 700, true, fps_color(s.fps), 1.0, Align::Left, &fps_str);
    hx += 5.5 * k;
    hx += c.text_baseline(hx, hero_base, Face::Plain, 12.0 * k, 600, false, LP_SLATE, 0.95, Align::Left, "FPS");
    if s.generation.0 > 1 {
        hx += 6.0 * k;
        let fg_rate = format!("({:.0})", s.screen_fps.round());
        c.text_baseline(hx, hero_base, Face::Numbers, 13.5 * k, 600, true, LP_GOLD_BRIGHT, 0.92, Align::Left, &fg_rate);
    }

    // Right-aligned frametime & 1% low stack.
    let ms_val = if s.frame_ms > 0.01 { format!("{:.1}", s.frame_ms) } else { "--".to_owned() };
    let ms_base = 43.0 * k;
    let mut mx = right_x;
    mx -= c.text_baseline(mx, ms_base, Face::Plain, 11.0 * k, 500, false, LP_SLATE, 0.92, Align::Right, "ms");
    mx -= 3.5 * k;
    c.text_baseline(mx, ms_base, Face::Numbers, 15.5 * k, 700, true, LP_WHITE, 0.98, Align::Right, &ms_val);

    let low_val = if s.counted { format!("{:.0}", s.low1_fps.round()) } else { "--".to_owned() };
    let low_base = 57.5 * k;
    let mut lx = right_x;
    lx -= c.text_baseline(lx, low_base, Face::Numbers, 13.0 * k, 600, true, LP_GOLD_BRIGHT, 0.96, Align::Right, &low_val);
    lx -= 4.5 * k;
    c.text_baseline(lx, low_base, Face::Plain, 10.0 * k, 600, false, LP_SLATE, 0.90, Align::Right, "1% LOW");

    // --- Frametime Sparkline Well (`292×42` @ 1080p) ---
    let well_x = pad;
    let well_y = 65.0 * k;
    let well_w = w_f - 2.0 * pad;
    let well_h = 42.0 * k;
    let well_r = 6.0 * k;
    c.fill_rounded_rect(well_x, well_y, well_w, well_h, well_r, LP_WELL, LP_WELL_ALPHA);
    c.stroke_rounded_rect(well_x, well_y, well_w, well_h, well_r, (1.0 * k).max(1.0), LP_GOLD, 0.16);

    let max_sample = s.history_ms.iter().copied().fold(0.0f32, f32::max);
    let y_max = if max_sample <= 33.3 {
        40.0
    } else if max_sample <= 50.0 {
        55.0
    } else {
        (max_sample * 1.15).min(100.0)
    };
    let plot_y0 = well_y + 4.0 * k;
    let plot_h = well_h - 7.0 * k;
    let guide_y = |ms: f32| plot_y0 + (1.0 - (ms / y_max).clamp(0.0, 1.0)) * plot_h;
    for &(ms_mark, tag) in &[(33.3f32, "33ms"), (16.7f32, "16ms")] {
        let gy = guide_y(ms_mark);
        c.draw_dashed_hline(
            well_x + 5.0 * k,
            well_x + well_w - 28.0 * k,
            gy,
            (1.0 * k).max(1.0),
            3.0 * k,
            3.0 * k,
            LP_SLATE,
            0.22,
        );
        c.text_centered_y(
            well_x + well_w - 4.0 * k,
            gy,
            Face::Plain,
            8.5 * k,
            500,
            true,
            LP_SLATE,
            0.52,
            Align::Right,
            tag,
        );
    }
    c.draw_sparkline(
        well_x,
        well_y,
        well_w,
        well_h,
        well_r,
        32.0 * k,
        &s.history_ms,
        y_max,
        (1.65 * k).max(1.2),
        LP_GOLD,
        LP_GOLD_TIP,
        LP_GOLD,
    );

    // --- Footer: VRAM + 4 px progress bar + RAM / COPY ---
    let vram_base = 121.0 * k;
    let vram_used_gb = gb(s.vram_used_bytes);
    let vram_bud_gb = gb(s.vram_budget_bytes);
    let vram_frac = if s.vram_budget_bytes > 0 {
        (s.vram_used_bytes as f64 / s.vram_budget_bytes as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let mut vx = pad;
    vx += c.text_baseline(vx, vram_base, Face::Plain, 10.0 * k, 600, false, LP_SLATE, 0.92, Align::Left, "VRAM");
    vx += 5.5 * k;
    let vram_label = if s.vram_budget_bytes > 0 {
        format!("{vram_used_gb:.1} / {vram_bud_gb:.1} GB")
    } else if s.vram_used_bytes > 0 {
        format!("{vram_used_gb:.1} GB")
    } else {
        "--".to_owned()
    };
    c.text_baseline(vx, vram_base, Face::Numbers, 11.5 * k, 600, true, LP_WHITE, 0.96, Align::Left, &vram_label);

    if s.vram_budget_bytes > 0 {
        let pct = (vram_frac * 100.0).round() as u32;
        let pct_col = if pct >= 95 { LP_CORAL } else { LP_GOLD };
        c.text_baseline(right_x, vram_base, Face::Numbers, 11.0 * k, 600, true, pct_col, 0.95, Align::Right, &format!("{pct}%"));
    }

    // 4 px rounded Warm Gold VRAM bar.
    let bar_y = 126.0 * k;
    let bar_h = (4.0 * k).max(3.0);
    let bar_r = bar_h * 0.5;
    c.fill_rounded_rect(pad, bar_y, well_w, bar_h, bar_r, LP_TRACK, 0.95);
    let fill_w = (well_w * vram_frac).max(if vram_frac > 0.005 { bar_h } else { 0.0 });
    if fill_w > 0.0 {
        if vram_frac >= 0.95 {
            c.fill_rounded_rect(pad, bar_y, fill_w, bar_h, bar_r, LP_CORAL, 0.98);
        } else {
            c.fill_rounded_rect_grad_h(pad, bar_y, fill_w, bar_h, bar_r, LP_GOLD_DARK, LP_GOLD, LP_GOLD_BRIGHT, 0.98);
        }
    }

    // Compact bottom line: `RAM 11.2 GB   │   COPY 0.3 MB/f`
    let bot_base = 143.5 * k;
    let ram_str = if s.ram_bytes > 0 {
        format!("{:.1} GB", gb(s.ram_bytes))
    } else {
        "--".to_owned()
    };
    let mut bx = pad;
    bx += c.text_baseline(bx, bot_base, Face::Plain, 10.0 * k, 600, false, LP_SLATE, 0.90, Align::Left, "RAM");
    bx += 5.0 * k;
    c.text_baseline(bx, bot_base, Face::Numbers, 11.0 * k, 600, true, LP_WHITE, 0.92, Align::Left, &ram_str);

    let copy_str = format!("{:.1} MB/f", s.copy_mb);
    let mut cx_r = right_x;
    cx_r -= c.text_baseline(cx_r, bot_base, Face::Numbers, 11.0 * k, 600, true, LP_WHITE, 0.92, Align::Right, &copy_str);
    cx_r -= 5.0 * k;
    c.text_baseline(cx_r, bot_base, Face::Plain, 10.0 * k, 600, false, LP_SLATE, 0.90, Align::Right, "COPY");

    c
}

fn parse_menu_lang_arabic(raw: Option<&str>) -> Option<bool> {
    let v = raw?.trim();
    if v.is_empty() {
        return None;
    }
    let low = v.to_ascii_lowercase();
    if low == "ar" || low == "arabic" || low.starts_with("ar-") || low.starts_with("ar_") {
        Some(true)
    } else if low == "en" || low == "english" || low.starts_with("en-") || low.starts_with("en_") {
        Some(false)
    } else {
        None
    }
}

fn arabic_vice_ini_enabled(ini: &str) -> bool {
    let mut section = String::new();
    let mut enabled = true;
    for raw in ini.strip_prefix('\u{feff}').unwrap_or(ini).lines() {
        let line = raw.split([';', '#']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[')
            && let Some(name) = rest.strip_suffix(']')
        {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if !matches!(
            section.as_str(),
            "" | "general" | "arabicvice" | "mod" | "settings" | "main" | "config"
        ) {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim().eq_ignore_ascii_case("enabled") {
            match v.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "off" | "no" => enabled = false,
                "1" | "true" | "on" | "yes" => enabled = true,
                _ => {}
            }
        }
    }
    enabled
}

fn arabic_vice_dll_active(dll: &std::path::Path) -> bool {
    if !dll.is_file() {
        return false;
    }
    let direct_ini = dll.with_extension("ini");
    if direct_ini.is_file()
        && let Ok(text) = std::fs::read_to_string(&direct_ini)
    {
        return arabic_vice_ini_enabled(&text);
    }
    if let Some(parent) = dll.parent()
        && parent.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ArabicVice"))
        && let Some(grandparent) = parent.parent()
    {
        let parent_ini = grandparent.join("ArabicVice.ini");
        if parent_ini.is_file()
            && let Ok(text) = std::fs::read_to_string(&parent_ini)
        {
            return arabic_vice_ini_enabled(&text);
        }
    }
    true
}

fn arabic_vice_active() -> bool {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
        use windows_sys::core::w;
        // SAFETY: `GetModuleHandleW` is read-only and accepts a static UTF-16 module name.
        let hmod = unsafe { GetModuleHandleW(w!("ArabicVice.dll")) };
        if !hmod.is_null() {
            let mut buf = vec![0u16; 32_768];
            // SAFETY: `hmod` is a valid loaded module handle and `buf` has `buf.len()` UTF-16 units.
            let len = unsafe { GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if len > 0 && len < buf.len() {
                let path = std::path::PathBuf::from(OsString::from_wide(&buf[..len]));
                return arabic_vice_dll_active(&path);
            }
            return true;
        }
    }
    let check_root = |root: &std::path::Path| -> bool {
        arabic_vice_dll_active(&root.join("mods").join("ArabicVice.dll"))
            || arabic_vice_dll_active(&root.join("mods").join("ArabicVice").join("ArabicVice.dll"))
    };
    if let Ok(mods_dir) = std::env::var("LARP_MODS_DIR") {
        let p = std::path::PathBuf::from(mods_dir.trim());
        if arabic_vice_dll_active(&p.join("ArabicVice.dll"))
            || arabic_vice_dll_active(&p.join("ArabicVice").join("ArabicVice.dll"))
        {
            return true;
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        if check_root(dir) {
            return true;
        }
        if let Some(parent) = dir.parent()
            && check_root(parent)
        {
            return true;
        }
    }
    if let Ok(cwd) = std::env::current_dir()
        && check_root(&cwd)
    {
        return true;
    }
    false
}

fn is_arabic_overlay() -> bool {
    static EXPLICIT: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    if let Some(explicit) = *EXPLICIT
        .get_or_init(|| parse_menu_lang_arabic(std::env::var("LARP_MENU_LANG").ok().as_deref()))
    {
        return explicit;
    }
    if larp_core::i18n::language().starts_with("ar") {
        return true;
    }
    static ARABIC_VICE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ARABIC_VICE.get_or_init(arabic_vice_active)
}

/// Top-center bespoke `LivingPrism` `"Optimizing Shaders"` / `"Loading Shader Cache"` card
/// (`436×70` @ 1080p, Matte Charcoal `#101114 @ 230/255`, `1 px` Warm Gold border,
/// Gold Diamond Prism, Warm Gold 3-stop gradient bar + leading glow, calm subtitle).
/// Uses Windows GDI `Segoe UI` + `ETO_RTLREADING` so Arabic renders cleanly without fallback boxes.
pub(super) fn paint_pipeline_card(made: u64, of: u64, loading_cache: bool, height: u32) -> Canvas {
    paint_pipeline_card_lang(made, of, loading_cache, height, is_arabic_overlay())
}

pub(super) fn paint_pipeline_card_lang(
    made: u64,
    of: u64,
    loading_cache: bool,
    height: u32,
    arabic: bool,
) -> Canvas {
    let k = scale(height);
    let w_f = (436.0 * k).round();
    let h_f = (70.0 * k).round();
    let mut c = Canvas::new(w_f as u32, h_f as u32);

    let card_r = 10.0 * k;
    let inset = 0.5;
    let cw = w_f - 1.0;
    let ch = h_f - 1.0;
    c.fill_rounded_rect_vgrad(inset, inset, cw, ch, card_r, LP_GLASS_TOP, LP_GLASS, LP_SHADER_GLASS_ALPHA);
    c.fill_top_accent(inset, inset, cw, ch, card_r, (2.0 * k).max(2.0), LP_GOLD_DARK, LP_GOLD, LP_GOLD_TIP, 0.96);
    c.stroke_rounded_rect(inset, inset, cw, ch, card_r, (1.0 * k).max(1.0), LP_GOLD, LP_SHADER_BORDER_ALPHA);

    let pad = 16.0 * k;
    let right_x = w_f - pad;
    let top_cy = 20.5 * k;
    let diam_r = 4.8 * k;

    let frac = if of == 0 {
        1.0f32
    } else {
        (made.min(of) as f64 / of as f64) as f32
    };
    let pct = if of == 0 || made >= of {
        100u32
    } else {
        (frac * 100.0).round().min(99.0) as u32
    };
    let count_str = format!("({} / {})", format_commas(made.min(of)), format_commas(of));
    let pct_str = format!("{pct}%");

    if arabic {
        // Top-right (RTL): Gold Diamond Prism + localized Arabic title.
        c.draw_diamond_prism(right_x - diam_r, top_cy, diam_r, LP_GOLD, LP_GOLD_TIP, 0.98);
        let title = if loading_cache {
            if larp_core::i18n::language().starts_with("ar") {
                larp_core::i18n::text("overlay.loading_pipelines")
            } else {
                "تحميل ذاكرة التظليل"
            }
        } else if larp_core::i18n::language().starts_with("ar") {
            larp_core::i18n::text("overlay.compiling_pipelines")
        } else {
            "تحسين المظلّلات"
        };
        c.text_centered_y(
            right_x - diam_r * 2.0 - 8.5 * k,
            top_cy,
            Face::Plain,
            14.0 * k,
            600,
            false,
            LP_WHITE,
            0.98,
            Align::Right,
            title,
        );

        // Top-left (RTL): bold Warm Gold `74%` + muted `(62,410 / 84,705)`.
        let mut lx = pad;
        lx += c.text_centered_y(lx, top_cy, Face::Numbers, 14.5 * k, 700, true, LP_GOLD, 1.0, Align::Left, &pct_str);
        lx += 7.0 * k;
        c.text_centered_y(lx, top_cy + 0.5 * k, Face::Plain, 11.0 * k, 400, true, LP_SLATE, 0.90, Align::Left, &count_str);
    } else {
        // Top-left: Gold Diamond Prism + title.
        c.draw_diamond_prism(pad + diam_r, top_cy, diam_r, LP_GOLD, LP_GOLD_TIP, 0.98);
        let title = if loading_cache { "Loading Shader Cache" } else { "Optimizing Shaders" };
        c.text_centered_y(
            pad + diam_r * 2.0 + 8.5 * k,
            top_cy,
            Face::Plain,
            14.0 * k,
            600,
            false,
            LP_WHITE,
            0.98,
            Align::Left,
            title,
        );

        // Top-right: bold Warm Gold `74%` + muted `(62,410 / 84,705)`.
        let mut rx = right_x;
        rx -= c.text_centered_y(rx, top_cy + 0.5 * k, Face::Plain, 11.0 * k, 400, true, LP_SLATE, 0.90, Align::Right, &count_str);
        rx -= 7.0 * k;
        c.text_centered_y(rx, top_cy, Face::Numbers, 14.5 * k, 700, true, LP_GOLD, 1.0, Align::Right, &pct_str);
    }

    // Middle: 6 px rounded dark track + Warm Gold 3-stop gradient bar + soft tip glow.
    let bar_y = 35.5 * k;
    let bar_h = (6.0 * k).max(4.0);
    let bar_w = w_f - 2.0 * pad;
    let bar_r = bar_h * 0.5;
    c.fill_rounded_rect(pad, bar_y, bar_w, bar_h, bar_r, LP_TRACK, 0.96);
    c.stroke_rounded_rect(pad, bar_y, bar_w, bar_h, bar_r, (1.0 * k).max(1.0), LP_GOLD, 0.14);
    let fill_w = (bar_w * frac).max(if frac > 0.002 { bar_h } else { 0.0 });
    if fill_w > 0.0 {
        c.fill_rounded_rect_grad_h(
            pad,
            bar_y,
            fill_w,
            bar_h,
            bar_r,
            LP_GOLD_DARK,
            LP_GOLD,
            LP_GOLD_TIP,
            0.98,
        );
        let tip_x = (pad + fill_w - bar_r * 0.4).clamp(pad + bar_r, pad + bar_w - bar_r);
        let tip_y = bar_y + bar_h * 0.5;
        c.draw_glow_dot(tip_x, tip_y, 7.5 * k, LP_GOLD_TIP, 0.48);
        c.draw_glow_dot(tip_x, tip_y, 3.0 * k, LP_WHITE, 0.55);
    }

    // Bottom calm caption.
    if arabic {
        let subtitle = if loading_cache {
            "جارٍ تجهيز المظلّلات المخزّنة للعب سلس"
        } else {
            "تحسين التشغيل الأول — التشغيلات القادمة تبدأ خلال ثوانٍ"
        };
        c.text_centered_y(
            right_x,
            54.5 * k,
            Face::Plain,
            11.0 * k,
            400,
            false,
            LP_MUTED,
            0.92,
            Align::Right,
            subtitle,
        );
    } else {
        let subtitle = if loading_cache {
            "Warming cached shaders for smooth gameplay"
        } else {
            "First-launch optimization — future launches start in seconds"
        };
        c.text_centered_y(
            pad,
            54.5 * k,
            Face::Plain,
            11.0 * k,
            400,
            false,
            LP_MUTED,
            0.92,
            Align::Left,
            subtitle,
        );
    }

    c
}
