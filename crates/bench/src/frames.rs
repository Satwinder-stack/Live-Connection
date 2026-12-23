//! Synthetic BGRA frames (pure, deterministic).
//!
//! A desktop-like texture (gradient background, windows with title bars, rows of "text")
//! is generated once. Then:
//! - **busy**: the whole texture scrolls diagonally every frame and a bright box moves across
//!   it, which is roughly the worst case for screen content (like scrolling a long page);
//! - **static**: the texture stays still and only a text cursor blinks, like an idle desktop.

use serde::Serialize;

/// Kind of picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Busy,
    Static,
}

impl Content {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "busy" => Ok(Content::Busy),
            "static" => Ok(Content::Static),
            _ => Err(format!("unknown content `{s}` (busy, static)")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Content::Busy => "busy",
            Content::Static => "static",
        }
    }
}

/// SplitMix64: small, seeded, good enough for test pictures.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n.max(1))) as u32
    }
}

/// Produces frames of one size and content.
pub struct FrameSource {
    width: usize,
    height: usize,
    content: Content,
    texture: Vec<u8>,
    frame: Vec<u8>,
    n: u64,
}

const CURSOR: (usize, usize, usize, usize) = (120, 96, 2, 18); // x, y, w, h

impl FrameSource {
    pub fn new(width: u32, height: u32, content: Content, seed: u64) -> Self {
        let (w, h) = (width as usize, height as usize);
        let texture = desktop_texture(w, h, seed);
        FrameSource {
            width: w,
            height: h,
            content,
            frame: texture.clone(),
            texture,
            n: 0,
        }
    }

    /// The next frame, tightly packed BGRA (`width * height * 4` bytes).
    pub fn next_frame(&mut self) -> &[u8] {
        let (w, h, n) = (self.width, self.height, self.n);
        match self.content {
            Content::Busy => {
                let dx = (n as usize * 7) % w;
                let dy = (n as usize * 3) % h;
                let row = w * 4;
                for y in 0..h {
                    let src = &self.texture[((y + dy) % h) * row..][..row];
                    let dst = &mut self.frame[y * row..][..row];
                    dst[..row - dx * 4].copy_from_slice(&src[dx * 4..]);
                    dst[row - dx * 4..].copy_from_slice(&src[..dx * 4]);
                }
                // A bright box bouncing across, a fifth of the height.
                let bw = (w / 6).max(2);
                let bh = (h / 5).max(2);
                let span_x = (w - bw).max(1);
                let span_y = (h - bh).max(1);
                let bx = bounce(n as usize * 11, span_x);
                let by = bounce(n as usize * 5, span_y);
                fill(&mut self.frame, w, bx, by, bw, bh, [40, 200, 250, 255]);
            }
            Content::Static => {
                let (cx, cy, cw, ch) = CURSOR;
                if cx + cw <= w && cy + ch <= h {
                    let on = (n / 15) % 2 == 0; // blinks every half second at 30 fps
                    if on {
                        fill(&mut self.frame, w, cx, cy, cw, ch, [0, 0, 0, 255]);
                    } else {
                        for y in cy..cy + ch {
                            let at = (y * w + cx) * 4;
                            self.frame[at..at + cw * 4]
                                .copy_from_slice(&self.texture[at..at + cw * 4]);
                        }
                    }
                }
            }
        }
        self.n += 1;
        &self.frame
    }
}

fn bounce(v: usize, span: usize) -> usize {
    let p = v % (2 * span);
    if p < span { p } else { 2 * span - p }
}

fn fill(buf: &mut [u8], width: usize, x: usize, y: usize, w: usize, h: usize, bgra: [u8; 4]) {
    let height = buf.len() / (width * 4);
    for row in y..(y + h).min(height) {
        for col in x..(x + w).min(width) {
            let at = (row * width + col) * 4;
            buf[at..at + 4].copy_from_slice(&bgra);
        }
    }
}

fn desktop_texture(w: usize, h: usize, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    let mut buf = vec![0u8; w * h * 4];
    // Background: a soft diagonal gradient.
    for y in 0..h {
        for x in 0..w {
            let at = (y * w + x) * 4;
            let t = ((x + y) * 255 / (w + h).max(1)) as u8;
            buf[at..at + 4].copy_from_slice(&[
                180u8.saturating_sub(t / 3),
                120 + t / 4,
                60 + t / 5,
                255,
            ]);
        }
    }
    // Windows: light bodies, coloured title bars, and lines of dark "text".
    let windows = 6 + rng.below(4) as usize;
    for _ in 0..windows {
        let ww = (w / 4 + rng.below((w / 3) as u32) as usize).min(w);
        let wh = (h / 4 + rng.below((h / 3) as u32) as usize).min(h);
        let wx = rng.below((w - ww + 1) as u32) as usize;
        let wy = rng.below((h - wh + 1) as u32) as usize;
        fill(&mut buf, w, wx, wy, ww, wh, [245, 245, 245, 255]);
        let tint = [
            rng.below(200) as u8,
            rng.below(200) as u8,
            rng.below(200) as u8,
            255,
        ];
        fill(&mut buf, w, wx, wy, ww, 24.min(wh), tint);
        let mut ty = wy + 34;
        while ty + 10 < wy + wh {
            let mut tx = wx + 10;
            while tx + 8 < wx + ww {
                let word = 6 + rng.below(40) as usize;
                if tx + word >= wx + ww - 8 {
                    break;
                }
                // Glyph-like texture: vertical strokes with gaps.
                for gx in (tx..tx + word).step_by(2) {
                    let gh = 5 + rng.below(4) as usize;
                    fill(&mut buf, w, gx, ty + (9 - gh), 1, gh, [30, 30, 30, 255]);
                }
                tx += word + 6;
            }
            ty += 16;
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_have_the_right_size_and_opaque_alpha() {
        let mut s = FrameSource::new(64, 48, Content::Busy, 1);
        let f = s.next_frame();
        assert_eq!(f.len(), 64 * 48 * 4);
        assert!(f.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn busy_frames_change_every_frame() {
        let mut s = FrameSource::new(160, 90, Content::Busy, 1);
        let a = s.next_frame().to_vec();
        let b = s.next_frame().to_vec();
        let changed = a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0.iter())
            .filter(|(x, y)| x != y)
            .count();
        assert!(changed > 160 * 90 / 4, "only {changed} pixels changed");
    }

    #[test]
    fn static_frames_change_only_at_the_cursor() {
        let mut s = FrameSource::new(320, 200, Content::Static, 1);
        let first = s.next_frame().to_vec();
        for _ in 0..14 {
            assert_eq!(s.next_frame(), &first[..], "nothing changes within a blink");
        }
        let blinked = s.next_frame().to_vec();
        let changed = first
            .as_chunks::<4>()
            .0
            .iter()
            .zip(blinked.as_chunks::<4>().0.iter())
            .filter(|(x, y)| x != y)
            .count();
        let (_, _, cw, ch) = CURSOR;
        assert!(changed > 0 && changed <= cw * ch, "{changed}");
    }

    #[test]
    fn same_seed_same_pictures() {
        let a = FrameSource::new(100, 60, Content::Busy, 9)
            .next_frame()
            .to_vec();
        let b = FrameSource::new(100, 60, Content::Busy, 9)
            .next_frame()
            .to_vec();
        let c = FrameSource::new(100, 60, Content::Busy, 10)
            .next_frame()
            .to_vec();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn bounce_stays_in_range() {
        for v in 0..1000 {
            assert!(bounce(v, 37) <= 37);
        }
    }
}
