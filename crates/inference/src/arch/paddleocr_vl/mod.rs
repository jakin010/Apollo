//! PaddleOCR-VL (`paddleocr_vl`): reads the text in an image, with candle's
//! `paddleocr_vl` model — a NaViT-style vision encoder that takes an image at
//! its own shape, and ERNIE-4.5-0.3B writing out the text.
//!
//! - **Size:** an image keeps its shape and is scaled so each side is a
//!   multiple of 28 (a 14-pixel patch, merged 2×2) and its pixels fall in the
//!   model's range, capped by the config's `max_pixels` ([`fit`]).
//! - **Bands:** the model is made to read text regions, not whole scenes:
//!   given a busy video frame it missed a clear caption, or made text up,
//!   that it read at once from a band holding it. So an image is read in
//!   three overlapping horizontal bands, each half its height and a quarter
//!   apart (any line under a quarter of the height lies whole in one), at the
//!   scale the whole image would be read at. Images that read under
//!   [`BAND_MIN_HEIGHT`](sizing::BAND_MIN_HEIGHT) pixels high are read whole, and so are images too
//!   small for half of them to keep that scale (a band is read at no fewer
//!   than the model's minimum pixels).
//! - **Prompt:** `User: <image>OCR:\nAssistant: `, as the model was trained.
//! - **Read:** greedy decoding until the end token or `max_tokens` (shared by
//!   an image's bands), one image at a time (the model's cache holds one
//!   sequence).
//! - **No text:** given an image without text, the model makes some up ("The
//!   quick brown fox…", "1", a note that the image holds no chart), unsure
//!   from its first token on. A read whose first token is less likely than
//!   `min_confidence` is dropped, and reading stops there.
//! - **Merging bands:** a line cut by a band's edge reads as a fragment or
//!   with garbled characters, which the model is unsure of. Copies of a line
//!   read in neighbouring bands are grouped ([`merge_lines`](line::merge_lines)), and each group
//!   gives one line: not a fragment of another copy, and of those the one
//!   whose least likely token is likelier.

mod align;
mod line;
mod paddle_ocr_vl;
mod sizing;
#[cfg(test)]
mod tests;

pub(crate) use paddle_ocr_vl::load;
pub(crate) use sizing::{fit, max_pixels};
