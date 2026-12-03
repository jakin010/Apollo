use apollo_domain::DecodedImage;
use apollo_media::DecodedImageExt;

/// The PDQ hash `hash` computes for the image `bytes`.
pub(crate) fn pdq_hex(bytes: &[u8]) -> String {
    let image = DecodedImage::decode(bytes, None).unwrap();
    apollo_inference::PdqHash::from_image(&image).0.to_string()
}

/// Bits between the list entry `hash` and the closest of the image
/// `bytes`'s 8 dihedral hashes, as a `pdq` model with `match_rotations`
/// measures it.
pub(crate) fn pdq_distance(bytes: &[u8], hash: &str) -> u32 {
    let image = DecodedImage::decode(bytes, None).unwrap();
    let entry: apollo_inference::PdqHash = hash.parse().unwrap();
    let (variants, _) = apollo_inference::PdqHash::dihedral(&image);
    variants.iter().map(|v| v.distance(&entry)).min().unwrap()
}
