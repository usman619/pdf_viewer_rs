//! Page color transforms: light, dark, sepia, and brightness/contrast.
//! Applied cheaply at draw time via a single GSK color matrix (no re-rendering).

/// Resolved visual theme applied to the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EffectiveTheme {
    #[default]
    Light,
    Dark,
    Sepia,
}

/// Column-major 4x4 matrix and RGBA offset for `gtk::Snapshot::push_color_matrix`.
/// Returns `None` when the transform is the identity (Light theme, default brightness/contrast).
pub fn color_matrix(theme: EffectiveTheme, brightness: f64, contrast: f64) -> Option<([f32; 16], [f32; 4])> {
    let b = brightness.clamp(-0.4, 0.4) as f32;
    let c = contrast.clamp(0.4, 2.0) as f32;
    if theme == EffectiveTheme::Light && b.abs() < 1e-4 && (c - 1.0).abs() < 1e-4 {
        return None;
    }

    // Soft "invert + hue rotate 180°": keeps image hues, dark grey paper.
    const DARK_H: [[f32; 3]; 3] = [
        [-0.574, 1.43, 0.144],
        [0.426, 0.43, 0.144],
        [0.426, 1.43, -0.856],
    ];

    let (base_m, base_off): ([[f32; 3]; 3], [f32; 3]) = match theme {
        EffectiveTheme::Light => (
            [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            [0.0, 0.0, 0.0],
        ),
        EffectiveTheme::Dark => {
            let mut bm = [[0.0f32; 3]; 3];
            for r in 0..3 {
                for col in 0..3 {
                    bm[r][col] = -0.80 * DARK_H[r][col];
                }
            }
            (bm, [0.92, 0.92, 0.92])
        }
        EffectiveTheme::Sepia => (
            [[0.88, 0.0, 0.0], [0.0, 0.85, 0.0], [0.0, 0.0, 0.78]],
            [0.08, 0.06, 0.04],
        ),
    };

    // Compose contrast + brightness on top of the theme transform:
    // out = c * (theme_out - 0.5) + 0.5 + b = c * theme_out + (0.5 * (1 - c) + b)
    let bc_off = 0.5 * (1.0 - c) + b;
    let mut m = [0.0f32; 16];
    for col in 0..3 {
        for row in 0..3 {
            m[col * 4 + row] = c * base_m[row][col];
        }
    }
    m[15] = 1.0;

    let off = [
        c * base_off[0] + bc_off,
        c * base_off[1] + bc_off,
        c * base_off[2] + bc_off,
        0.0,
    ];
    Some((m, off))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(m: &[f32; 16], off: &[f32; 4], rgb: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for row in 0..3 {
            out[row] = off[row] + (0..3).map(|col| m[col * 4 + row] * rgb[col]).sum::<f32>();
        }
        out
    }

    #[test]
    fn identity_light_skips_matrix() {
        assert!(color_matrix(EffectiveTheme::Light, 0.0, 1.0).is_none());
    }

    #[test]
    fn sepia_maps_white_to_warm_parchment_and_black_to_dark_ink() {
        let (m, off) = color_matrix(EffectiveTheme::Sepia, 0.0, 1.0).unwrap();
        let white = apply(&m, &off, [1.0, 1.0, 1.0]);
        assert!(white[0] > white[1] && white[1] > white[2]);
        assert!((white[0] - 0.96).abs() < 1e-4);
        let black = apply(&m, &off, [0.0, 0.0, 0.0]);
        assert!(black[0] < 0.12 && black[1] < 0.10 && black[2] < 0.08);
    }

    #[test]
    fn dark_mode_inverts_white_paper_to_dark_grey() {
        let (m, off) = color_matrix(EffectiveTheme::Dark, 0.0, 1.0).unwrap();
        let white = apply(&m, &off, [1.0, 1.0, 1.0]);
        for ch in white {
            assert!((ch - 0.12).abs() < 0.02, "expected ~0.12, got {ch}");
        }
        let black = apply(&m, &off, [0.0, 0.0, 0.0]);
        for ch in black {
            assert!((ch - 0.92).abs() < 1e-4);
        }
    }

    #[test]
    fn brightness_and_contrast_shift_light_mode() {
        let (m, off) = color_matrix(EffectiveTheme::Light, 0.1, 1.2).unwrap();
        let mid = apply(&m, &off, [0.5, 0.5, 0.5]);
        for ch in mid {
            assert!((ch - 0.6).abs() < 1e-4);
        }
        let white = apply(&m, &off, [1.0, 1.0, 1.0]);
        for ch in white {
            assert!((ch - 1.2).abs() < 1e-4);
        }
    }
}
