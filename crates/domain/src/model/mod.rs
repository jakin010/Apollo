//! What a model is and what it takes: its family, its name, the kind of input,
//! the decoded pixels it reads, the device it runs on, and the catalog of
//! configured models.

mod architecture;
mod decoded_image;
mod device_spec;
mod modality;
mod model_catalog;
mod model_name;

#[cfg(test)]
mod tests;

pub use architecture::{Architecture, ModelInput, OutputKind, Scale};
pub use decoded_image::DecodedImage;
pub use device_spec::{DeviceSpec, ParseDeviceSpecError};
pub use modality::Modality;
pub use model_catalog::{CatalogModel, ModelCatalog, ModelLabels};
pub use model_name::{ModelName, ParseModelNameError};
