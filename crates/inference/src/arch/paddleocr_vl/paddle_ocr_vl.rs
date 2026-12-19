use std::sync::Mutex;

use candle_core::{D, DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::paddleocr_vl::{Config, PaddleOCRVLModel};
use image::RgbImage;
use image::imageops::FilterType;
use tokenizers::Tokenizer;

use apollo_config::ModelConfig;
use apollo_domain::DecodedImage;
use apollo_domain::cancel::CancelToken;

use super::line::Line;
use super::sizing::{FACTOR, MAX_ASPECT, PATCH};
use crate::ImageToText;
use crate::error::InferenceError;
use crate::model::ModelSource;

/// The default `max_tokens`: a page of text. Reading stops at the end token
/// long before this for most images.
pub(crate) const DEFAULT_MAX_TOKENS: usize = 512;
/// The default `min_confidence`. Reading whole images, the made-up text of
/// images without text started at 0.03–0.11 and real text at 0.57–1.00;
/// small text on a busy photo, which the model barely reads, at 0.10–0.14
/// (from a band, at 0.9).
pub(crate) const DEFAULT_MIN_CONFIDENCE: f32 = 0.2;
/// The task the model was trained with for plain text reading.
const TASK: &str = "OCR:";

/// A loaded PaddleOCR-VL model.
pub(crate) struct PaddleOcrVl {
    /// Generation keeps a cache of the sequence, so one image at a time.
    model: Mutex<PaddleOCRVLModel>,
    tokenizer: Tokenizer,
    device: Device,
    dtype: DType,
    max_pixels: u64,
    max_tokens: usize,
    /// A read whose first token is less likely than this is dropped.
    min_confidence: f32,
    /// Token ids before the image's tokens (`<bos>User: <vision start>`)
    /// and after them (`<vision end>OCR:\nAssistant: `).
    before_image: Vec<u32>,
    after_image: Vec<u32>,
    image_token: u32,
    end_token: u32,
}

/// What one read gave: its tokens with their probabilities, and the first
/// token's probability (1 with none).
struct Read {
    tokens: Vec<(u32, f32)>,
    confidence: f32,
}

impl PaddleOcrVl {
    /// Load PaddleOCR-VL from its Hub repo.
    pub(crate) fn load(
        source: &ModelSource, cfg: &ModelConfig, device: &Device,
    ) -> Result<Self, InferenceError> {
        let config: Config = serde_json::from_slice(&std::fs::read(source.file("config.json")?)?)
            .map_err(|e| InferenceError::Config(format!("config.json: {e}")))?;
        let tokenizer = Tokenizer::from_file(source.file("tokenizer.json")?)
            .map_err(|e| InferenceError::Config(format!("tokenizer.json: {e}")))?;
        let weights = source.file("model.safetensors")?;
        // The weights are bf16; they are read as f32, which every device runs
        // and which reads the same as the reference implementation.
        let dtype = DType::F32;
        // SAFETY: mmap of a trusted, locally-cached safetensors file.
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[weights], dtype, device)? };
        let model = PaddleOCRVLModel::new(&config, vb)?;

        let token = |name: &str| {
            tokenizer.token_to_id(name).ok_or_else(|| {
                InferenceError::Config(format!("the tokenizer has no '{name}' token"))
            })
        };
        let encode = |text: &str| {
            tokenizer
                .encode(text, false)
                .map(|e| e.get_ids().to_vec())
                .map_err(|e| InferenceError::Config(format!("tokenizer: {e}")))
        };
        let mut before_image = vec![token("<|begin_of_sentence|>")?];
        before_image.extend(encode("User: ")?);
        before_image.push(config.vision_start_token_id);
        let mut after_image = vec![config.vision_end_token_id];
        after_image.extend(encode(TASK)?);
        after_image.extend(encode("\nAssistant: ")?);

        Ok(Self {
            model: Mutex::new(model),
            tokenizer: tokenizer.clone(),
            device: device.clone(),
            dtype,
            max_pixels: Self::max_pixels(cfg),
            max_tokens: cfg.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            min_confidence: cfg.min_confidence.unwrap_or(DEFAULT_MIN_CONFIDENCE),
            before_image,
            after_image,
            image_token: config.image_token_id,
            end_token: token("</s>")?,
        })
    }

    /// The text in an image: read in bands, or whole when it is short.
    /// `cancel` is checked before each band; `after_band` gets the index of
    /// each band read.
    pub(super) fn read_image(
        &self, image: &DecodedImage, cancel: &CancelToken, after_band: &mut dyn FnMut(usize),
    ) -> Result<String, InferenceError> {
        InferenceError::unless_cancelled(cancel)?;
        let (width, height) =
            Self::fit(image.width, image.height, self.max_pixels).ok_or_else(|| {
                InferenceError::Preprocess(format!(
                    "a {}x{} image is too long and thin to read (sides more than {MAX_ASPECT}x apart)",
                    image.width, image.height
                ))
            })?;
        if !Self::banded(width, height) {
            let read =
                self.read_region(image, self.max_pixels, self.max_tokens, self.min_confidence)?;
            return self.decode(&read.tokens);
        }
        let row = image.width as usize * 3;
        let mut lines = Vec::new();
        // `max_tokens` is for the whole image: what a band reads, the next
        // band has less of.
        let mut budget = self.max_tokens;
        for (band, (top, rows)) in Self::bands(image.height).into_iter().enumerate() {
            if budget == 0 {
                break;
            }
            InferenceError::unless_cancelled(cancel)?;
            let (top, rows) = (top as usize, rows as usize);
            let region = DecodedImage {
                width: image.width,
                height: rows as u32,
                data: image
                    .data
                    .get(top * row..(top + rows) * row)
                    .ok_or_else(|| {
                        InferenceError::Preprocess("image buffer has the wrong size".into())
                    })?
                    .to_vec(),
            };
            // Half the image, so half its pixels: the same scale.
            let read =
                self.read_region(&region, self.max_pixels / 2, budget, self.min_confidence)?;
            budget = budget.saturating_sub(read.tokens.len());
            lines.extend(self.lines(band, &read.tokens)?);
            after_band(band);
        }
        Ok(Line::merge(lines).join("\n"))
    }

    /// The text of `tokens`, trimmed.
    fn decode(&self, tokens: &[(u32, f32)]) -> Result<String, InferenceError> {
        let ids: Vec<u32> = tokens.iter().map(|&(t, _)| t).collect();
        let text = self
            .tokenizer
            .decode(&ids, true)
            .map_err(|e| InferenceError::Preprocess(format!("decoding the text: {e}")))?;
        Ok(text.trim().to_string())
    }

    /// The lines of a band's read, each scored by its least likely token.
    fn lines(&self, band: usize, tokens: &[(u32, f32)]) -> Result<Vec<Line>, InferenceError> {
        let mut lines = Vec::new();
        let mut start = 0;
        for (i, &(token, _)) in tokens.iter().enumerate() {
            let piece = self.tokenizer.decode(&[token], false).unwrap_or_default();
            if piece.contains('\n') || i + 1 == tokens.len() {
                let line = &tokens[start..=i];
                let text = self.decode(line)?;
                if !text.is_empty() {
                    lines.extend(text.lines().map(|l| Line {
                        band,
                        text: l.trim().to_string(),
                        score: line.iter().map(|&(_, p)| p).fold(1.0, f32::min),
                    }));
                }
                start = i + 1;
            }
        }
        lines.retain(|l| !l.text.is_empty());
        Ok(lines)
    }

    /// Read one image (or band), at up to `max_pixels`, writing at most
    /// `max_tokens` tokens; none when the first is less likely than
    /// `min_confidence`.
    fn read_region(
        &self, image: &DecodedImage, max_pixels: u64, max_tokens: usize, min_confidence: f32,
    ) -> Result<Read, InferenceError> {
        let (width, height) =
            Self::fit(image.width, image.height, max_pixels).ok_or_else(|| {
                InferenceError::Preprocess(format!(
                    "a {}x{} image is too long and thin to read (sides more than {MAX_ASPECT}x apart)",
                    image.width, image.height
                ))
            })?;
        let pixels = self.pixels(image, width, height)?;
        let grid = Tensor::new(&[[1u32, height / PATCH, width / PATCH]], &self.device)?;
        let image_tokens = ((width / FACTOR) * (height / FACTOR)) as usize;
        let mut ids =
            Vec::with_capacity(self.before_image.len() + image_tokens + self.after_image.len());
        ids.extend_from_slice(&self.before_image);
        ids.extend(std::iter::repeat_n(self.image_token, image_tokens));
        ids.extend_from_slice(&self.after_image);
        let ids = Tensor::new(ids.as_slice(), &self.device)?.unsqueeze(0)?;

        let read = {
            let mut model = self
                .model
                .lock()
                .map_err(|_| InferenceError::Unsupported("the model is poisoned".into()))?;
            self.generate(
                &mut model,
                &ids,
                (&pixels, &grid),
                max_tokens.max(1),
                min_confidence,
            )?
        };
        tracing::debug!(
            width,
            height,
            tokens = read.tokens.len(),
            confidence = read.confidence,
            "read an image"
        );
        Ok(read)
    }

    /// Greedy decoding: the image and prompt in one pass, then one token at a
    /// time until the end token (left out) or `max_tokens`, none when the
    /// first is less likely than `min_confidence` (the model being unsure
    /// there is any text).
    fn generate(
        &self, model: &mut PaddleOCRVLModel, ids: &Tensor, (pixels, grid): (&Tensor, &Tensor),
        max_tokens: usize, min_confidence: f32,
    ) -> Result<Read, InferenceError> {
        model.clear_kv_cache();
        let mut logits = model.forward(ids, Some(pixels), Some(grid), 0)?;
        let mut offset = ids.dim(1)?;
        let mut tokens = Vec::new();
        let mut confidence = 1.0;
        loop {
            // The likeliest token and its probability, in one read back.
            let probs = candle_nn::ops::softmax_last_dim(&logits.to_dtype(DType::F32)?)?;
            let best = Tensor::cat(
                &[
                    probs.max_keepdim(D::Minus1)?,
                    probs.argmax_keepdim(D::Minus1)?.to_dtype(DType::F32)?,
                ],
                D::Minus1,
            )?
            .flatten_all()?
            .to_vec1::<f32>()?;
            let (p, token) = (best[0], best[1] as u32);
            if token == self.end_token {
                break;
            }
            if tokens.is_empty() {
                confidence = p;
                if p < min_confidence {
                    break;
                }
            }
            tokens.push((token, p));
            if tokens.len() == max_tokens {
                break;
            }
            let next = Tensor::new(&[token], &self.device)?.unsqueeze(0)?;
            logits = model.forward(&next, None, None, offset)?;
            offset += 1;
        }
        model.clear_kv_cache();
        Ok(Read { tokens, confidence })
    }

    /// The image at `width`×`height` (bicubic, as the reference processor),
    /// scaled to [-1, 1], channels first: (1, 3, height, width).
    fn pixels(
        &self, image: &DecodedImage, width: u32, height: u32,
    ) -> Result<Tensor, InferenceError> {
        let rgb = RgbImage::from_raw(image.width, image.height, image.data.clone())
            .ok_or_else(|| InferenceError::Preprocess("image buffer has the wrong size".into()))?;
        let rgb = if (rgb.width(), rgb.height()) == (width, height) {
            rgb
        } else {
            image::imageops::resize(&rgb, width, height, FilterType::CatmullRom)
        };
        let plane = (width * height) as usize;
        let mut data = vec![0f32; 3 * plane];
        for (i, px) in rgb.pixels().enumerate() {
            for c in 0..3 {
                data[c * plane + i] = f32::from(px[c]) / 127.5 - 1.0;
            }
        }
        let t = Tensor::from_vec(data, (1, 3, height as usize, width as usize), &self.device)?;
        Ok(t.to_dtype(self.dtype)?)
    }
}

impl ImageToText for PaddleOcrVl {
    fn read(&self, images: &[&DecodedImage]) -> Result<Vec<String>, InferenceError> {
        self.read_cancellable(images, &CancelToken::new())
    }

    fn read_cancellable(
        &self, images: &[&DecodedImage], cancel: &CancelToken,
    ) -> Result<Vec<String>, InferenceError> {
        images
            .iter()
            .map(|img| self.read_image(img, cancel, &mut |_| {}))
            .collect()
    }

    fn warm_up(&self) -> Result<(), InferenceError> {
        let blank = DecodedImage {
            width: FACTOR,
            height: FACTOR,
            data: vec![255; (FACTOR * FACTOR * 3) as usize],
        };
        // Two tokens, whatever their confidence: the image pass and one step
        // after it.
        self.read_region(&blank, self.max_pixels, 2, 0.0).map(drop)
    }
}
