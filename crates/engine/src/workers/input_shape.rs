use apollo_inference::LoadedModel;

/// What a loaded model takes as input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InputShape {
    /// Side of the square input of an image model (video frames are extracted
    /// at it); 0 for a text model.
    pub(crate) size: u32,
    /// Still images may be resized to `size` before they are sent, with
    /// `apollo_inference::DecodedImageExt::resized_to_input`, so the worker thread doesn't spend
    /// its time resizing while the GPU waits. False when the model needs the
    /// full image (`pdq`).
    pub(crate) resize_ahead: bool,
}

impl From<&LoadedModel> for InputShape {
    fn from(model: &LoadedModel) -> Self {
        match model {
            LoadedModel::Image(m) => InputShape {
                size: m.input_size(),
                resize_ahead: m.resizes_to_input(),
            },
            // Images are sized by the model itself (see
            // `ModelConfigExt::read_size`).
            LoadedModel::Text(_) | LoadedModel::ImageToText(_) => InputShape {
                size: 0,
                resize_ahead: false,
            },
        }
    }
}
