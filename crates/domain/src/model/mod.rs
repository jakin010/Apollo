//! What a model is and what it takes: its family, its name, the kind of input,
//! and the decoded pixels it reads.

mod architecture;
mod decoded_image;
mod modality;
mod model_name;

pub use architecture::{Architecture, ModelInput, OutputKind};
pub use decoded_image::DecodedImage;
pub use modality::Modality;
pub use model_name::{ModelName, ParseModelNameError};
