use apollo_domain::model::{Architecture, DeviceSpec};
use candle_core::Device;

use super::{DeviceKind, MacosVersion};
use crate::error::{DeviceError, DeviceProblem, InferenceError};
use crate::ext::{BackendOpen, DeviceSpecExt};

/// One row of the device table: the devices a model kind may run on, and the
/// order `auto` tries them in. Every row's `auto` ends on the CPU.
#[derive(Debug, PartialEq, Eq)]
pub struct DeviceRule {
    name: &'static str,
    pub(super) auto_before_cpu: &'static [DeviceSpec],
    pub(super) allowed: &'static [DeviceKind],
    pub(super) takes_inherited: bool,
}

/// Where a model's device came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceOrigin {
    /// The model's own `[models.x].device`.
    Model,
    /// The inherited `[app].device`.
    App,
}

/// Image and text classifiers, and OCR.
static CLASSIFIER: DeviceRule = DeviceRule {
    name: "classifier",
    auto_before_cpu: &[DeviceSpec::Cuda(0), DeviceSpec::Metal(0)],
    allowed: &[DeviceKind::Cpu, DeviceKind::Metal, DeviceKind::Cuda],
    takes_inherited: true,
};

/// PDQ hashes on the CPU only, and ignores an inherited `[app].device`.
static PDQ: DeviceRule = DeviceRule {
    name: "pdq",
    auto_before_cpu: &[],
    allowed: &[DeviceKind::Cpu],
    takes_inherited: false,
};

impl DeviceRule {
    pub fn for_architecture(architecture: Architecture) -> &'static DeviceRule {
        match architecture {
            Architecture::Pdq => &PDQ,
            Architecture::Vit
            | Architecture::Siglip
            | Architecture::Bert
            | Architecture::Distilbert
            | Architecture::XlmRoberta
            | Architecture::Modernbert
            | Architecture::DebertaV2
            | Architecture::PaddleocrVl => &CLASSIFIER,
        }
    }

    pub(crate) fn name(&self) -> &'static str {
        self.name
    }

    /// Opens a fresh device for `model`, which each worker needs: a shared
    /// Metal or CUDA handle interleaves the work of its users. `auto` opens
    /// the first device of the row's order that opens. Any other device opens
    /// as named or is an error: nothing falls back to the CPU. Metal opens
    /// only at or above [`MacosVersion::METAL_FLOOR`]: below it `auto` skips
    /// Metal, and a named Metal device is an error.
    pub fn open(
        &'static self, model: &str, device: DeviceSpec, origin: DeviceOrigin,
    ) -> Result<Device, InferenceError> {
        self.open_on(model, device, origin, MacosVersion::current())
    }

    /// Checks the device `model` would run on before any model loads: its own
    /// `device` when set, else the inherited `app` one. The check is a test
    /// open with every rule of [`Self::open`]; the handle is dropped, since
    /// each worker opens its own.
    pub fn check(
        &'static self, model: &str, device: Option<DeviceSpec>, app: DeviceSpec,
    ) -> Result<(), InferenceError> {
        self.check_on(model, device, app, MacosVersion::current())
    }

    /// [`Self::check`] on a system that runs `macos`, or one whose floor
    /// isn't checked (`None`).
    pub(super) fn check_on(
        &'static self, model: &str, device: Option<DeviceSpec>, app: DeviceSpec,
        macos: Option<MacosVersion>,
    ) -> Result<(), InferenceError> {
        let (device, origin) = match device {
            Some(own) => (own, DeviceOrigin::Model),
            None => (app, DeviceOrigin::App),
        };
        self.open_on(model, device, origin, macos).map(drop)
    }

    /// [`Self::open`] on a system that runs `macos`, or one whose floor isn't
    /// checked (`None`).
    pub(super) fn open_on(
        &'static self, model: &str, device: DeviceSpec, origin: DeviceOrigin,
        macos: Option<MacosVersion>,
    ) -> Result<Device, InferenceError> {
        let device = match origin {
            DeviceOrigin::App if !self.takes_inherited => DeviceSpec::Auto,
            _ => device,
        };
        if device == DeviceSpec::Auto {
            return Ok(self.open_auto(model, macos));
        }
        let error = |problem| DeviceError::new(model, device, origin, problem, self);
        let kind = match device {
            DeviceSpec::Auto | DeviceSpec::Cpu => DeviceKind::Cpu,
            DeviceSpec::Metal(_) => DeviceKind::Metal,
            DeviceSpec::Cuda(_) => DeviceKind::Cuda,
        };
        if !self.allowed.contains(&kind) {
            return Err(error(DeviceProblem::Refused).into());
        }
        match device.open_backend(macos) {
            BackendOpen::Opened(opened) => Ok(opened),
            BackendOpen::NotInBuild => Err(error(DeviceProblem::NotInBuild).into()),
            BackendOpen::Failed(problem) => Err(error(problem).into()),
        }
    }

    fn open_auto(&self, model: &str, macos: Option<MacosVersion>) -> Device {
        // Off unless a test turns it on (F-004/R-36); absent without test-util.
        #[cfg(any(test, feature = "test-util"))]
        if crate::testing::AutoOnCpu::is_on() {
            return Device::Cpu;
        }
        for &candidate in self.auto_before_cpu {
            match candidate.open_backend(macos) {
                BackendOpen::Opened(opened) => return opened,
                // Metal below the floor counts as no Metal.
                BackendOpen::NotInBuild
                | BackendOpen::Failed(DeviceProblem::BelowMacosFloor { .. }) => {}
                BackendOpen::Failed(problem) => {
                    tracing::warn!(model, device = %candidate, ?problem, "auto skips a device that did not open");
                }
            }
        }
        Device::Cpu
    }

    /// The devices this row allows in this build, for an error's hint:
    /// `auto` when the row has more than the CPU, then the explicit forms.
    pub(crate) fn hint(&self) -> String {
        let mut forms = Vec::new();
        if !self.auto_before_cpu.is_empty() {
            forms.push("auto");
        }
        for kind in self.allowed {
            match kind {
                DeviceKind::Cpu => forms.push("cpu"),
                DeviceKind::Metal if DeviceSpec::Metal(0).in_build() => {
                    forms.extend(["metal", "metal:N"]);
                }
                DeviceKind::Cuda if DeviceSpec::Cuda(0).in_build() => {
                    forms.extend(["cuda", "cuda:N"]);
                }
                DeviceKind::Metal | DeviceKind::Cuda => {}
            }
        }
        match forms.split_last() {
            Some((last, [])) => (*last).to_string(),
            Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
            None => String::new(),
        }
    }
}

/// Opens `[app].device` for `model` with the classifier row. Until each
/// model runs on its own device, every worker opens its own handle of this
/// one. `auto` opens the first of CUDA, Metal and the CPU that opens; any
/// other device opens as named or is an error, and never falls back.
pub fn open_device(model: &str, device: DeviceSpec) -> Result<Device, InferenceError> {
    CLASSIFIER.open(model, device, DeviceOrigin::App)
}
