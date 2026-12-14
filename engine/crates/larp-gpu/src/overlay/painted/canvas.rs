//! Premultiplied RGBA software canvas with supersampled Windows GDI typography,
//! exact `GetTextMetricsW` baseline/center alignment, SDF anti-aliased rounded
//! shapes, geometric `LivingPrism` Gold Diamond Prism emblem, and smooth
//! anti-aliased frametime sparklines.

use std::cell::RefCell;

/// A premultiplied RGBA picture (bytes R, G, B, A).
pub(crate) struct Canvas {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// Font face selection (Windows 10/11 system typography).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Face {
    #[default]
    Plain,
    Numbers,
}

impl Face {
    fn name(self) -> &'static str {
        match self {
            Face::Plain => "Segoe UI",
            Face::Numbers => "Bahnschrift SemiBold",
        }
    }
}

/// Horizontal text alignment relative to `x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Right,
    #[allow(dead_code)]
    Center,
}

/// Cached supersampled glyph bitmap plus exact unpadded typographic metrics.
struct GlyphRun {
    advance: f32,
    ascent: f32,
    internal_leading: f32,
    w: u32,
    h: u32,
    mask: Vec<u8>,
}

/// Signed distance from `(px, py)` to a rounded rectangle `[x, x+w] x [y, y+h]`
/// with corner radius `r`. Negative inside, positive outside.
#[inline]
fn sdf_rounded_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let half_w = w * 0.5;
    let half_h = h * 0.5;
    let rad = r.min(half_w).min(half_h).max(0.0);
    let qx = (px - (x + half_w)).abs() - (half_w - rad);
    let qy = (py - (y + half_h)).abs() - (half_h - rad);
    let out = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    out + inside - rad
}

#[inline]
fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        (f32::from(a[0]) + (f32::from(b[0]) - f32::from(a[0])) * t).round() as u8,
        (f32::from(a[1]) + (f32::from(b[1]) - f32::from(a[1])) * t).round() as u8,
        (f32::from(a[2]) + (f32::from(b[2]) - f32::from(a[2])) * t).round() as u8,
    ]
}

impl Canvas {
    pub fn new(w: u32, h: u32) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; (w as usize) * (h as usize) * 4],
        }
    }

    /// Porter-Duff source-over composite in premultiplied RGBA.
    #[inline]
    pub fn put(&mut self, x: i32, y: i32, [r, g, b]: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || !alpha.is_finite() || alpha <= 0.0005 {
            return;
        }
        let a = alpha.min(1.0);
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let keep = 1.0 - a;
        let p = &mut self.px[i..i + 4];
        p[0] = (f32::from(r) * a + f32::from(p[0]) * keep).round().min(255.0) as u8;
        p[1] = (f32::from(g) * a + f32::from(p[1]) * keep).round().min(255.0) as u8;
        p[2] = (f32::from(b) * a + f32::from(p[2]) * keep).round().min(255.0) as u8;
        p[3] = (255.0 * a + f32::from(p[3]) * keep).round().min(255.0) as u8;
    }

    /// Anti-aliased solid or vertically-graded rounded rectangle via exact SDF.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect_vgrad(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        top: [u8; 3],
        bot: [u8; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        let inv_h = 1.0 / h.max(1.0);
        for py in y0..y1 {
            let cy = py as f32 + 0.5;
            let color = lerp_rgb(top, bot, (cy - y) * inv_h);
            for px in x0..x1 {
                let cx = px as f32 + 0.5;
                let d = sdf_rounded_rect(cx, cy, x, y, w, h, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        self.fill_rounded_rect_vgrad(x, y, w, h, r, color, color, alpha);
    }

    /// Three-stop horizontal gradient clipped smoothly to an SDF rounded rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect_grad_h(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        c0: [u8; 3],
        c1: [u8; 3],
        c2: [u8; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        let inv_w = 1.0 / w.max(1.0);
        for py in y0..y1 {
            let cy = py as f32 + 0.5;
            for px in x0..x1 {
                let cx = px as f32 + 0.5;
                let d = sdf_rounded_rect(cx, cy, x, y, w, h, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let t = ((cx - x) * inv_w).clamp(0.0, 1.0);
                    let color = if t < 0.55 {
                        lerp_rgb(c0, c1, t / 0.55)
                    } else {
                        lerp_rgb(c1, c2, (t - 0.55) / 0.45)
                    };
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Anti-aliased inner hairline border along an SDF rounded rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        thickness: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || thickness <= 0.0 || alpha <= 0.0 {
            return;
        }
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        let half_t = thickness * 0.5;
        let center_d = -half_t;
        for py in y0..y1 {
            let cy = py as f32 + 0.5;
            for px in x0..x1 {
                let cx = px as f32 + 0.5;
                let d = sdf_rounded_rect(cx, cy, x, y, w, h, r);
                let ring = (d - center_d).abs() - half_t;
                let cov = (0.5 - ring).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Left vertical accent strip (`bar_w` wide) clipped cleanly inside the outer rounded card.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_left_accent(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        bar_w: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + bar_w + 1.0).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        for py in y0..y1 {
            let cy = py as f32 + 0.5;
            for px in x0..x1 {
                let cx = px as f32 + 0.5;
                let outer = (0.5 - sdf_rounded_rect(cx, cy, x, y, w, h, r)).clamp(0.0, 1.0);
                let strip = (x + bar_w - cx + 0.5).clamp(0.0, 1.0);
                let cov = outer * strip;
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Top horizontal accent strip (`bar_h` tall) clipped cleanly inside the outer rounded card.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_top_accent(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        bar_h: f32,
        c0: [u8; 3],
        c1: [u8; 3],
        c2: [u8; 3],
        alpha: f32,
    ) {
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + bar_h + 1.0).ceil() as i32 + 1).min(self.h as i32);
        let inv_w = 1.0 / w.max(1.0);
        for py in y0..y1 {
            let cy = py as f32 + 0.5;
            for px in x0..x1 {
                let cx = px as f32 + 0.5;
                let outer = (0.5 - sdf_rounded_rect(cx, cy, x, y, w, h, r)).clamp(0.0, 1.0);
                let strip = (y + bar_h - cy + 0.5).clamp(0.0, 1.0);
                let cov = outer * strip;
                if cov > 0.0 {
                    let t = ((cx - x) * inv_w).clamp(0.0, 1.0);
                    let color = if t < 0.5 {
                        lerp_rgb(c0, c1, t * 2.0)
                    } else {
                        lerp_rgb(c1, c2, (t - 0.5) * 2.0)
                    };
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Crisp axis-aligned rectangle (e.g. hairline vertical dividers).
    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [u8; 3], alpha: f32) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let x0 = (x.floor() as i32).max(0);
        let y0 = (y.floor() as i32).max(0);
        let x1 = ((x + w).ceil() as i32).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32).min(self.h as i32);
        for py in y0..y1 {
            let cy = py as f32;
            let cov_y = ((cy + 1.0).min(y + h) - cy.max(y)).clamp(0.0, 1.0);
            for px in x0..x1 {
                let cx = px as f32;
                let cov_x = ((cx + 1.0).min(x + w) - cx.max(x)).clamp(0.0, 1.0);
                let cov = cov_x * cov_y;
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Faint dashed horizontal guide line (e.g. 16.7 ms / 33.3 ms sparkline guides).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_dashed_hline(
        &mut self,
        x0: f32,
        x1: f32,
        y: f32,
        thickness: f32,
        dash: f32,
        gap: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        let mut cx = x0;
        let step = (dash + gap).max(1.0);
        while cx < x1 {
            let end = (cx + dash).min(x1);
            self.fill_rect(cx, y - thickness * 0.5, end - cx, thickness, color, alpha);
            cx += step;
        }
    }

    /// Geometric `LivingPrism` Gold Diamond Prism emblem (`◆`) with faceted
    /// bright upper-left prism bevel and warm gold lower-right bevel.
    pub fn draw_diamond_prism(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        primary: [u8; 3],
        highlight: [u8; 3],
        alpha: f32,
    ) {
        if radius <= 0.5 || alpha <= 0.0 {
            return;
        }
        let x0 = ((cx - radius - 1.5).floor() as i32).max(0);
        let y0 = ((cy - radius - 1.5).floor() as i32).max(0);
        let x1 = ((cx + radius + 1.5).ceil() as i32).min(self.w as i32);
        let y1 = ((cy + radius + 1.5).ceil() as i32).min(self.h as i32);
        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                // Euclidean distance to the diamond edge = (|dx| + |dy| - r) / sqrt(2).
                let dist = (dx.abs() + dy.abs() - radius) * inv_sqrt2;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    // Subtle upper-left specular prism facet.
                    let facet = ((0.5 - (dx + dy) / (2.0 * radius)).clamp(0.0, 1.0)).powf(1.3);
                    let color = lerp_rgb(primary, highlight, facet * 0.85);
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Soft radial glow (used on progress bar leading tip & sparkline latest dot).
    pub fn draw_glow_dot(&mut self, cx: f32, cy: f32, radius: f32, color: [u8; 3], alpha: f32) {
        if radius <= 0.0 || alpha <= 0.0 {
            return;
        }
        let x0 = ((cx - radius - 1.0).floor() as i32).max(0);
        let y0 = ((cy - radius - 1.0).floor() as i32).max(0);
        let x1 = ((cx + radius + 1.0).ceil() as i32).min(self.w as i32);
        let y1 = ((cy + radius + 1.0).ceil() as i32).min(self.h as i32);
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let d = dx.hypot(dy);
                if d < radius {
                    let u = 1.0 - d / radius;
                    let falloff = u * u;
                    self.put(px, py, color, alpha * falloff);
                }
            }
        }
    }

    /// Smooth anti-aliased line segment via analytic point-to-segment distance.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_line_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: [u8; 3],
        alpha: f32,
    ) {
        if width <= 0.0 || alpha <= 0.0 {
            return;
        }
        let half = width * 0.5;
        let pad = half + 1.5;
        let min_x = (x0.min(x1) - pad).floor().max(0.0) as i32;
        let max_x = (x0.max(x1) + pad).ceil().min(self.w as f32) as i32;
        let min_y = (y0.min(y1) - pad).floor().max(0.0) as i32;
        let max_y = (y0.max(y1) + pad).ceil().min(self.h as f32) as i32;
        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;
        for py in min_y..max_y {
            let cy = py as f32 + 0.5;
            for px in min_x..max_x {
                let cx = px as f32 + 0.5;
                let t = if len_sq > 1e-6 {
                    (((cx - x0) * vx + (cy - y0) * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dx = cx - (x0 + vx * t);
                let dy = cy - (y0 + vy * t);
                let dist = dx.hypot(dy) - half;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.put(px, py, color, alpha * cov);
                }
            }
        }
    }

    /// Renders a smooth continuous frametime sparkline with a soft translucent
    /// vertical amber gradient fill underneath, clipped strictly inside the
    /// rounded graph well.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_sparkline(
        &mut self,
        well_x: f32,
        well_y: f32,
        well_w: f32,
        well_h: f32,
        well_r: f32,
        pad_right: f32,
        samples: &[f32],
        y_max: f32,
        stroke_w: f32,
        line_color: [u8; 3],
        tip_color: [u8; 3],
        fill_color: [u8; 3],
    ) {
        if samples.len() < 2 || well_w <= 4.0 || well_h <= 4.0 || !y_max.is_finite() || y_max <= 0.0 {
            return;
        }
        let pad_left = 4.5;
        let pad_top = 4.0;
        let pad_bot = 3.0;
        let plot_x0 = well_x + pad_left;
        let plot_w = (well_w - pad_left - pad_right.max(4.5)).max(1.0);
        let plot_y0 = well_y + pad_top;
        let plot_h = (well_h - pad_top - pad_bot).max(1.0);
        let well_bottom = well_y + well_h;
        let n = samples.len();
        let points: Vec<(f32, f32)> = samples
            .iter()
            .enumerate()
            .map(|(i, &ms)| {
                let fx = i as f32 / (n - 1) as f32;
                let safe_ms = if ms.is_finite() { ms } else { 0.0 };
                let fy = (safe_ms / y_max).clamp(0.0, 1.0);
                (plot_x0 + fx * plot_w, plot_y0 + (1.0 - fy) * plot_h)
            })
            .collect();

        // 1. Vertical translucent amber gradient fill underneath the curve (58/255 -> 0).
        let max_fill_alpha = 58.0 / 255.0;
        let x_start = (plot_x0.floor() as i32).max(0);
        let x_end = ((plot_x0 + plot_w).ceil() as i32).min(self.w as i32);
        let y_end = (well_bottom.ceil() as i32).min(self.h as i32);
        for px in x_start..x_end {
            let cx = px as f32 + 0.5;
            if cx < plot_x0 || cx > plot_x0 + plot_w {
                continue;
            }
            let pos = ((cx - plot_x0) / plot_w) * (n - 1) as f32;
            let idx = (pos.floor() as usize).min(n - 2);
            let frac = (pos - idx as f32).clamp(0.0, 1.0);
            let curve_y = points[idx].1 + (points[idx + 1].1 - points[idx].1) * frac;
            let y_start = (curve_y.floor() as i32).max(well_y.floor() as i32).max(0);
            let span = (well_bottom - curve_y).max(1.0);
            for py in y_start..y_end {
                let cy = py as f32 + 0.5;
                if cy < curve_y {
                    continue;
                }
                let clip = (0.5 - sdf_rounded_rect(cx, cy, well_x, well_y, well_w, well_h, well_r))
                    .clamp(0.0, 1.0);
                if clip <= 0.0 {
                    continue;
                }
                let t = ((cy - curve_y) / span).clamp(0.0, 1.0);
                let grad = (1.0 - t).powf(1.25) * max_fill_alpha;
                self.put(px, py, fill_color, grad * clip);
            }
        }

        // 2. Crisp anti-aliased continuous Warm Gold polyline.
        for seg in points.windows(2) {
            self.draw_line_aa(seg[0].0, seg[0].1, seg[1].0, seg[1].1, stroke_w, line_color, 0.96);
        }

        // 3. Soft bright gold accent dot at the latest frame sample.
        if let Some(&(lx, ly)) = points.last() {
            self.draw_glow_dot(lx, ly, stroke_w * 2.8, tip_color, 0.55);
            self.draw_glow_dot(lx, ly, stroke_w * 1.15, tip_color, 0.95);
        }
    }

    /// Measures `(advance_px, ascent_px, internal_leading_px)` using the cached GDI font.
    pub fn measure(&self, face: Face, size: f32, weight: i32, tabular: bool, text: &str) -> (f32, f32, f32) {
        GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(face);
            g.cached(size, weight, tabular, text)
                .map_or((0.0, size * 0.8, 0.0), |run| (run.advance, run.ascent, run.internal_leading))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_glyph_run(
        &mut self,
        run: &GlyphRun,
        x: f32,
        y0_f: f32,
        color: [u8; 3],
        alpha: f32,
        align: Align,
        shadow: bool,
    ) -> f32 {
        let x0 = match align {
            Align::Left => x,
            Align::Right => x - run.advance,
            Align::Center => x - run.advance * 0.5,
        }
        .round() as i32;
        let y0 = y0_f.round() as i32;
        let (w, h, mask) = (run.w, run.h, &run.mask);
        if shadow {
            for yy in 0..h {
                for xx in 0..w {
                    let m = mask[(yy * w + xx) as usize];
                    if m > 0 {
                        self.put(
                            x0 + xx as i32,
                            y0 + yy as i32 + 1,
                            [0, 0, 0],
                            0.42 * alpha * f32::from(m) / 255.0,
                        );
                    }
                }
            }
        }
        for yy in 0..h {
            for xx in 0..w {
                let m = mask[(yy * w + xx) as usize];
                if m > 0 {
                    self.put(
                        x0 + xx as i32,
                        y0 + yy as i32,
                        color,
                        alpha * f32::from(m) / 255.0,
                    );
                }
            }
        }
        run.advance
    }

    /// Draws crisp anti-aliased text anchored to an exact typographic baseline (`baseline_y`).
    #[allow(clippy::too_many_arguments)]
    pub fn text_baseline(
        &mut self,
        x: f32,
        baseline_y: f32,
        face: Face,
        size: f32,
        weight: i32,
        tabular: bool,
        color: [u8; 3],
        alpha: f32,
        align: Align,
        text: &str,
    ) -> f32 {
        let Some(run) = GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(face);
            g.cached(size, weight, tabular, text)
        }) else {
            return 0.0;
        };
        let y0 = baseline_y - run.ascent;
        self.blit_glyph_run(&run, x, y0, color, alpha, align, true)
    }

    /// Draws crisp anti-aliased text vertically centered on its visual cap-height center (`center_y`).
    #[allow(clippy::too_many_arguments)]
    pub fn text_centered_y(
        &mut self,
        x: f32,
        center_y: f32,
        face: Face,
        size: f32,
        weight: i32,
        tabular: bool,
        color: [u8; 3],
        alpha: f32,
        align: Align,
        text: &str,
    ) -> f32 {
        let Some(run) = GDI.with(|g| {
            let mut g = g.borrow_mut();
            let g = g.get_or_insert_with(Gdi::new);
            g.choose(face);
            g.cached(size, weight, tabular, text)
        }) else {
            return 0.0;
        };
        let cap_mid = (run.internal_leading + run.ascent) * 0.5;
        let y0 = center_y - cap_mid;
        self.blit_glyph_run(&run, x, y0, color, alpha, align, true)
    }
}

fn is_digit(unit: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&unit)
}

fn use_tabular_digits(tabular: bool, wide: &[u16]) -> bool {
    tabular
        && wide.iter().any(|&u| is_digit(u))
        && !wide.iter().any(|u| (0xD800..0xE000).contains(u))
}

thread_local! {
    static GDI: RefCell<Option<Gdi>> = const { RefCell::new(None) };
}

/// Thread-local memory DC and 32-bit DIB section for supersampled GDI text rendering.
struct Gdi {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    bits: *mut u8,
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    old_bitmap: windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
    old_font: windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
    bw: u32,
    bh: u32,
    fonts: Vec<((Face, u32, i32), windows_sys::Win32::Graphics::Gdi::HFONT)>,
    face: Face,
    found: std::collections::HashMap<Face, bool>,
    cache: std::collections::HashMap<(Face, u32, i32, bool, String), std::rc::Rc<GlyphRun>>,
}

impl Drop for Gdi {
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::{DeleteDC, DeleteObject, SelectObject};
        // SAFETY: restore stock GDI objects strictly before deleting our owned handles.
        unsafe {
            if !self.dc.is_null() {
                if !self.old_font.is_null() {
                    SelectObject(self.dc, self.old_font);
                }
                if !self.old_bitmap.is_null() {
                    SelectObject(self.dc, self.old_bitmap);
                }
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            for &(_, font) in &self.fonts {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

impl Gdi {
    fn new() -> Gdi {
        use windows_sys::Win32::Graphics::Gdi::*;
        let (bw, bh) = (4096u32, 512u32);
        // SAFETY: private memory DC and 32-bit top-down DIB section owned by this thread.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = bw as i32;
            bi.bmiHeader.biHeight = -(bh as i32);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            let old_bitmap = if !dc.is_null() && !bmp.is_null() {
                SelectObject(dc, bmp)
            } else {
                std::ptr::null_mut()
            };
            if !dc.is_null() {
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, 0x00FF_FFFF);
            }
            Gdi {
                dc,
                bits: bits.cast(),
                bitmap: bmp,
                old_bitmap,
                old_font: std::ptr::null_mut(),
                bw,
                bh,
                fonts: Vec::new(),
                face: Face::Plain,
                found: std::collections::HashMap::new(),
                cache: std::collections::HashMap::new(),
            }
        }
    }

    fn choose(&mut self, face: Face) {
        use windows_sys::Win32::Graphics::Gdi::GetTextFaceW;
        if face != Face::Plain && !self.found.contains_key(&face) {
            self.face = face;
            self.font(20.0, 600);
            let mut name = [0u16; 64];
            // SAFETY: our DC with font selected; valid output buffer.
            let n = unsafe { GetTextFaceW(self.dc, name.len() as i32, name.as_mut_ptr()) };
            let got = String::from_utf16_lossy(&name[..(n.max(0) as usize).min(name.len())]);
            self.found
                .insert(face, got.trim_end_matches('\0') == face.name());
        }
        let here = self.found.get(&face) == Some(&true);
        self.face = if here { face } else { Face::Plain };
    }

    fn font(&mut self, size: f32, weight: i32) {
        use windows_sys::Win32::Graphics::Gdi::*;
        let key = (self.face, size.round().max(1.0) as u32, weight);
        let font = match self.fonts.iter().find(|f| f.0 == key) {
            Some(f) => f.1,
            None => {
                if self.fonts.len() >= 128 {
                    // SAFETY: restore stock font strictly before deleting owned HFONTs.
                    unsafe {
                        if !self.old_font.is_null() {
                            SelectObject(self.dc, self.old_font);
                        }
                        for &(_, old_f) in &self.fonts {
                            if !old_f.is_null() {
                                DeleteObject(old_f);
                            }
                        }
                    }
                    self.fonts.clear();
                }
                let face: Vec<u16> = self.face.name().encode_utf16().chain([0]).collect();
                // SAFETY: plain GDI font creation owned until `Gdi::drop`.
                let f = unsafe {
                    CreateFontW(
                        -(key.1 as i32),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        u32::from(DEFAULT_CHARSET),
                        u32::from(OUT_TT_PRECIS),
                        u32::from(CLIP_DEFAULT_PRECIS),
                        u32::from(ANTIALIASED_QUALITY),
                        u32::from(VARIABLE_PITCH | FF_SWISS),
                        face.as_ptr(),
                    )
                };
                self.fonts.push((key, f));
                f
            }
        };
        // SAFETY: our DC and owned font handle.
        let prev = unsafe { SelectObject(self.dc, font) };
        if self.old_font.is_null() && !prev.is_null() {
            self.old_font = prev;
        }
    }

    fn times(&self, size: f32) -> u32 {
        (self.bh / (size.round().max(1.0) as u32 * 2)).clamp(1, 4)
    }

    fn places(&self, wide: &[u16]) -> (Vec<i32>, u32) {
        use windows_sys::Win32::Graphics::Gdi::GetTextExtentPoint32W;
        let width = |unit: u16| {
            let mut sz = windows_sys::Win32::Foundation::SIZE::default();
            // SAFETY: our DC; single UTF-16 code unit.
            unsafe { GetTextExtentPoint32W(self.dc, &unit, 1, &mut sz) };
            sz.cx.max(0)
        };
        let cell = (u16::from(b'0')..=u16::from(b'9'))
            .map(width)
            .max()
            .unwrap_or(0);
        let mut x = 0;
        let places = wide
            .iter()
            .map(|&unit| {
                let own = width(unit);
                let room = if is_digit(unit) { cell } else { own };
                let at = x + (room - own) / 2;
                x += room;
                at
            })
            .collect();
        (places, x.max(0) as u32)
    }

    fn cached(
        &mut self,
        size: f32,
        weight: i32,
        tabular: bool,
        text: &str,
    ) -> Option<std::rc::Rc<GlyphRun>> {
        let key = (
            self.face,
            (size * 4.0).round() as u32,
            weight,
            tabular,
            text.to_owned(),
        );
        if let Some(found) = self.cache.get(&key) {
            return Some(found.clone());
        }
        if self.cache.len() > 2000 {
            self.cache.clear();
        }
        let made = std::rc::Rc::new(self.draw(size, weight, tabular, text)?);
        self.cache.insert(key, made.clone());
        Some(made)
    }

    fn draw(&mut self, size: f32, weight: i32, tabular: bool, text: &str) -> Option<GlyphRun> {
        use windows_sys::Win32::Graphics::Gdi::*;
        if self.dc.is_null() || self.bits.is_null() || text.is_empty() {
            return None;
        }
        let times = self.times(size);
        self.font(size * times as f32, weight);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = windows_sys::Win32::Foundation::SIZE::default();
        let mut tm: TEXTMETRICW = unsafe { std::mem::zeroed() };
        // SAFETY: our DC, valid DIB section (`bw x bh x 4`), valid UTF-16 slice.
        unsafe {
            GetTextMetricsW(self.dc, &mut tm);
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut sz);
            let places = use_tabular_digits(tabular, &wide).then(|| self.places(&wide));
            if let Some((_, total)) = &places {
                sz.cx = *total as i32;
            }
            let advance = (sz.cx.max(0) as f32) / times as f32;
            let ascent = (tm.tmAscent.max(1) as f32) / times as f32;
            let internal_leading = (tm.tmInternalLeading.max(0) as f32) / times as f32;
            let (w, h) = (
                ((sz.cx.max(1) as u32).div_ceil(times) + 3).min(self.bw / times),
                ((sz.cy.max(1) as u32).div_ceil(times) + 2).min(self.bh / times),
            );
            let (lw, lh) = (w * times, h * times);
            for row in 0..lh {
                std::ptr::write_bytes(
                    self.bits.add((row * self.bw * 4) as usize),
                    0,
                    (lw * 4) as usize,
                );
            }
            if let Some((places, _)) = &places {
                for (unit, &at) in wide.iter().zip(places) {
                    TextOutW(self.dc, at, 0, unit, 1);
                }
            } else if wide.iter().any(|&u| {
                matches!(
                    u,
                    0x0600..=0x06FF
                        | 0x0750..=0x077F
                        | 0x08A0..=0x08FF
                        | 0xFB50..=0xFDFF
                        | 0xFE70..=0xFEFF
                )
            }) {
                // Shape Arabic runs with RTL BiDi base direction while keeping TA_LEFT
                // anchoring at x = 0 inside our scratch DIB section.
                ExtTextOutW(
                    self.dc,
                    0,
                    0,
                    ETO_RTLREADING,
                    std::ptr::null(),
                    wide.as_ptr(),
                    wide.len() as u32,
                    std::ptr::null(),
                );
            } else {
                TextOutW(self.dc, 0, 0, wide.as_ptr(), wide.len() as i32);
            }
            GdiFlush();
            let mut sum = vec![0u32; (w * h) as usize];
            for row in 0..lh {
                for col in 0..lw {
                    let p = self.bits.add(((row * self.bw + col) * 4) as usize);
                    let cover = (*p).max(*p.add(1)).max(*p.add(2));
                    sum[((row / times) * w + col / times) as usize] += u32::from(cover);
                }
            }
            let whole = (times * times * 255) as f32;
            let mask = sum
                .iter()
                .map(|&v| ((v as f32 / whole).powf(0.84) * 255.0).round().min(255.0) as u8)
                .collect();
            Some(GlyphRun {
                advance,
                ascent,
                internal_leading,
                w,
                h,
                mask,
            })
        }
    }
}
