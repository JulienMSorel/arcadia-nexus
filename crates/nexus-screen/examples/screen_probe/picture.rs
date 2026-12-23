//! Checks on pictures of the screen (pure): is it black, did it change,
//! did a small part of it react.

/// Difference in brightness (0-255) from which a pixel counts as changed.
const CHANGED: u8 = 24;
/// Smaller differences already count as "moves by itself".
const RESTLESS: u8 = 10;

/// An RGB picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// 3 bytes per pixel: red, green, blue.
    pub rgb: Vec<u8>,
}

/// A part of a picture, in fractions (0.0 to 1.0) of its size.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

/// Where the sign-in field is on the lock screen, with room around it;
/// leaves out the icons in the corners.
pub const SIGN_IN: Part = Part {
    left: 0.25,
    top: 0.25,
    right: 0.75,
    bottom: 0.92,
};

impl Picture {
    /// Shrinks a BGRA picture (as Windows gives it) to at most `max_width`,
    /// averaging the pixels, so small things stay visible.
    /// `pitch` is the number of bytes per row.
    pub fn from_bgra(
        data: &[u8],
        width: usize,
        height: usize,
        pitch: usize,
        max_width: usize,
    ) -> Picture {
        shrink(width, height, max_width, |x, y| {
            let i = y * pitch + x * 4;
            [data[i + 2], data[i + 1], data[i]]
        })
    }

    pub fn shrunk(&self, max_width: usize) -> Picture {
        shrink(self.width, self.height, max_width, |x, y| self.pixel(x, y))
    }

    pub fn crop(&self, part: Part) -> Picture {
        let (x0, y0, x1, y1) = self.bounds(part);
        Picture {
            width: x1 - x0,
            height: y1 - y0,
            rgb: (y0..y1)
                .flat_map(|y| (x0..x1).flat_map(move |x| self.pixel(x, y)))
                .collect(),
        }
    }

    fn bounds(&self, part: Part) -> (usize, usize, usize, usize) {
        let at = |fraction: f64, size: usize| ((fraction * size as f64) as usize).min(size);
        (
            at(part.left, self.width),
            at(part.top, self.height),
            at(part.right, self.width),
            at(part.bottom, self.height),
        )
    }

    pub fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.width + x) * 3;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }

    fn brightness(&self, i: usize) -> u8 {
        let [r, g, b] = [0, 1, 2].map(|c| self.rgb[i * 3 + c] as u32);
        ((r * 299 + g * 587 + b * 114) / 1000) as u8
    }

    fn pixels(&self) -> usize {
        self.width * self.height
    }

    /// Black, or as good as: fewer than 1 pixel in 1000 is visible.
    pub fn is_black(&self) -> bool {
        let lit = (0..self.pixels())
            .filter(|&i| self.brightness(i) > 16)
            .count();
        lit * 1000 < self.pixels().max(1)
    }

    /// One single colour everywhere (within a little): no real picture
    /// either.
    pub fn is_flat(&self) -> bool {
        let (mut low, mut high) = (u8::MAX, u8::MIN);
        for i in 0..self.pixels() {
            let b = self.brightness(i);
            low = low.min(b);
            high = high.max(b);
        }
        high.saturating_sub(low) < 12
    }

    /// A picture of something.
    pub fn is_real(&self) -> bool {
        !self.is_black() && !self.is_flat()
    }

    /// How much of the picture is different (0.0 to 1.0). Pictures of
    /// different sizes are entirely different.
    pub fn changed_share(&self, other: &Picture) -> f64 {
        if (self.width, self.height) != (other.width, other.height) || self.pixels() == 0 {
            return 1.0;
        }
        let changed = (0..self.pixels())
            .filter(|&i| self.brightness(i).abs_diff(other.brightness(i)) >= CHANGED)
            .count();
        changed as f64 / self.pixels() as f64
    }

    /// The BMP file: no library needed, and Windows opens it.
    pub fn to_bmp(&self) -> Vec<u8> {
        let row = (self.width * 3).div_ceil(4) * 4;
        let size = 54 + row * self.height;
        let mut out = Vec::with_capacity(size);
        out.extend(b"BM");
        out.extend((size as u32).to_le_bytes());
        out.extend([0; 4]);
        out.extend(54u32.to_le_bytes());
        out.extend(40u32.to_le_bytes());
        out.extend((self.width as i32).to_le_bytes());
        out.extend((self.height as i32).to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(24u16.to_le_bytes());
        out.extend([0; 24]);
        for y in (0..self.height).rev() {
            for x in 0..self.width {
                let [r, g, b] = self.pixel(x, y);
                out.extend([b, g, r]);
            }
            out.resize(out.len() + row - self.width * 3, 0);
        }
        out
    }
}

fn shrink(
    width: usize,
    height: usize,
    max_width: usize,
    pixel: impl Fn(usize, usize) -> [u8; 3],
) -> Picture {
    let w = width.min(max_width).max(1);
    let h = (height * w / width.max(1)).max(1);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let (y0, y1) = (
            y * height / h,
            ((y + 1) * height / h).max(y * height / h + 1),
        );
        for x in 0..w {
            let (x0, x1) = (x * width / w, ((x + 1) * width / w).max(x * width / w + 1));
            let mut sum = [0u32; 3];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = pixel(sx, sy);
                    for c in 0..3 {
                        sum[c] += p[c] as u32;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            rgb.extend(sum.map(|s| (s / n) as u8));
        }
    }
    Picture {
        width: w,
        height: h,
        rgb,
    }
}

/// What one part of the screen looks like while nobody touches anything,
/// so that a blinking cursor or a moving clock is not taken for a reaction.
pub struct Quiet {
    part: Part,
    base: Picture,
    /// Pixels that change by themselves (and their neighbours).
    restless: Vec<bool>,
}

/// What a part of the screen did after typing and after deleting again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaction {
    /// It changed when typing and went back when deleting.
    TypedAndDeleted,
    /// It changed when typing and did not go back.
    TypedOnly,
    None,
}

impl Quiet {
    /// `frames`: at least one picture, taken without touching anything.
    pub fn new(frames: &[Picture], part: Part) -> Quiet {
        let base = frames[frames.len() - 1].crop(part);
        let mut restless = vec![false; base.pixels()];
        for frame in frames {
            let frame = frame.crop(part);
            if (frame.width, frame.height) != (base.width, base.height) {
                continue;
            }
            for y in 0..base.height {
                for x in 0..base.width {
                    let i = y * base.width + x;
                    if base.brightness(i).abs_diff(frame.brightness(i)) < RESTLESS {
                        continue;
                    }
                    for ny in y.saturating_sub(2)..(y + 3).min(base.height) {
                        for nx in x.saturating_sub(2)..(x + 3).min(base.width) {
                            restless[ny * base.width + nx] = true;
                        }
                    }
                }
            }
        }
        Quiet {
            part,
            base,
            restless,
        }
    }

    /// Number of pixels that are different and do not change by themselves.
    pub fn changed(&self, now: &Picture) -> usize {
        let now = now.crop(self.part);
        if (now.width, now.height) != (self.base.width, self.base.height) {
            return self.base.pixels();
        }
        (0..now.pixels())
            .filter(|&i| !self.restless[i])
            .filter(|&i| self.base.brightness(i).abs_diff(now.brightness(i)) >= CHANGED)
            .count()
    }

    /// The least number of pixels that counts as a reaction: two dots in a
    /// password field are far more, single noisy pixels are fewer.
    const LEAST: usize = 6;

    pub fn reaction(&self, typed: &Picture, deleted: &Picture) -> Reaction {
        let (typed, deleted) = (self.changed(typed), self.changed(deleted));
        if typed < Self::LEAST {
            Reaction::None
        } else if deleted * 3 <= typed {
            Reaction::TypedAndDeleted
        } else {
            Reaction::TypedOnly
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Part = Part {
        left: 0.0,
        top: 0.0,
        right: 1.0,
        bottom: 1.0,
    };

    fn plain(width: usize, height: usize, grey: u8) -> Picture {
        Picture {
            width,
            height,
            rgb: vec![grey; width * height * 3],
        }
    }

    fn with_box(mut p: Picture, x: usize, y: usize, w: usize, h: usize, grey: u8) -> Picture {
        for yy in y..y + h {
            for xx in x..x + w {
                let i = (yy * p.width + xx) * 3;
                p.rgb[i..i + 3].fill(grey);
            }
        }
        p
    }

    #[test]
    fn black_flat_and_real() {
        let black = plain(100, 50, 0);
        assert!(black.is_black() && !black.is_real());
        // Two lit pixels in 5000 are still black.
        assert!(with_box(black.clone(), 0, 0, 2, 1, 255).is_black());
        let blue = plain(100, 50, 90);
        assert!(!blue.is_black() && blue.is_flat() && !blue.is_real());
        assert!(with_box(blue, 10, 10, 20, 20, 200).is_real());
    }

    #[test]
    fn shrinks_and_keeps_colours_with_padded_rows() {
        // 4x2 BGRA with 8 bytes of padding per row: left red, right blue.
        let mut data = vec![0xEE; (16 + 8) * 2];
        for y in 0..2 {
            for x in 0..4 {
                let i = y * 24 + x * 4;
                data[i..i + 4].copy_from_slice(if x < 2 {
                    &[0, 0, 200, 255]
                } else {
                    &[100, 0, 0, 255]
                });
            }
        }
        let p = Picture::from_bgra(&data, 4, 2, 24, 2);
        assert_eq!((p.width, p.height), (2, 1));
        assert_eq!(p.rgb, [200, 0, 0, 0, 0, 100]);
        // Never enlarged.
        assert_eq!(Picture::from_bgra(&data, 4, 2, 24, 99).width, 4);
    }

    #[test]
    fn changed_share() {
        let a = plain(10, 10, 50);
        assert_eq!(a.changed_share(&a), 0.0);
        assert_eq!(a.changed_share(&with_box(a.clone(), 0, 0, 5, 10, 200)), 0.5);
        assert_eq!(a.changed_share(&plain(5, 5, 50)), 1.0);
    }

    #[test]
    fn dots_in_a_field_are_a_reaction() {
        let empty = plain(200, 100, 230);
        let caret = with_box(empty.clone(), 90, 40, 1, 12, 0);
        let quiet = Quiet::new(&[empty.clone(), caret.clone()], ALL);
        // Only the cursor blinks: no reaction.
        assert_eq!(quiet.reaction(&empty, &caret), Reaction::None);
        let dots = with_box(with_box(empty.clone(), 96, 44, 4, 4, 0), 104, 44, 4, 4, 0);
        assert_eq!(quiet.reaction(&dots, &empty), Reaction::TypedAndDeleted);
        assert_eq!(quiet.reaction(&dots, &caret), Reaction::TypedAndDeleted);
        assert_eq!(quiet.reaction(&dots, &dots), Reaction::TypedOnly);
    }

    #[test]
    fn changes_outside_the_part_do_not_count() {
        let empty = plain(200, 100, 230);
        let quiet = Quiet::new(std::slice::from_ref(&empty), SIGN_IN);
        let clock = with_box(empty.clone(), 0, 0, 40, 20, 0);
        assert_eq!(quiet.changed(&clock), 0);
        assert_eq!(quiet.changed(&with_box(empty, 100, 50, 3, 3, 0)), 9);
    }

    #[test]
    fn bmp_layout() {
        let p = with_box(plain(3, 2, 0), 0, 0, 1, 1, 255);
        let bmp = p.to_bmp();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(bmp.len(), 54 + 12 * 2);
        assert_eq!(bmp[2..6], (bmp.len() as u32).to_le_bytes());
        // Bottom row first: the white pixel is in the second row.
        assert_eq!(bmp[54..57], [0, 0, 0]);
        assert_eq!(bmp[54 + 12..54 + 15], [255, 255, 255]);
    }
}
