use eframe::egui::IconData;

/// Generates a crisp 64x64 anti-aliased RGBA window/taskbar icon for NexTerm:
/// a dark slate rounded tile with a subtle cyan border and bright `>_` prompt glyph.
pub fn window_icon() -> IconData {
    let size: u32 = 64;
    let mut rgba = vec![0u8; (size * size * 4) as usize];

    for py in 0..size {
        for px in 0..size {
            // 2x2 supersampling for smooth anti-aliased edges
            let mut acc = [0.0f32; 4];
            for sy in 0..2 {
                for sx in 0..2 {
                    let u = (px as f32 + (sx as f32 + 0.5) * 0.5) / size as f32;
                    let v = (py as f32 + (sy as f32 + 0.5) * 0.5) / size as f32;
                    let sample = sample_icon(u, v);
                    for i in 0..4 {
                        acc[i] += sample[i];
                    }
                }
            }
            let idx = ((py * size + px) * 4) as usize;
            for i in 0..4 {
                rgba[idx + i] = (acc[i] * 0.25 * 255.0).clamp(0.0, 255.0) as u8;
            }
        }
    }

    IconData {
        rgba,
        width: size,
        height: size,
    }
}

fn sample_icon(u: f32, v: f32) -> [f32; 4] {
    // Centered coordinates in [-1, 1]
    let x = u * 2.0 - 1.0;
    let y = v * 2.0 - 1.0;

    // Rounded square SDF (half-size 0.88, corner radius 0.28)
    let half = 0.88;
    let radius = 0.28;
    let qx = x.abs() - (half - radius);
    let qy = y.abs() - (half - radius);
    let sdf = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0)) - radius;

    if sdf > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // Background vertical gradient: deep slate #0F172A -> #1E293B
    let t = ((y + 1.0) * 0.5).clamp(0.0, 1.0);
    let mut r = lerp(15.0 / 255.0, 30.0 / 255.0, t);
    let mut g = lerp(23.0 / 255.0, 41.0 / 255.0, t);
    let mut b = lerp(42.0 / 255.0, 59.0 / 255.0, t);

    // Subtle top-left cyan glow
    let glow_d = ((x + 0.35).hypot(y + 0.35)).clamp(0.0, 1.5);
    let glow = (1.0 - glow_d / 1.2).max(0.0).powi(2) * 0.16;
    r += glow * 0.15;
    g += glow * 0.72;
    b += glow * 0.95;

    // Crisp cyan/sky border ring inside the rounded square
    if sdf > -0.065 {
        r = lerp(r, 56.0 / 255.0, 0.65);
        g = lerp(g, 189.0 / 255.0, 0.65);
        b = lerp(b, 248.0 / 255.0, 0.65);
    }

    // Chevron `>` made of two line segments
    let d1 = dist_to_segment(x, y, -0.46, -0.28, -0.08, 0.0);
    let d2 = dist_to_segment(x, y, -0.46, 0.28, -0.08, 0.0);
    let d_chevron = d1.min(d2);
    if d_chevron < 0.085 {
        return [56.0 / 255.0, 189.0 / 255.0, 248.0 / 255.0, 1.0];
    }

    // Underscore `_` cursor bar
    let d_bar = dist_to_segment(x, y, 0.06, 0.28, 0.48, 0.28);
    if d_bar < 0.075 {
        return [226.0 / 255.0, 232.0 / 255.0, 240.0 / 255.0, 1.0];
    }

    [r.min(1.0), g.min(1.0), b.min(1.0), 1.0]
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let apx = px - ax;
    let apy = py - ay;
    let denom = abx * abx + aby * aby;
    let t = if denom > 0.0 {
        ((apx * abx + apy * aby) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    (px - cx).hypot(py - cy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_rgba_icon() {
        let icon = window_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        // Corner should be transparent, center should be opaque
        assert_eq!(icon.rgba[3], 0);
        let center_alpha = icon.rgba[((32 * 64 + 32) * 4) + 3];
        assert_eq!(center_alpha, 255);
    }
}
