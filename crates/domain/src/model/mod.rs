//! What a model is and what it takes: its family, the kind of input, and the
//! decoded pixels it reads.

mod architecture;
mod decoded_image;
mod modality;

pub use architecture::{Architecture, ModelInput, OutputKind};
pub use decoded_image::DecodedImage;
pub use modality::Modality;
