//! Monochrome version of assets/quarter.svg, rasterized once per cached angle.
//! Black-on-alpha images are marked as AppKit templates by the integration.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

pub(crate) const SIZE: u32 = 36; // 18pt @2x
const SUPERSAMPLE: u32 = 4;

/// Clockwise rotation around the SVG viewBox centre. The source has enough
/// padding to keep the diagonal tail inside the image at every angle.
pub(crate) fn tray_rgba(angle: f32) -> Vec<u8> {
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];
    let (sin, cos) = angle.sin_cos();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut hits = 0u32;
            for sy in 0..SUPERSAMPLE {
                for sx in 0..SUPERSAMPLE {
                    let px = (x as f32 + (sx as f32 + 0.5) / SUPERSAMPLE as f32) * 100.0
                        / SIZE as f32
                        - 50.0;
                    let py = (y as f32 + (sy as f32 + 0.5) / SUPERSAMPLE as f32) * 100.0
                        / SIZE as f32
                        - 50.0;
                    // Inverse rotation into the original SVG coordinates.
                    let (px, py) = (cos * px + sin * py, -sin * px + cos * py);
                    let radius = px.hypot(py);
                    // M82 50 A32 32 0 1 0 50 82, stroke-width 13, butt caps.
                    let arc = (25.5..=38.5).contains(&radius) && (px <= 0.0 || py <= 0.0);
                    // M52 52 L82 82, stroke-width 11, butt caps.
                    let along = (px + py) * std::f32::consts::FRAC_1_SQRT_2;
                    let across = (px - py) * std::f32::consts::FRAC_1_SQRT_2;
                    let tail = (2.0 * std::f32::consts::SQRT_2..=32.0 * std::f32::consts::SQRT_2)
                        .contains(&along)
                        && across.abs() <= 5.5;
                    hits += u32::from(arc || tail);
                }
            }
            rgba[((y * SIZE + x) * 4 + 3) as usize] =
                (hits * 255 / (SUPERSAMPLE * SUPERSAMPLE)) as u8;
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_has_the_source_arc_gap_and_tail() {
        let image = tray_rgba(0.0);
        let alpha = |x: usize, y: usize| image[(y * SIZE as usize + x) * 4 + 3];
        assert!(alpha(18, 6) > 240); // top arc
        assert!(alpha(6, 18) > 240); // left arc
        assert_eq!(alpha(17, 17), 0); // hollow centre
        assert_eq!(alpha(29, 22), 0); // missing lower-right arc
        assert!(alpha(28, 28) > 240); // diagonal tail
        assert!(image.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]));
    }

    #[test]
    fn rotation_preserves_coverage_without_clipping() {
        let ink = |v: &[u8]| v.chunks_exact(4).map(|p| p[3] as u32).sum::<u32>();
        let idle = tray_rgba(0.0);
        let base = ink(&idle) as f32;
        for frame in 0..60 {
            let image = tray_rgba(frame as f32 * std::f32::consts::TAU / 60.0);
            assert!((ink(&image) as f32 / base - 1.0).abs() < 0.02);
            for i in 0..SIZE as usize {
                for (x, y) in [(i, 0), (i, SIZE as usize - 1), (0, i), (SIZE as usize - 1, i)] {
                    assert_eq!(image[(y * SIZE as usize + x) * 4 + 3], 0);
                }
            }
        }
        assert_ne!(idle, tray_rgba(std::f32::consts::FRAC_PI_2));
    }
}
