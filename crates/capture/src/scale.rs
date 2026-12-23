//! CPU downscaling of BGRA frames, for capture backends that can't scale on the GPU (Windows
//! Graphics Capture).
//!
//! The filter is an **area average** (a box filter sized to the scale factor): each output
//! pixel is the mean of the source pixels it covers, weighted by how much of each it covers.
//! That keeps text and thin lines legible when shrinking (no aliasing or dropped lines), and
//! a flat colour stays exactly that colour. It is separable: each output row first blends
//! the 1–3 source rows it covers into a 16-bit row, then blends along the row. Weights are
//! 8-bit fixed point (sum exactly 256 per axis). Rows are split over a few threads.
//!
//! 3840×2160 → 2560×1440 takes about 7 ms on 4 threads (23 ms on one) on a laptop CPU. It
//! reads the source straight from the mapped texture, replacing the two full copies the
//! unscaled path made before.

/// Weight sum per axis.
const ONE: u16 = 256;
/// The most threads one frame is split over.
const MAX_THREADS: usize = 4;
/// Below this many output pixels a single thread is faster than spawning more.
const MIN_PIXELS_PER_THREAD: usize = 256 * 1024;

/// Filter taps for one axis: output `i` = Σₖ `weights[i·taps + k]` × source `start[i] + k`,
/// divided by 256.
#[derive(Debug, Clone)]
struct Taps {
    start: Vec<usize>,
    weights: Vec<u16>,
    taps: usize,
}

impl Taps {
    /// `src` source samples to `dst` output samples, `1 ≤ dst ≤ src`.
    fn new(src: usize, dst: usize) -> Self {
        let scale = src as f64 / dst as f64;
        let taps = (scale.ceil() as usize + 1).min(src);
        let mut start = Vec::with_capacity(dst);
        let mut weights = vec![0u16; dst * taps];
        for (i, w) in weights.chunks_exact_mut(taps).enumerate() {
            let lo = i as f64 * scale;
            let hi = ((i + 1) as f64 * scale).min(src as f64);
            let first = (lo.floor() as usize).min(src - taps);
            start.push(first);
            let mut sum = 0i32;
            let mut biggest = 0;
            for (k, wk) in w.iter_mut().enumerate() {
                let j = (first + k) as f64;
                let overlap = (hi.min(j + 1.0) - lo.max(j)).max(0.0);
                *wk = (overlap / (hi - lo) * f64::from(ONE)).round() as u16;
                sum += i32::from(*wk);
            }
            for k in 1..taps {
                if w[k] > w[biggest] {
                    biggest = k;
                }
            }
            // Rounding can leave the sum off by one or two: fix it on the largest weight, so
            // the gain is exactly one.
            w[biggest] = (i32::from(w[biggest]) + i32::from(ONE) - sum) as u16;
        }
        Taps {
            start,
            weights,
            taps,
        }
    }
}

/// A reusable downscaler for one source size and one output size. Building it computes the
/// filter weights; [`Scaler::scale`] then runs per frame.
#[derive(Debug, Clone)]
pub struct Scaler {
    src: (usize, usize),
    dst: (usize, usize),
    tx: Taps,
    ty: Taps,
    threads: usize,
}

impl Scaler {
    /// Scales `src_w`×`src_h` frames to `dst_w`×`dst_h`. Only shrinks: each output side is
    /// clamped to 1..=source side.
    pub fn new(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Self {
        let (sw, sh) = (src_w.max(1) as usize, src_h.max(1) as usize);
        let (dw, dh) = ((dst_w as usize).clamp(1, sw), (dst_h as usize).clamp(1, sh));
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let threads = (cores / 2)
            .clamp(1, MAX_THREADS)
            .min((dw * dh / MIN_PIXELS_PER_THREAD).max(1));
        Scaler {
            src: (sw, sh),
            dst: (dw, dh),
            tx: Taps::new(sw, dw),
            ty: Taps::new(sh, dh),
            threads,
        }
    }

    /// The source size this scaler takes.
    pub fn source_size(&self) -> (u32, u32) {
        (self.src.0 as u32, self.src.1 as u32)
    }

    /// The output size.
    pub fn output_size(&self) -> (u32, u32) {
        (self.dst.0 as u32, self.dst.1 as u32)
    }

    /// Scales one BGRA frame. `src` holds the source size's rows, `stride` bytes apart
    /// (≥ width × 4; the last row may end right after its pixels). `out` is replaced by the
    /// tightly packed result.
    ///
    /// # Panics
    ///
    /// If `src` is too short for the size and stride.
    pub fn scale(&self, src: &[u8], stride: usize, out: &mut Vec<u8>) {
        let (sw, sh) = self.src;
        let (dw, dh) = self.dst;
        assert!(stride >= sw * 4, "stride {stride} < width {sw} × 4");
        assert!(
            src.len() >= (sh - 1) * stride + sw * 4,
            "source buffer too short"
        );
        out.clear();
        out.resize(dw * dh * 4, 0);
        let rows_per = dh.div_ceil(self.threads);
        let job = |first_row: usize, chunk: &mut [u8]| {
            let mut col = vec![0u16; sw * 4];
            for (r, line) in chunk.chunks_exact_mut(dw * 4).enumerate() {
                self.row(src, stride, first_row + r, &mut col, line);
            }
        };
        if self.threads == 1 {
            job(0, out);
            return;
        }
        std::thread::scope(|s| {
            let mut chunks = out.chunks_mut(rows_per * dw * 4).enumerate();
            // The calling thread takes the first chunk itself.
            let first = chunks.next();
            for (i, chunk) in chunks {
                s.spawn(move || job(i * rows_per, chunk));
            }
            if let Some((_, chunk)) = first {
                job(0, chunk);
            }
        });
    }

    /// Output row `y`: the vertical blend into `col` (×256), then the horizontal pass.
    fn row(&self, src: &[u8], stride: usize, y: usize, col: &mut [u16], out: &mut [u8]) {
        let width = self.src.0 * 4;
        let ty = &self.ty;
        let ws = &ty.weights[y * ty.taps..(y + 1) * ty.taps];
        let mut first = true;
        for (k, &wt) in ws.iter().enumerate() {
            if wt == 0 {
                continue;
            }
            let line = &src[(ty.start[y] + k) * stride..][..width];
            // At most 256 × 255 in total, since the weights sum to 256: fits in u16.
            if first {
                for (c, &p) in col.iter_mut().zip(line) {
                    *c = wt * u16::from(p);
                }
                first = false;
            } else {
                for (c, &p) in col.iter_mut().zip(line) {
                    *c += wt * u16::from(p);
                }
            }
        }
        match self.tx.taps {
            1 => horizontal::<1>(&self.tx, col, out),
            2 => horizontal::<2>(&self.tx, col, out),
            3 => horizontal::<3>(&self.tx, col, out),
            4 => horizontal::<4>(&self.tx, col, out),
            5 => horizontal::<5>(&self.tx, col, out),
            _ => horizontal_any(&self.tx, col, out),
        }
    }
}

/// The horizontal pass with `T` taps known at compile time (the common factors up to 4×).
#[inline(always)]
fn horizontal<const T: usize>(tx: &Taps, col: &[u16], out: &mut [u8]) {
    for ((o, ws), &start) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(tx.weights.as_chunks::<T>().0)
        .zip(&tx.start)
    {
        let px = &col[start * 4..start * 4 + T * 4];
        let mut acc = [1u32 << 15; 4]; // rounds to nearest
        for k in 0..T {
            for c in 0..4 {
                acc[c] += u32::from(ws[k]) * u32::from(px[k * 4 + c]);
            }
        }
        for c in 0..4 {
            o[c] = (acc[c] >> 16) as u8;
        }
    }
}

/// The horizontal pass for any number of taps (factors above 4×).
fn horizontal_any(tx: &Taps, col: &[u16], out: &mut [u8]) {
    for ((o, ws), &start) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(tx.weights.chunks_exact(tx.taps))
        .zip(&tx.start)
    {
        let mut acc = [1u32 << 15; 4];
        for (k, &w) in ws.iter().enumerate() {
            for c in 0..4 {
                acc[c] += u32::from(w) * u32::from(col[(start + k) * 4 + c]);
            }
        }
        for c in 0..4 {
            o[c] = (acc[c] >> 16) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn image(w: usize, h: usize, stride: usize, f: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        let mut v = vec![0xEE; stride * h]; // padding bytes must never show up
        for y in 0..h {
            for x in 0..w {
                v[y * stride + x * 4..][..4].copy_from_slice(&f(x, y));
            }
        }
        v
    }

    #[test]
    fn weights_sum_to_one_and_stay_in_range() {
        for (src, dst) in [
            (3840, 2560),
            (2160, 1440),
            (100, 67),
            (7, 3),
            (5, 5),
            (1000, 1),
            (9, 2),
        ] {
            let t = Taps::new(src, dst);
            assert_eq!(t.start.len(), dst);
            for (i, w) in t.weights.chunks_exact(t.taps).enumerate() {
                assert_eq!(
                    w.iter().map(|&v| u32::from(v)).sum::<u32>(),
                    256,
                    "{src}->{dst} #{i}"
                );
                assert!(t.start[i] + t.taps <= src);
            }
        }
    }

    #[test]
    fn flat_colours_stay_exact() {
        let mut out = Vec::new();
        for v in [0u8, 1, 127, 254, 255] {
            for (sw, sh, dw, dh) in [
                (100, 10, 67, 7),
                (64, 64, 7, 5),
                (33, 17, 33, 9),
                (9, 9, 1, 1),
            ] {
                let stride = sw * 4 + 12;
                let src = image(sw, sh, stride, |_, _| [v, v, v, v]);
                Scaler::new(sw as u32, sh as u32, dw, dh).scale(&src, stride, &mut out);
                assert_eq!(out.len(), (dw * dh * 4) as usize);
                assert!(out.iter().all(|&o| o == v), "{v} {sw}x{sh}->{dw}x{dh}");
            }
        }
    }

    #[test]
    fn halving_averages_blocks_per_channel() {
        // Each 2×2 block has four distinct values per channel: the output is their mean.
        let src = image(4, 2, 16, |x, y| {
            let v = (x % 2 + 2 * y) as u8 * 40; // 0, 40, 80, 120 → mean 60
            [v, 255 - v, 10, 255]
        });
        let mut out = Vec::new();
        Scaler::new(4, 2, 2, 1).scale(&src, 16, &mut out);
        assert_eq!(out, [60, 195, 10, 255, 60, 195, 10, 255]);
    }

    #[test]
    fn checkerboard_turns_grey_and_lines_survive() {
        // A 1-px checkerboard shrunk by 1.5× is mid-grey everywhere (no moiré).
        let (w, h) = (96, 54);
        let src = image(w, h, w * 4, |x, y| {
            let v = if (x + y) % 2 == 0 { 0 } else { 254 };
            [v, v, v, 255]
        });
        let mut out = Vec::new();
        Scaler::new(w as u32, h as u32, 64, 36).scale(&src, w * 4, &mut out);
        for p in out.as_chunks::<4>().0 {
            assert!((p[0] as i32 - 127).abs() <= 30, "{p:?}");
            assert_eq!(p[3], 255);
        }
        // A one-pixel vertical line on white still darkens its output column at 3×.
        let src = image(30, 3, 120, |x, _| if x == 13 { [0; 4] } else { [255; 4] });
        Scaler::new(30, 3, 10, 1).scale(&src, 120, &mut out);
        let darkest = out
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[0])
            .enumerate()
            .min_by_key(|&(_, v)| v)
            .unwrap();
        assert_eq!(darkest.0, 4);
        assert!(darkest.1 < 200, "{darkest:?}");
    }

    #[test]
    fn stride_padding_is_ignored_and_last_row_may_be_short() {
        let (w, h) = (40, 20);
        let padded = image(w, h, w * 4 + 64, |x, y| [x as u8, y as u8, 7, 255]);
        let tight = image(w, h, w * 4, |x, y| [x as u8, y as u8, 7, 255]);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let s = Scaler::new(w as u32, h as u32, 26, 13);
        // The mapped texture's last row can end right after its pixels.
        s.scale(&padded[..padded.len() - 64], w * 4 + 64, &mut a);
        s.scale(&tight, w * 4, &mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn sizes_are_clamped() {
        let s = Scaler::new(100, 50, 400, 0);
        assert_eq!(s.output_size(), (100, 1));
        assert_eq!(s.source_size(), (100, 50));
    }

    #[test]
    fn threads_agree_with_one_thread() {
        let (w, h) = (1280, 720);
        let src = image(w, h, w * 4, |x, y| {
            [(x * 7) as u8, (y * 3) as u8, (x ^ y) as u8, 255]
        });
        let mut s = Scaler::new(w as u32, h as u32, 854, 480);
        let mut many = Vec::new();
        s.threads = 3;
        s.scale(&src, w * 4, &mut many);
        let mut one = Vec::new();
        s.threads = 1;
        s.scale(&src, w * 4, &mut one);
        assert_eq!(many, one);
    }

    /// Times 4K → 1440p and 4K → 1080p. CPU only, no screen. Release build recommended:
    ///   cargo test -p opendesk-capture --release scale_timing -- --ignored --nocapture
    #[test]
    #[ignore = "timing, not a check; run by hand"]
    fn scale_timing() {
        let (w, h) = (3840, 2160);
        let stride = w * 4 + 256;
        let src = image(w, h, stride, |x, y| {
            let line = if x % 7 == 0 || y % 11 == 0 { 200 } else { 0 };
            [(x * 255 / w) as u8, (y * 255 / h) as u8, line, 255]
        });
        let mut out = Vec::new();
        for (dw, dh) in [(2560, 1440), (1920, 1080)] {
            let s = Scaler::new(w as u32, h as u32, dw, dh);
            let mut ms: Vec<f64> = (0..20)
                .map(|_| {
                    let t = Instant::now();
                    s.scale(&src, stride, &mut out);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            println!(
                "{w}x{h} -> {dw}x{dh}, {} threads: p50 {:.1} ms, p95 {:.1} ms",
                s.threads, ms[10], ms[18]
            );
        }
    }
}
