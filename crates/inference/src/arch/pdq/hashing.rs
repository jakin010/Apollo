use apollo_domain::DecodedImage;

use super::PdqHash;

/// Images with a side shorter than this get an empty hash of quality 0, as
/// in the reference.
const MIN_SIDE: usize = 5;
/// Images with a side longer than this are first resized to `RESIZE`×`RESIZE`
/// by nearest neighbour, as Meta's file hasher does (with CImg), so a hash
/// matches what Meta's tools compute for the same image.
const RESIZE: usize = 512;

impl PdqHash {
    /// The PDQ hash of an image and its quality (0–100; below 50 is unreliable).
    pub fn from_image(image: &DecodedImage) -> (Self, u32) {
        match Self::dct(image) {
            Some((dct, quality)) => (Self::from_dct(&dct), quality),
            None => (Self::default(), 0),
        }
    }

    /// The image's 8 dihedral hashes — the hashes of its rotations by 90°, 180°
    /// and 270° and its mirror images, derived from one DCT — and its quality.
    /// In the reference's order: original, rotate 90, rotate 180, rotate 270,
    /// flip x, flip y, flip about the diagonal, flip about the anti-diagonal.
    pub fn dihedral(image: &DecodedImage) -> ([Self; 8], u32) {
        let Some((dct, quality)) = Self::dct(image) else {
            return ([Self::default(); 8], 0);
        };
        let variant = |f: fn(usize, usize) -> (usize, usize, bool)| {
            let mut out = [0f32; 256];
            for i in 0..16 {
                for j in 0..16 {
                    let (oi, oj, negate) = f(i, j);
                    let v = dct[i * 16 + j];
                    out[oi * 16 + oj] = if negate { -v } else { v };
                }
            }
            Self::from_dct(&out)
        };
        fn odd(n: usize) -> bool {
            n & 1 == 1
        }
        let hashes = [
            Self::from_dct(&dct),
            variant(|i, j| (j, i, !odd(j))),
            variant(|i, j| (i, j, odd(i + j))),
            variant(|i, j| (j, i, !odd(i))),
            variant(|i, j| (i, j, !odd(i))),
            variant(|i, j| (i, j, !odd(j))),
            variant(|i, j| (j, i, false)),
            variant(|i, j| (j, i, odd(i + j))),
        ];
        (hashes, quality)
    }

    /// One bit per coefficient, set when it is above the median.
    fn from_dct(dct: &[f32; 256]) -> Self {
        let mut sorted = *dct;
        sorted.sort_by(f32::total_cmp);
        // The 128th smallest of 256: the lower median, which the reference's
        // Torben median returns.
        let median = sorted[127];
        let mut hash = Self::default();
        for (bit, &v) in dct.iter().enumerate() {
            if v > median {
                hash.set(bit);
            }
        }
        hash
    }

    /// The 16×16 DCT of the image and its quality, or `None` for an image too
    /// small to hash.
    fn dct(image: &DecodedImage) -> Option<([f32; 256], u32)> {
        let (mut luma, rows, cols) = Self::luminance(image)?;
        if rows < MIN_SIDE || cols < MIN_SIDE {
            return None;
        }
        let small = if rows == 64 && cols == 64 {
            // Already 64×64: used as it is, as in the reference.
            let mut out = [0f32; 64 * 64];
            out.copy_from_slice(&luma);
            out
        } else {
            let mut tmp = vec![0f32; luma.len()];
            let along_rows = jarosz_window(cols);
            let along_cols = jarosz_window(rows);
            for _ in 0..2 {
                for r in 0..rows {
                    box_1d(&luma, &mut tmp, r * cols, 1, cols, along_rows);
                }
                for c in 0..cols {
                    box_1d(&tmp, &mut luma, c, cols, rows, along_cols);
                }
            }
            decimate(&luma, rows, cols)
        };
        Some((dct_16(&small), quality(&small)))
    }

    /// The image's luminance as rows × cols floats, after the [`RESIZE`] step.
    fn luminance(image: &DecodedImage) -> Option<(Vec<f32>, usize, usize)> {
        let (w, h) = (image.width as usize, image.height as usize);
        if image.data.len() < w * h * 3 {
            return None;
        }
        let luma_at = |x: usize, y: usize| {
            let i = (y * w + x) * 3;
            let px = &image.data[i..i + 3];
            0.299f32 * f32::from(px[0]) + 0.587f32 * f32::from(px[1]) + 0.114f32 * f32::from(px[2])
        };
        // CImg's nearest-neighbour resize: output pixel k takes source pixel
        // ⌊k · size / RESIZE⌋ along each axis.
        let (rows, cols, xs, ys): (usize, usize, Vec<usize>, Vec<usize>) =
            if w > RESIZE || h > RESIZE {
                let pick = |n: usize| (0..RESIZE).map(|k| k * n / RESIZE).collect();
                (RESIZE, RESIZE, pick(w), pick(h))
            } else {
                (h, w, (0..w).collect(), (0..h).collect())
            };
        let mut out = Vec::with_capacity(rows * cols);
        for &y in &ys {
            for &x in &xs {
                out.push(luma_at(x, y));
            }
        }
        Some((out, rows, cols))
    }
}

/// The Jarosz box-filter window for reducing `size` to 64.
fn jarosz_window(size: usize) -> usize {
    size.div_ceil(2 * 64)
}

/// A centered moving average of window `window` over `len` values of
/// `input` starting at `start`, `stride` apart, into the same positions of
/// `output`. The window shrinks at the ends. Written as the reference's
/// `box1DFloat`, down to the order of float operations.
pub(super) fn box_1d(
    input: &[f32], output: &mut [f32], start: usize, stride: usize, len: usize, window: usize,
) {
    let half = (window + 2) / 2;
    let at = |i: usize| start + i * stride;
    let mut sum = 0f32;
    let mut count = 0usize;
    let (mut left, mut right, mut out) = (0usize, 0usize, 0usize);
    // Phase 1: fill the leading half window.
    for _ in 0..half.saturating_sub(1).min(len) {
        sum += input[at(right)];
        count += 1;
        right += 1;
    }
    // Phase 2: write while the window grows to full size.
    for _ in 0..(window + 1).saturating_sub(half) {
        if right >= len {
            break;
        }
        sum += input[at(right)];
        count += 1;
        right += 1;
        output[at(out)] = sum / count as f32;
        out += 1;
    }
    // Phase 3: slide the full window (add, then subtract, as the reference).
    while right < len {
        sum += input[at(right)];
        sum -= input[at(left)];
        right += 1;
        left += 1;
        output[at(out)] = sum / count as f32;
        out += 1;
    }
    // Phase 4: write while the window shrinks at the end.
    while out < len {
        sum -= input[at(left)];
        left += 1;
        count -= 1;
        output[at(out)] = sum / count.max(1) as f32;
        out += 1;
    }
}

/// Sample the filtered buffer at 64×64 evenly spaced points.
fn decimate(buf: &[f32], rows: usize, cols: usize) -> [f32; 64 * 64] {
    let mut out = [0f32; 64 * 64];
    for i in 0..64 {
        let r = (((i as f64 + 0.5) * rows as f64) / 64.0) as usize;
        for j in 0..64 {
            let c = (((j as f64 + 0.5) * cols as f64) / 64.0) as usize;
            out[i * 64 + j] = buf[r.min(rows - 1) * cols + c.min(cols - 1)];
        }
    }
    out
}

/// PDQ's quality: the summed (scaled) gradient between neighbouring pixels
/// of the 64×64 image, capped at 100.
fn quality(buf: &[f32; 64 * 64]) -> u32 {
    let mut sum: u64 = 0;
    let step = |u: f32, v: f32| (((u - v) * 100.0) / 255.0).abs() as u64;
    for i in 0..63 {
        for j in 0..64 {
            sum += step(buf[i * 64 + j], buf[(i + 1) * 64 + j]);
        }
    }
    for i in 0..64 {
        for j in 0..63 {
            sum += step(buf[i * 64 + j], buf[i * 64 + j + 1]);
        }
    }
    (sum / 90).min(100) as u32
}

/// The 16×16 low-frequency DCT of a 64×64 buffer, without the DC terms:
/// `D · A · Dᵀ` with `D[i][j] = √(2/64) · cos(π / 128 · (i + 1) · (2j + 1))`,
/// rounded and summed as in the reference.
fn dct_16(a: &[f32; 64 * 64]) -> [f32; 256] {
    // The reference keeps the scale as a float, then multiplies in double.
    let scale = (2.0f64 / 64.0).sqrt() as f32;
    let mut d = [[0f32; 64]; 16];
    for (i, row) in d.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            let angle = std::f64::consts::PI / 2.0 / 64.0 * (i + 1) as f64 * (2 * j + 1) as f64;
            *v = (f64::from(scale) * angle.cos()) as f32;
        }
    }
    // T = D · A (16×64), each sum in order of k.
    let mut t = [[0f32; 64]; 16];
    for i in 0..16 {
        for j in 0..64 {
            let mut sum = 0f32;
            for k in 0..64 {
                sum += d[i][k] * a[k * 64 + j];
            }
            t[i][j] = sum;
        }
    }
    // B = T · Dᵀ (16×16).
    let mut b = [0f32; 256];
    for i in 0..16 {
        for j in 0..16 {
            let mut sum = 0f32;
            for k in 0..64 {
                sum += t[i][k] * d[j][k];
            }
            b[i * 16 + j] = sum;
        }
    }
    b
}
