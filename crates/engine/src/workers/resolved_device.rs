use candle_core::Device;

use apollo_config::ModelConfig;
use apollo_domain::model::{Architecture, DeviceSpec};
use apollo_inference::{DeviceOrigin, DeviceRule};

use crate::error::EngineError;

/// The device a model's worker opens, and where the value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolvedDevice {
    pub(crate) spec: DeviceSpec,
    /// `None` when the device table picks it: a pdq model, which ignores an
    /// inherited `[app].device` and runs where its row's `auto` goes.
    pub(crate) origin: Option<DeviceOrigin>,
}

impl ResolvedDevice {
    /// `model`'s own `device` when set, else the inherited `app` one, which a
    /// pdq model ignores.
    pub(crate) fn new(
        label: &str, model: &ModelConfig, app: DeviceSpec,
    ) -> Result<Self, EngineError> {
        let own = model
            .device()
            .transpose()
            .map_err(|error| EngineError::Config(format!("model '{label}': {error}")))?;
        Ok(match own {
            Some(spec) => Self {
                spec,
                origin: Some(DeviceOrigin::Model),
            },
            // The table's pdq row takes no inherited device.
            None if model.architecture == Architecture::Pdq => Self {
                spec: DeviceSpec::Auto,
                origin: None,
            },
            None => Self {
                spec: app,
                origin: Some(DeviceOrigin::App),
            },
        })
    }

    /// A fresh handle of this device for `model`, by the table's row for
    /// `architecture`, with no fallback. An error names the model, the
    /// device and where it came from.
    pub(crate) fn open(
        self, model: &str, architecture: Architecture,
    ) -> Result<Device, EngineError> {
        // Only `auto` comes without an origin, and `auto` never fails.
        let origin = self.origin.unwrap_or(DeviceOrigin::App);
        DeviceRule::for_architecture(architecture)
            .open(model, self.spec, origin)
            .map_err(|error| EngineError::Config(error.to_string()))
    }
}
