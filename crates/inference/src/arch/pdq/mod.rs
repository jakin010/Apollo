//! PDQ perceptual hashing (Meta's 256-bit image hash) and a block-list
//! classifier built on it.
//!
//! The hash follows Meta's reference implementation (ThreatExchange
//! `pdq/cpp`) down to the order of float operations, and matches it bit for
//! bit (see the `hashes_match_metas_reference` test):
//! 0. **Resize:** an image larger than 512 px on a side becomes 512×512 by
//!    nearest neighbour, as Meta's file hasher does.
//! 1. **Luminance:** RGB to luminance (0.299 R + 0.587 G + 0.114 B).
//! 2. **Downsample:** two passes of a Jarosz box filter (window `⌈size / 128⌉`
//!    along each axis), then decimation to 64×64.
//! 3. **DCT:** a 16×16 DCT of the 64×64 buffer, without the DC row and column.
//! 4. **Bits:** one bit per coefficient, set when it is above the median.
//!
//! A quality score (0–100) measures how much detail the 64×64 image has; flat
//! images hash unreliably. Hashes are written as 64 hex digits, most
//! significant first, like other PDQ tools, so lists can be exchanged. Two
//! hashes of the same picture (re-encoded, resized, lightly edited) differ in
//! few bits; unrelated pictures differ in about half (128). The 8 dihedral
//! hashes (rotations and mirrors) come from the same DCT.
//!
//! As a model (`architecture = "pdq"`), it compares each image's hash with a
//! list of known hashes, each tagged with a category, and predicts the
//! categories with a hash within `max_distance` bits. With a `hash_list` file
//! it matches in the worker; with a list in the database (`hash_source =
//! "database"`) the worker only hashes, and the engine matches the hashes
//! against its copy of the list ([`HashIndex`], [`match_hashes`]), the same
//! copy for a whole task.

mod hash_index;
mod hashing;
mod list_entry;
mod pdq_classifier;
mod pdq_hash;
#[cfg(test)]
mod tests;

pub use hash_index::{EntryMatch, HashIndex, match_hashes};
pub use hashing::{pdq_dihedral_hashes, pdq_hash};
pub use list_entry::ListEntry;
pub use pdq_classifier::{DEFAULT_MAX_DISTANCE, DEFAULT_MIN_QUALITY};
pub(crate) use pdq_classifier::{category_labels, load};
pub use pdq_hash::PdqHash;
