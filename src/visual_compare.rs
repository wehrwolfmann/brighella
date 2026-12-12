//! Visual regression: a picture compared with its golden copy, within a
//! tolerance.
//!
//! Nothing here knows about AT-SPI, windows or scenarios: two RGBA buffers
//! in, a verdict and a diff picture out. The accessibility robot crops the
//! rectangle of an element out of a step's screenshot and calls
//! [`compare`]; a game port (frames only, no buttons) can call it with a
//! captured frame the same way.
//!
//! The rule:
//!   * a pixel DIFFERS when one of its channels (R, G, B or A) moves by more
//!     than `pixel_threshold` (0…255) — antialiasing and dithering noise stay
//!     under it, a moved edge or a changed colour does not;
//!   * masked rectangles (a clock, an animation) are left out of both the
//!     count and the total;
//!   * the picture FAILS when the share of differing pixels among the
//!     compared ones is above `tolerance` (0.0…1.0);
//!   * pictures of different sizes FAIL without scaling: on the stand the
//!     screen and the fonts are fixed, so a different size IS the change a
//!     layout check is for (a card that grew, a grid that lost a column), and
//!     scaling would blur it into "a few pixels differ". The diff still shows
//!     both, over the larger canvas.

use std::path::Path;

/// An RGBA picture: `width * height * 4` bytes, rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A rectangle in pixels (of the picture it is applied to).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

impl Rect {
    fn contains(&self, x: i64, y: i64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// Default of `pixel_threshold`: above the noise of font antialiasing between
/// two draws, below any colour a person would call different.
pub const DEFAULT_PIXEL_THRESHOLD: u8 = 24;
/// Default of `tolerance`: 0.2 % of the pixels (a few hundred in a card).
pub const DEFAULT_TOLERANCE: f64 = 0.002;

#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    pub pixel_threshold: u8,
    pub tolerance: f64,
    pub mask: Vec<Rect>,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            pixel_threshold: DEFAULT_PIXEL_THRESHOLD,
            tolerance: DEFAULT_TOLERANCE,
            mask: Vec::new(),
        }
    }
}

/// What [`compare`] found.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    /// Pixels over the threshold (a pixel present in only one of two
    /// pictures of different sizes counts too).
    pub differing: u64,
    /// Pixels compared (the larger canvas minus the masks).
    pub compared: u64,
    /// The largest channel difference seen (0 — identical).
    pub max_delta: u8,
    /// The box around the differing pixels, if any.
    pub bbox: Option<Rect>,
    /// `(actual, golden)` sizes when they differ.
    pub size_mismatch: Option<((u32, u32), (u32, u32))>,
    pub passed: bool,
    /// The golden picture greyed out, the differing pixels red, the masked
    /// areas blue, the area only one picture has magenta.
    pub diff: Rgba,
}

impl Verdict {
    /// The share of differing pixels, 0.0…1.0.
    pub fn fraction(&self) -> f64 {
        if self.compared == 0 {
            0.0
        } else {
            self.differing as f64 / self.compared as f64
        }
    }

    /// One line for a report: "0.031 % of 120000 pixels differ (tolerance
    /// 2.000 %, pixel threshold 24, largest difference 61) in 40x12 at 10,4".
    pub fn summary(&self, p: &Params) -> String {
        let mut s = String::new();
        if let Some((a, g)) = self.size_mismatch {
            s.push_str(&format!(
                "size {}x{} instead of the golden {}x{}; ",
                a.0, a.1, g.0, g.1
            ));
        }
        s.push_str(&format!(
            "{:.3} % of {} pixels differ (tolerance {:.3} %, pixel threshold {}, largest difference {})",
            self.fraction() * 100.0,
            self.compared,
            p.tolerance * 100.0,
            p.pixel_threshold,
            self.max_delta
        ));
        if let Some(b) = self.bbox {
            s.push_str(&format!(" in {}x{} at {},{}", b.w, b.h, b.x, b.y));
        }
        s
    }
}

/// Compares `actual` with `golden` (see the module notes for the rule).
pub fn compare(actual: &Rgba, golden: &Rgba, p: &Params) -> Verdict {
    let w = actual.width.max(golden.width);
    let h = actual.height.max(golden.height);
    let px = |img: &Rgba, x: u32, y: u32| -> Option<[u8; 4]> {
        (x < img.width && y < img.height).then(|| {
            let i = ((y * img.width + x) * 4) as usize;
            [
                img.data[i],
                img.data[i + 1],
                img.data[i + 2],
                img.data[i + 3],
            ]
        })
    };
    let mut diff = Vec::with_capacity((w * h * 4) as usize);
    let (mut differing, mut compared, mut max_delta) = (0u64, 0u64, 0u8);
    let (mut x0, mut y0, mut x1, mut y1) = (i64::MAX, i64::MAX, -1i64, -1i64);
    for y in 0..h {
        for x in 0..w {
            let a = px(actual, x, y);
            let g = px(golden, x, y);
            let base = g.or(a).unwrap_or([0, 0, 0, 0]);
            // The golden picture as a faint grey background.
            let grey = ((base[0] as u32 * 3 + base[1] as u32 * 6 + base[2] as u32) / 10) as u8;
            let faint = 160 + grey / 3;
            if p.mask.iter().any(|m| m.contains(x as i64, y as i64)) {
                diff.extend_from_slice(&[faint / 2, faint / 2, 255, 255]);
                continue;
            }
            compared += 1;
            let delta = match (a, g) {
                (Some(a), Some(g)) => (0..4).map(|c| a[c].abs_diff(g[c])).max().unwrap_or(0),
                _ => 255,
            };
            max_delta = max_delta.max(delta);
            let differs = delta > p.pixel_threshold;
            if differs {
                differing += 1;
                let (x, y) = (x as i64, y as i64);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
            diff.extend_from_slice(&match (a.is_some() && g.is_some(), differs) {
                (false, _) => [255, 0, 255, 255],
                (true, true) => [255, 0, 0, 255],
                (true, false) => [faint, faint, faint, 255],
            });
        }
    }
    let size_mismatch = (actual.width != golden.width || actual.height != golden.height)
        .then_some(((actual.width, actual.height), (golden.width, golden.height)));
    let fraction = if compared == 0 {
        0.0
    } else {
        differing as f64 / compared as f64
    };
    Verdict {
        differing,
        compared,
        max_delta,
        bbox: (x1 >= 0).then_some(Rect {
            x: x0,
            y: y0,
            w: x1 - x0 + 1,
            h: y1 - y0 + 1,
        }),
        size_mismatch,
        passed: size_mismatch.is_none() && fraction <= p.tolerance,
        diff: Rgba {
            width: w,
            height: h,
            data: diff,
        },
    }
}

/// The part of `img` under `r`, cut to the picture. Errors when nothing of
/// `r` lies inside (an element off the screen).
pub fn crop(img: &Rgba, r: Rect) -> Result<Rgba, String> {
    let x0 = r.x.max(0);
    let y0 = r.y.max(0);
    let x1 = (r.x + r.w).min(img.width as i64);
    let y1 = (r.y + r.h).min(img.height as i64);
    if x1 <= x0 || y1 <= y0 {
        return Err(format!(
            "the rectangle {}x{} at {},{} is outside the {}x{} screenshot",
            r.w, r.h, r.x, r.y, img.width, img.height
        ));
    }
    let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in y0..y1 {
        let start = ((y as u32 * img.width + x0 as u32) * 4) as usize;
        data.extend_from_slice(&img.data[start..start + (w * 4) as usize]);
    }
    Ok(Rgba {
        width: w,
        height: h,
        data,
    })
}

/// The share of the pixels of `img` whose R, G and B are each within
/// `threshold` of `rgb` (alpha is not looked at; an empty picture: 0) — "is
/// this area of the screen that colour", with room for scaling and video
/// compression noise.
pub fn color_share(img: &Rgba, rgb: [u8; 3], threshold: u8) -> f64 {
    let total = img.data.len() / 4;
    if total == 0 {
        return 0.0;
    }
    let near = img
        .data
        .chunks_exact(4)
        .filter(|p| (0..3).all(|c| p[c].abs_diff(rgb[c]) <= threshold))
        .count();
    near as f64 / total as f64
}

/// The most common colour of `img` (channels rounded to 16 levels), for a
/// report that says what the area showed instead.
pub fn dominant_color(img: &Rgba) -> Option<[u8; 3]> {
    let mut counts = std::collections::HashMap::<[u8; 3], usize>::new();
    for p in img.data.chunks_exact(4) {
        *counts
            .entry([p[0] & 0xf0, p[1] & 0xf0, p[2] & 0xf0])
            .or_default() += 1;
    }
    counts
        .into_iter()
        .max_by_key(|&(c, n)| (n, c))
        .map(|(c, _)| c.map(|v| v | 0x08))
}

/// The share of `img` in its most common colour, within
/// [`DEFAULT_PIXEL_THRESHOLD`] of it (an empty picture: 1) — how "one
/// colour" a picture is: a dark empty tile is 1.0, a logo on a background
/// far less.
pub fn flat_share(img: &Rgba) -> f64 {
    dominant_color(img).map_or(1.0, |c| color_share(img, c, DEFAULT_PIXEL_THRESHOLD))
}

/// Reads a picture file (PNG; whatever `image` can open) as RGBA.
pub fn load(path: &Path) -> Result<Rgba, String> {
    let img = image::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .to_rgba8();
    Ok(Rgba {
        width: img.width(),
        height: img.height(),
        data: img.into_raw(),
    })
}

/// Writes `img` as PNG, creating the folder.
pub fn save(img: &Rgba, path: &Path) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let buf = image::RgbaImage::from_raw(img.width, img.height, img.data.clone())
        .ok_or("the picture's buffer does not match its size")?;
    buf.save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// What a compare step does with its golden file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoldenPlan {
    /// Compare with the golden file.
    Compare,
    /// Write the actual picture as the golden one (`--update-golden`); the
    /// step passes and says so.
    Write { existed: bool },
    /// No golden file and no permission to write one: the step fails with a
    /// hint.
    Missing,
}

/// Golden files are rewritten only on purpose: `--update-golden` or
/// `REXON_UPDATE_GOLDEN=1`. A missing one is never made up silently — the
/// first run of a new step would otherwise "pass" against itself.
pub fn golden_plan(exists: bool, update: bool) -> GoldenPlan {
    match (exists, update) {
        (_, true) => GoldenPlan::Write { existed: exists },
        (true, false) => GoldenPlan::Compare,
        (false, false) => GoldenPlan::Missing,
    }
}

/// `REXON_UPDATE_GOLDEN` turns golden updates on when it is "1", "yes" or "true".
pub fn update_from_env(v: Option<&str>) -> bool {
    matches!(
        v.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "yes" | "true")
    )
}

/// How varied a picture is: a drawn photo or artwork has many colours and
/// none of them covers most of it; an empty frame, a one-colour fill or a
/// placeholder glyph on a plain background does not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Variety {
    /// Distinct colours after dropping the low 4 bits of each channel
    /// (antialiasing noise does not count as variety).
    pub colours: usize,
    /// The share of the pixels (0…1) of the most common of those colours.
    pub top_share: f64,
    pub pixels: usize,
}

/// [`Variety`] of a picture; alpha is ignored.
pub fn variety(img: &Rgba) -> Variety {
    let mut counts = std::collections::HashMap::<u16, usize>::new();
    for px in img.data.chunks_exact(4) {
        let key = ((px[0] as u16 >> 4) << 8) | ((px[1] as u16 >> 4) << 4) | (px[2] as u16 >> 4);
        *counts.entry(key).or_default() += 1;
    }
    let pixels = img.data.len() / 4;
    let top = counts.values().copied().max().unwrap_or(0);
    Variety {
        colours: counts.len(),
        top_share: if pixels == 0 {
            1.0
        } else {
            top as f64 / pixels as f64
        },
        pixels,
    }
}

// ── Fingerprints: is this the same picture, drawn at another size? ─────────

/// Side of a fingerprint, cells.
pub const PRINT_SIDE: usize = 8;

/// A picture's fingerprint: the mean colour of each cell of a
/// [`PRINT_SIDE`]² grid over an area of it, RGB. Scaling, a pixel or two of
/// shift and recompression barely move it; another picture does.
#[derive(Clone, Debug, PartialEq)]
pub struct Print(pub Vec<f32>);

/// The fingerprint of the area `[x0, x1) × [y0, y1)` of `img` (pixels,
/// fractional): each cell is the mean of the pixels whose centres fall in it.
/// An area outside the picture is clamped to it.
pub fn print_area(img: &Rgba, x0: f64, y0: f64, x1: f64, y1: f64) -> Print {
    let (w, h) = (img.width as f64, img.height as f64);
    let (x0, x1) = (x0.clamp(0.0, w), x1.clamp(0.0, w));
    let (y0, y1) = (y0.clamp(0.0, h), y1.clamp(0.0, h));
    let n = PRINT_SIDE;
    let mut sum = vec![0f64; n * n * 3];
    let mut cnt = vec![0u32; n * n];
    if x1 > x0 && y1 > y0 {
        let (cw, ch) = ((x1 - x0) / n as f64, (y1 - y0) / n as f64);
        let (px0, px1) = (x0.floor() as u32, (x1.ceil() as u32).min(img.width));
        let (py0, py1) = (y0.floor() as u32, (y1.ceil() as u32).min(img.height));
        for y in py0..py1 {
            let cy = y as f64 + 0.5;
            if cy < y0 || cy >= y1 {
                continue;
            }
            let gy = (((cy - y0) / ch) as usize).min(n - 1);
            for x in px0..px1 {
                let cx = x as f64 + 0.5;
                if cx < x0 || cx >= x1 {
                    continue;
                }
                let gx = (((cx - x0) / cw) as usize).min(n - 1);
                let p = ((y * img.width + x) * 4) as usize;
                let k = gy * n + gx;
                for c in 0..3 {
                    sum[k * 3 + c] += img.data[p + c] as f64;
                }
                cnt[k] += 1;
            }
        }
    }
    Print(
        (0..n * n * 3)
            .map(|i| {
                let c = cnt[i / 3];
                if c == 0 {
                    0.0
                } else {
                    (sum[i] / c as f64) as f32
                }
            })
            .collect(),
    )
}

/// The mean distance of two fingerprints per colour channel, 0…255.
pub fn print_distance(a: &Print, b: &Print) -> f64 {
    if a.0.len() != b.0.len() || a.0.is_empty() {
        return f64::INFINITY;
    }
    a.0.iter()
        .zip(&b.0)
        .map(|(x, y)| (x - y).abs() as f64)
        .sum::<f64>()
        / a.0.len() as f64
}

/// How a picture fills a box of `box_w × box_h`: the part of the box it
/// covers and the part of the picture shown there. Both are
/// `(x0, y0, x1, y1)`, the box's in box pixels, the picture's in picture
/// pixels.
pub type Placement = ((f64, f64, f64, f64), (f64, f64, f64, f64));

/// The ways a picture of `pic_w × pic_h` may fill a box: scaled to cover it
/// and cut in the middle (always), and — when it fits inside — at its own
/// size in the middle.
pub fn placements(pic_w: u32, pic_h: u32, box_w: f64, box_h: f64) -> Vec<Placement> {
    let (pw, ph) = (pic_w as f64, pic_h as f64);
    if pw <= 0.0 || ph <= 0.0 || box_w <= 0.0 || box_h <= 0.0 {
        return Vec::new();
    }
    let scale = (box_w / pw).max(box_h / ph);
    let (vw, vh) = (box_w / scale, box_h / scale);
    let (sx, sy) = ((pw - vw) / 2.0, (ph - vh) / 2.0);
    let mut out = vec![((0.0, 0.0, box_w, box_h), (sx, sy, sx + vw, sy + vh))];
    if pw <= box_w && ph <= box_h {
        let (bx, by) = ((box_w - pw) / 2.0, (box_h - ph) / 2.0);
        out.push(((bx, by, bx + pw, by + ph), (0.0, 0.0, pw, ph)));
    }
    out
}

/// Shrinks a rectangle `(x0, y0, x1, y1)` by `inset` of its size on every
/// side: the edges of a drawn picture carry its frame and rounded corners.
pub fn inset_rect(r: (f64, f64, f64, f64), inset: f64) -> (f64, f64, f64, f64) {
    let (dx, dy) = ((r.2 - r.0) * inset, (r.3 - r.1) * inset);
    (r.0 + dx, r.1 + dy, r.2 - dx, r.3 - dy)
}

/// How far `shown` (the box as drawn on screen) is from `pic` drawn into
/// that box the way a frame fills it ([`placements`]); the nearest way
/// counts. The outer `inset` of the covered part is left out.
pub fn shown_distance(shown: &Rgba, pic: &Rgba, inset: f64) -> f64 {
    let (bw, bh) = (shown.width as f64, shown.height as f64);
    placements(pic.width, pic.height, bw, bh)
        .into_iter()
        .map(|(b, p)| {
            let b = inset_rect(b, inset);
            let p = inset_rect(p, inset);
            print_distance(
                &print_area(shown, b.0, b.1, b.2, b.3),
                &print_area(pic, p.0, p.1, p.2, p.3),
            )
        })
        .fold(f64::INFINITY, f64::min)
}

/// A digest of a file's bytes (FNV-1a, 64 bits): two files with one digest
/// hold one picture.
pub fn digest(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Reads a picture file of any format `image` knows (PNG, JPEG, GIF — its
/// first frame —, WebP), by its bytes, not its name: a cache names files
/// after a link whose extension may lie.
pub fn decode(path: &Path) -> Result<Rgba, String> {
    let img = image::ImageReader::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .decode()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .to_rgba8();
    Ok(Rgba {
        width: img.width(),
        height: img.height(),
        data: img.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variety_tells_a_picture_from_a_fill() {
        let fill = solid(40, 30, [20, 24, 30, 255]);
        let v = variety(&fill);
        assert_eq!((v.colours, v.pixels), (1, 1200));
        assert!((v.top_share - 1.0).abs() < 1e-9);
        // A gradient: many colours, none covering much.
        let mut grad = solid(64, 64, [0, 0, 0, 255]);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let i = ((y * 64 + x) * 4) as usize;
                grad.data[i] = (x * 4) as u8;
                grad.data[i + 1] = (y * 4) as u8;
                grad.data[i + 2] = 128;
            }
        }
        let v = variety(&grad);
        assert_eq!(v.colours, 256);
        assert!(v.top_share < 0.01, "{v:?}");
        // Noise of a few levels in a fill stays one colour.
        let mut noisy = solid(10, 10, [64, 64, 64, 255]);
        noisy.data[0] = 70;
        assert_eq!(variety(&noisy).colours, 1);
        assert_eq!(variety(&solid(0, 0, [0; 4])).top_share, 1.0);
    }

    fn solid(w: u32, h: u32, c: [u8; 4]) -> Rgba {
        Rgba {
            width: w,
            height: h,
            data: c.repeat((w * h) as usize),
        }
    }

    fn set(img: &mut Rgba, x: u32, y: u32, c: [u8; 4]) {
        let i = ((y * img.width + x) * 4) as usize;
        img.data[i..i + 4].copy_from_slice(&c);
    }

    #[test]
    fn a_dark_empty_tile_is_flat_and_a_logo_is_not() {
        let empty = solid(300, 170, [22, 32, 45, 255]);
        assert_eq!(flat_share(&empty), 1.0);
        // A logo of 40×40 on the same background: 3 % of the tile.
        let mut logo = empty.clone();
        for y in 60..100 {
            for x in 130..170 {
                set(&mut logo, x, y, [30, 120, 220, 255]);
            }
        }
        assert!(flat_share(&logo) < 0.98);
        // A small throbber (6×6) still counts as something at the default.
        let mut dot = empty.clone();
        for y in 80..86 {
            for x in 150..156 {
                set(&mut dot, x, y, [240, 240, 240, 255]);
            }
        }
        assert!(flat_share(&dot) < 0.9995);
    }

    #[test]
    fn identical_pictures_pass_with_nothing_differing() {
        let a = solid(10, 10, [10, 20, 30, 255]);
        let v = compare(&a, &a, &Params::default());
        assert!(v.passed);
        assert_eq!((v.differing, v.compared, v.max_delta), (0, 100, 0));
        assert_eq!(v.bbox, None);
        assert_eq!((v.diff.width, v.diff.height), (10, 10));
        assert_eq!(v.diff.data.len(), 400);
    }

    #[test]
    fn noise_under_the_pixel_threshold_does_not_count() {
        let g = solid(10, 10, [100, 100, 100, 255]);
        let mut a = g.clone();
        set(&mut a, 3, 3, [124, 100, 100, 255]); // exactly the threshold
        let v = compare(&a, &g, &Params::default());
        assert_eq!((v.differing, v.max_delta), (0, 24));
        set(&mut a, 3, 3, [125, 100, 100, 255]);
        let v = compare(&a, &g, &Params::default());
        assert_eq!(v.differing, 1);
        assert_eq!(
            v.bbox,
            Some(Rect {
                x: 3,
                y: 3,
                w: 1,
                h: 1
            })
        );
        // The alpha channel counts like the colours.
        let mut a = g.clone();
        set(&mut a, 0, 0, [100, 100, 100, 0]);
        assert_eq!(compare(&a, &g, &Params::default()).differing, 1);
    }

    #[test]
    fn the_tolerance_is_a_share_of_the_pixels() {
        let g = solid(10, 10, [0, 0, 0, 255]);
        let mut a = g.clone();
        for x in 0..2 {
            set(&mut a, x, 0, [255, 255, 255, 255]);
        }
        let p = |tolerance| Params {
            tolerance,
            ..Params::default()
        };
        let v = compare(&a, &g, &p(0.02));
        assert!(v.passed, "2 of 100 is within 2 %");
        assert!((v.fraction() - 0.02).abs() < 1e-9);
        assert!(!compare(&a, &g, &p(0.019)).passed);
        assert!(!compare(&a, &g, &p(0.0)).passed);
        let v = compare(&a, &g, &p(0.019));
        assert_eq!(
            v.bbox,
            Some(Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 1
            })
        );
        // Red where it differs, grey elsewhere.
        assert_eq!(&v.diff.data[0..4], &[255, 0, 0, 255]);
        let grey = &v.diff.data[8..12];
        assert!(grey[0] == grey[1] && grey[1] == grey[2] && grey[0] >= 160);
        assert!(v
            .summary(&p(0.019))
            .contains("2.000 % of 100 pixels differ"));
    }

    #[test]
    fn masked_areas_are_left_out_of_count_and_total() {
        let g = solid(10, 10, [0, 0, 0, 255]);
        let mut a = g.clone();
        for x in 0..10 {
            set(&mut a, x, 0, [255, 0, 0, 255]); // a clock along the top row
        }
        let p = Params {
            tolerance: 0.0,
            mask: vec![Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 1,
            }],
            ..Params::default()
        };
        let v = compare(&a, &g, &p);
        assert!(v.passed);
        assert_eq!((v.differing, v.compared), (0, 90));
        assert_eq!(&v.diff.data[0..4], &[80, 80, 255, 255], "masked shows blue");
        // A mask partly outside the picture is fine.
        let p = Params {
            mask: vec![Rect {
                x: -5,
                y: -5,
                w: 100,
                h: 6,
            }],
            ..p
        };
        assert!(compare(&a, &g, &p).passed);
    }

    #[test]
    fn different_sizes_fail_and_the_diff_covers_both() {
        let g = solid(10, 10, [0, 0, 0, 255]);
        let a = solid(12, 10, [0, 0, 0, 255]);
        let v = compare(
            &a,
            &g,
            &Params {
                tolerance: 1.0,
                ..Params::default()
            },
        );
        assert!(!v.passed, "no tolerance excuses a size change");
        assert_eq!(v.size_mismatch, Some(((12, 10), (10, 10))));
        assert_eq!(v.differing, 20);
        assert_eq!((v.diff.width, v.diff.height), (12, 10));
        assert_eq!(&v.diff.data[40..44], &[255, 0, 255, 255], "only one has it");
        assert!(v
            .summary(&Params::default())
            .starts_with("size 12x10 instead of the golden 10x10"));
    }

    #[test]
    fn crop_cuts_the_rectangle_and_clips_to_the_picture() {
        let mut img = solid(4, 3, [0, 0, 0, 255]);
        set(&mut img, 2, 1, [9, 9, 9, 255]);
        let c = crop(
            &img,
            Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
            },
        )
        .unwrap();
        assert_eq!((c.width, c.height), (2, 2));
        assert_eq!(&c.data[4..8], &[9, 9, 9, 255]);
        let c = crop(
            &img,
            Rect {
                x: 2,
                y: -1,
                w: 10,
                h: 3,
            },
        )
        .unwrap();
        assert_eq!((c.width, c.height), (2, 2));
        assert!(crop(
            &img,
            Rect {
                x: 5,
                y: 0,
                w: 2,
                h: 2
            }
        )
        .unwrap_err()
        .contains("outside"));
    }

    #[test]
    fn png_round_trip() {
        let dir = std::env::temp_dir().join(format!("rexon-vc-{}", std::process::id()));
        let p = dir.join("sub/x.png");
        let mut img = solid(3, 2, [1, 2, 3, 255]);
        set(&mut img, 1, 1, [200, 100, 50, 128]);
        save(&img, &p).unwrap();
        assert_eq!(load(&p).unwrap(), img);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load(&dir.join("none.png")).is_err());
    }

    #[test]
    fn golden_files_are_written_only_on_purpose() {
        assert_eq!(golden_plan(true, false), GoldenPlan::Compare);
        assert_eq!(golden_plan(false, false), GoldenPlan::Missing);
        assert_eq!(
            golden_plan(false, true),
            GoldenPlan::Write { existed: false }
        );
        assert_eq!(golden_plan(true, true), GoldenPlan::Write { existed: true });
        assert!(update_from_env(Some("1")) && update_from_env(Some(" Yes ")));
        assert!(
            !update_from_env(None) && !update_from_env(Some("0")) && !update_from_env(Some(""))
        );
    }

    #[test]
    fn colour_share_counts_pixels_near_the_colour() {
        let img = Rgba {
            width: 4,
            height: 1,
            data: vec![
                208, 32, 144, 255, // the colour
                200, 40, 150, 255, // within 10
                0, 0, 0, 255, // black
                208, 32, 200, 255, // blue too far
            ],
        };
        assert_eq!(color_share(&img, [208, 32, 144], 10), 0.5);
        assert_eq!(color_share(&img, [208, 32, 144], 0), 0.25);
        assert_eq!(
            color_share(
                &Rgba {
                    width: 0,
                    height: 0,
                    data: vec![]
                },
                [0, 0, 0],
                10
            ),
            0.0
        );
        let three = Rgba {
            width: 3,
            height: 1,
            data: vec![0, 0, 0, 255, 32, 192, 64, 255, 34, 194, 66, 255],
        };
        assert_eq!(dominant_color(&three), Some([0x28, 0xc8, 0x48]));
    }

    /// A picture whose colour runs from left to right and top to bottom:
    /// every part of it differs from every other.
    fn gradient(w: u32, h: u32, flip: bool) -> Rgba {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f64 / w as f64, y as f64 / h as f64);
                let a = if flip { 1.0 - fx } else { fx };
                data.extend_from_slice(&[(a * 255.0) as u8, (fy * 255.0) as u8, 128, 255]);
            }
        }
        Rgba {
            width: w,
            height: h,
            data,
        }
    }

    /// `pic` as a frame fills a `bw × bh` box: scaled to cover it, cut in
    /// the middle (nearest pixel).
    fn drawn_cover(pic: &Rgba, bw: u32, bh: u32) -> Rgba {
        let ((_, _, _, _), (sx, sy, ex, ey)) =
            placements(pic.width, pic.height, bw as f64, bh as f64)[0];
        let mut data = Vec::new();
        for y in 0..bh {
            for x in 0..bw {
                let px = (sx + (x as f64 + 0.5) / bw as f64 * (ex - sx)) as u32;
                let py = (sy + (y as f64 + 0.5) / bh as f64 * (ey - sy)) as u32;
                let p = ((py.min(pic.height - 1) * pic.width + px.min(pic.width - 1)) * 4) as usize;
                data.extend_from_slice(&pic.data[p..p + 4]);
            }
        }
        Rgba {
            width: bw,
            height: bh,
            data,
        }
    }

    #[test]
    fn a_picture_drawn_smaller_and_cut_is_still_itself() {
        let pic = gradient(1920, 1080, false);
        let shown = drawn_cover(&pic, 288, 170);
        assert!(shown_distance(&shown, &pic, 0.06) < 2.0);
        // Another picture in the same box is far.
        let other = gradient(1920, 1080, true);
        assert!(shown_distance(&shown, &other, 0.06) > 30.0);
    }

    #[test]
    fn a_small_picture_at_its_own_size_is_itself() {
        let pic = gradient(100, 60, false);
        let mut shown = solid(288, 170, [20, 30, 40, 255]);
        for y in 0..60u32 {
            for x in 0..100u32 {
                let (bx, by) = (94 + x, 55 + y);
                let d = ((by * 288 + bx) * 4) as usize;
                let s = ((y * 100 + x) * 4) as usize;
                shown.data[d..d + 4].copy_from_slice(&pic.data[s..s + 4]);
            }
        }
        assert!(shown_distance(&shown, &pic, 0.06) < 2.0);
    }

    #[test]
    fn placements_cover_and_pad() {
        let p = placements(1000, 500, 300.0, 170.0);
        assert_eq!(p.len(), 1, "a large picture only covers");
        let (b, src) = p[0];
        assert_eq!(b, (0.0, 0.0, 300.0, 170.0));
        // 170/500 is the larger scale: the full height, the middle of the width.
        assert!((src.1 - 0.0).abs() < 1e-9 && (src.3 - 500.0).abs() < 1e-9);
        assert!(((src.2 - src.0) - 300.0 / 0.34).abs() < 1e-6);
        assert_eq!(placements(100, 50, 300.0, 170.0).len(), 2);
        assert!(placements(0, 50, 300.0, 170.0).is_empty());
    }

    #[test]
    fn digest_tells_bytes_apart() {
        assert_eq!(digest(b"abc"), digest(b"abc"));
        assert_ne!(digest(b"abc"), digest(b"abd"));
    }
}
