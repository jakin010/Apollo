use apollo_config::ModelConfig;

use super::PaddleOcrVl;

/// Pixels per patch side.
pub(super) const PATCH: u32 = 14;
/// Sides are multiples of this: a patch, merged 2×2 into one image token.
pub(super) const FACTOR: u32 = PATCH * 2;
/// The fewest pixels an image is read at (`preprocessor_config.json`).
pub(super) const MIN_PIXELS: u64 = 147_384;
/// The most pixels the model was trained to read (`preprocessor_config.json`).
pub(super) const MODEL_MAX_PIXELS: u64 = 2_822_400;
/// The default `max_pixels`: 768 image tokens, about 0.6 megapixels (1008×560
/// for a 16:9 frame). On captions, memes, chat screenshots, watermarks and
/// 22-pixel print on a 1080p frame it read what 1 megapixel did, in ~55% of
/// the time; at 0.4 megapixels digits and punctuation started to slip. The
/// model's own maximum (2.8 megapixels) is for dense documents.
pub(crate) const DEFAULT_MAX_PIXELS: u64 = 602_112;
/// Images reading under this many pixels high are read whole: cut into
/// bands, a short strip of text would only be cut through.
pub(crate) const BAND_MIN_HEIGHT: u32 = 16 * FACTOR;
/// Images whose sides differ by more than this factor are not read (the
/// model's limit).
pub(super) const MAX_ASPECT: f64 = 200.0;

impl PaddleOcrVl {
    /// The size an image of `width`×`height` is read at under `max_pixels`: its
    /// shape kept, each side a multiple of 28, its area between the model's
    /// minimum and `max_pixels`. `None` when the image is too long and thin for
    /// the model (sides more than 200× apart).
    pub(crate) fn fit(width: u32, height: u32, max_pixels: u64) -> Option<(u32, u32)> {
        if width == 0 || height == 0 {
            return None;
        }
        let (mut w, mut h) = (f64::from(width), f64::from(height));
        let factor = f64::from(FACTOR);
        // Thin images are first stretched to one patch row (or column).
        if h < factor {
            w = (w * factor / h).round();
            h = factor;
        }
        if w < factor {
            h = (h * factor / w).round();
            w = factor;
        }
        if w.max(h) / w.min(h) > MAX_ASPECT {
            return None;
        }
        let round = |x: f64| ((x / factor).round() * factor).max(factor);
        let (mut w_bar, mut h_bar) = (round(w), round(h));
        let max = max_pixels.max(MIN_PIXELS) as f64;
        if w_bar * h_bar > max {
            let beta = (w * h / max).sqrt();
            w_bar = ((w / beta / factor).floor() * factor).max(factor);
            h_bar = ((h / beta / factor).floor() * factor).max(factor);
        } else if w_bar * h_bar < MIN_PIXELS as f64 {
            let beta = (MIN_PIXELS as f64 / (w * h)).sqrt();
            w_bar = (w * beta / factor).ceil() * factor;
            h_bar = (h * beta / factor).ceil() * factor;
        }
        Some((w_bar as u32, h_bar as u32))
    }

    /// The `max_pixels` a model config reads at.
    pub(crate) fn max_pixels(cfg: &ModelConfig) -> u64 {
        cfg.max_pixels
            .unwrap_or(DEFAULT_MAX_PIXELS)
            .min(MODEL_MAX_PIXELS)
    }

    /// Whether an image read at `width`×`height` (see [`Self::fit`]) is read in bands:
    /// when it is at least [`BAND_MIN_HEIGHT`] high, and half of it is at least
    /// the model's minimum, so its bands are read at its scale (a smaller band
    /// would be scaled up to the minimum).
    pub(super) fn banded(width: u32, height: u32) -> bool {
        height >= BAND_MIN_HEIGHT && u64::from(width) * u64::from(height) >= 2 * MIN_PIXELS
    }

    /// The rows of the bands an image `height` pixels high is read in: three,
    /// each half its height, a quarter of it apart, as `(top, height)`.
    pub(super) fn bands(height: u32) -> [(u32, u32); 3] {
        let band = height.div_ceil(2);
        [(0, band), (height / 4, band), (height - band, band)]
    }
}
