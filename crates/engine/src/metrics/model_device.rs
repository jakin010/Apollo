use std::sync::{Mutex, PoisonError};

use candle_core::Device;

use apollo_domain::model::DeviceSpec;

use super::Writer;

/// The device a model's worker has open, which status and the model
/// metrics show, with `auto` resolved. The worker sets it as it opens its
/// device, and again when it opens a new one after a panic.
#[derive(Default)]
pub(crate) struct ModelDevice(Mutex<Option<Opened>>);

struct Opened {
    device: Device,
    spec: DeviceSpec,
}

impl ModelDevice {
    /// Records `device`, opened for the `configured` spec. `auto` becomes
    /// the kind it opened at ordinal 0, the only ordinal `auto` tries; a
    /// Metal device's own location is its registry id, not its ordinal.
    pub(crate) fn set(&self, configured: DeviceSpec, device: &Device) {
        let spec = match (configured, device) {
            (DeviceSpec::Auto, Device::Cpu) => DeviceSpec::Cpu,
            (DeviceSpec::Auto, Device::Metal(_)) => DeviceSpec::Metal(0),
            (DeviceSpec::Auto, Device::Cuda(_)) => DeviceSpec::Cuda(0),
            (explicit, _) => explicit,
        };
        *self.lock() = Some(Opened {
            device: device.clone(),
            spec,
        });
    }

    /// A handle of the open device, for reading its memory.
    pub(crate) fn device(&self) -> Option<Device> {
        self.lock().as_ref().map(|opened| opened.device.clone())
    }

    pub(crate) fn spec(&self) -> Option<DeviceSpec> {
        self.lock().as_ref().map(|opened| opened.spec)
    }

    /// The `apollo_model_device` sample of `model`: 1, labelled with the
    /// device, or nothing before the device is open.
    pub(crate) fn write_sample(&self, out: &mut Writer, model: &str) {
        if let Some(spec) = self.spec() {
            let device = spec.to_string();
            out.sample(
                "apollo_model_device",
                &[("model", model), ("device", &device)],
                1.0,
            );
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Opened>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
