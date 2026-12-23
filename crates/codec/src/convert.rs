//! BGRA → I420 (BT.709, limited range) with optional integer box downscaling.

/// Output size for a `width`×`height` source so the result is at most `max_width` wide.
/// Returns `(out_w, out_h, factor)`; dimensions are even, as H.264 4:2:0 requires.
pub fn output_size(width: u32, height: u32, max_width: u32) -> (u32, u32, u32) {
    let factor = width.div_ceil(max_width.max(2)).max(1);
    ((width / factor) & !1, (height / factor) & !1, factor)
}

/// Converts tightly packed BGRA to planar I420, box-downscaling so the output is at most
/// `max_width` wide. Returns `(i420, out_width, out_height)`.
pub fn bgra_to_i420(bgra: &[u8], width: u32, height: u32, max_width: u32) -> (Vec<u8>, u32, u32) {
    assert_eq!(
        bgra.len(),
        (width * height * 4) as usize,
        "BGRA buffer size mismatch"
    );
    let (ow, oh, f) = output_size(width, height, max_width);
    let (ow_us, oh_us, f_us, w_us) = (ow as usize, oh as usize, f as usize, width as usize);

    let y_size = ow_us * oh_us;
    let c_size = (ow_us / 2) * (oh_us / 2);
    let mut out = vec![0u8; y_size + 2 * c_size];
    let (y_plane, uv_planes) = out.split_at_mut(y_size);
    let (u_plane, v_plane) = uv_planes.split_at_mut(c_size);

    if f_us == 1 {
        convert_full(bgra, w_us, ow_us, oh_us, y_plane, u_plane, v_plane);
        return (out, ow, oh);
    }

    let area = (f_us * f_us) as u32;
    // Average colour of the f×f source block behind output pixel (ox, oy).
    let px = |ox: usize, oy: usize| -> (i32, i32, i32) {
        let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
        for sy in oy * f_us..oy * f_us + f_us {
            let row = sy * w_us * 4;
            for sx in ox * f_us..ox * f_us + f_us {
                let i = row + sx * 4;
                b += bgra[i] as u32;
                g += bgra[i + 1] as u32;
                r += bgra[i + 2] as u32;
            }
        }
        ((r / area) as i32, (g / area) as i32, (b / area) as i32)
    };

    for cy in 0..oh_us / 2 {
        for cx in 0..ow_us / 2 {
            let (mut rs, mut gs, mut bs) = (0, 0, 0);
            for dy in 0..2 {
                for dx in 0..2 {
                    let (ox, oy) = (cx * 2 + dx, cy * 2 + dy);
                    let (r, g, b) = px(ox, oy);
                    y_plane[oy * ow_us + ox] = luma(r, g, b);
                    rs += r;
                    gs += g;
                    bs += b;
                }
            }
            let ci = cy * (ow_us / 2) + cx;
            (u_plane[ci], v_plane[ci]) = chroma(rs / 4, gs / 4, bs / 4);
        }
    }
    (out, ow, oh)
}

// BT.709 limited range, 8-bit fixed point (coefficients × 256).
#[inline(always)]
fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8
}

#[inline(always)]
fn chroma(r: i32, g: i32, b: i32) -> (u8, u8) {
    let u = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
    let v = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
    (u, v)
}

/// The common no-scaling case, done two rows at a time over slices so the compiler can drop
/// bounds checks. `src_w` may exceed `ow` by one when the source width is odd.
fn convert_full(
    bgra: &[u8],
    src_w: usize,
    ow: usize,
    oh: usize,
    y_plane: &mut [u8],
    u_plane: &mut [u8],
    v_plane: &mut [u8],
) {
    let stride = src_w * 4;
    let cw = ow / 2;
    for cy in 0..oh / 2 {
        let top = &bgra[cy * 2 * stride..][..ow * 4];
        let bot = &bgra[(cy * 2 + 1) * stride..][..ow * 4];
        let (y_top, y_bot) = y_plane[cy * 2 * ow..][..2 * ow].split_at_mut(ow);
        let u_row = &mut u_plane[cy * cw..][..cw];
        let v_row = &mut v_plane[cy * cw..][..cw];
        for ((((t, b), yt), yb), (u, v)) in top
            .as_chunks::<8>()
            .0
            .iter()
            .zip(bot.as_chunks::<8>().0)
            .zip(y_top.as_chunks_mut::<2>().0)
            .zip(y_bot.as_chunks_mut::<2>().0)
            .zip(u_row.iter_mut().zip(v_row.iter_mut()))
        {
            let p = |s: &[u8; 8], i: usize| (s[i + 2] as i32, s[i + 1] as i32, s[i] as i32);
            let (r0, g0, b0) = p(t, 0);
            let (r1, g1, b1) = p(t, 4);
            let (r2, g2, b2) = p(b, 0);
            let (r3, g3, b3) = p(b, 4);
            yt[0] = luma(r0, g0, b0);
            yt[1] = luma(r1, g1, b1);
            yb[0] = luma(r2, g2, b2);
            yb[1] = luma(r3, g3, b3);
            (*u, *v) = chroma(
                (r0 + r1 + r2 + r3) / 4,
                (g0 + g1 + g2 + g3) / 4,
                (b0 + b1 + b2 + b3) / 4,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, b: u8, g: u8, r: u8) -> Vec<u8> {
        [b, g, r, 255].repeat((w * h) as usize)
    }

    #[test]
    fn sizes() {
        assert_eq!(output_size(1920, 1080, 1920), (1920, 1080, 1));
        assert_eq!(output_size(2560, 1600, 1920), (1280, 800, 2));
        assert_eq!(output_size(3840, 2160, 1920), (1920, 1080, 2));
        assert_eq!(output_size(1366, 768, 1920), (1366, 768, 1));
        assert_eq!(
            output_size(1365, 767, 1920),
            (1364, 766, 1),
            "odd sizes are rounded down to even"
        );
    }

    #[test]
    fn known_colours() {
        let check = |b, g, r, y: u8, u: u8, v: u8| {
            let (i420, w, h) = bgra_to_i420(&solid(4, 4, b, g, r), 4, 4, 1920);
            let ys = (w * h) as usize;
            let tol = |a: u8, e: u8| (a as i32 - e as i32).abs() <= 1;
            assert!(
                tol(i420[0], y) && tol(i420[ys], u) && tol(i420[ys + ys / 4], v),
                "rgb({r},{g},{b}) → {:?}",
                (i420[0], i420[ys], i420[ys + ys / 4])
            );
        };
        check(0, 0, 0, 16, 128, 128); // black
        check(255, 255, 255, 235, 128, 128); // white
        check(0, 0, 255, 63, 102, 240); // red
        check(255, 0, 0, 32, 240, 118); // blue
    }

    /// Reference: the plain per-pixel formula the fast path must reproduce exactly.
    fn reference(bgra: &[u8], w: usize, ow: usize, oh: usize) -> Vec<u8> {
        let mut out = vec![0u8; ow * oh * 3 / 2];
        let (yp, c) = out.split_at_mut(ow * oh);
        let (up, vp) = c.split_at_mut(ow * oh / 4);
        let px = |x: usize, y: usize| {
            let i = (y * w + x) * 4;
            (bgra[i + 2] as i32, bgra[i + 1] as i32, bgra[i] as i32)
        };
        for y in 0..oh {
            for x in 0..ow {
                let (r, g, b) = px(x, y);
                yp[y * ow + x] = luma(r, g, b);
            }
        }
        for cy in 0..oh / 2 {
            for cx in 0..ow / 2 {
                let q = [
                    px(cx * 2, cy * 2),
                    px(cx * 2 + 1, cy * 2),
                    px(cx * 2, cy * 2 + 1),
                    px(cx * 2 + 1, cy * 2 + 1),
                ];
                let s = q
                    .iter()
                    .fold((0, 0, 0), |a, p| (a.0 + p.0, a.1 + p.1, a.2 + p.2));
                (up[cy * ow / 2 + cx], vp[cy * ow / 2 + cx]) = chroma(s.0 / 4, s.1 / 4, s.2 / 4);
            }
        }
        out
    }

    #[test]
    fn fast_path_matches_reference() {
        for (w, h) in [(6usize, 4usize), (7, 5), (34, 18)] {
            let src: Vec<u8> = (0..w * h * 4).map(|i| (i * 37 % 251) as u8).collect();
            let (got, ow, oh) = bgra_to_i420(&src, w as u32, h as u32, 1920);
            assert_eq!(got, reference(&src, w, ow as usize, oh as usize), "{w}x{h}");
        }
    }

    #[test]
    #[ignore = "timing benchmark; run with --release --ignored --nocapture"]
    fn bench_1080p() {
        let src: Vec<u8> = (0..1920 * 1080 * 4).map(|i| (i % 253) as u8).collect();
        let t = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(bgra_to_i420(&src, 1920, 1080, 1920));
        }
        println!(
            "1080p convert: {:.2} ms/frame",
            t.elapsed().as_secs_f64() * 1000.0 / 20.0
        );
    }

    #[test]
    fn downscale_averages_blocks() {
        // 4×2 source: left 2×2 black, right 2×2 white → factor 2 → 2×1, rounded to even height → 2×0?
        // Use 4×4 so output is 2×2.
        let mut src = Vec::new();
        for _y in 0..4 {
            for x in 0..4 {
                let v = if x < 2 { 0 } else { 255 };
                src.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (i420, w, h) = bgra_to_i420(&src, 4, 4, 2);
        assert_eq!((w, h), (2, 2));
        assert_eq!(i420[0], 16);
        assert_eq!(i420[1], 235);
    }
}
