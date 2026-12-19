//! Inference error type.

use std::fmt;

use apollo_domain::cancel::CancelToken;
use apollo_domain::model::DeviceSpec;

use crate::device::{DeviceOrigin, DeviceRule, MacosVersion};

#[derive(Debug, thiserror::Error)]
pub enum InferenceError {
    #[error("candle error: {0}")]
    Candle(#[from] candle_core::Error),

    #[error("hub download error: {0}")]
    Hub(String),

    #[error("model config error: {0}")]
    Config(String),

    #[error("preprocess error: {0}")]
    Preprocess(String),

    #[error("unsupported: {0}")]
    Unsupported(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// A configured device can't be used. A config error: the engine maps it
    /// to `EngineError::Config`.
    #[error(transparent)]
    Device(Box<DeviceError>),

    /// A file of a `path` model's folder changed since the config was
    /// applied, so the model's `sr1` and `mr1` no longer describe it.
    #[error(
        "model `{model}`: '{file}' {change} since the config was applied; reload the config to hash the folder again"
    )]
    FolderChanged {
        model: String,
        file: String,
        change: FolderChange,
    },

    /// The run's `CancelToken` fired; the loop stopped between steps.
    #[error("the run was cancelled")]
    Cancelled,
}

/// How a `path` model's folder file changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderChange {
    /// Its size or modified time differs.
    Modified,
    Added,
    Removed,
    /// It, or the folder, can no longer be read.
    Unreadable(String),
}

impl fmt::Display for FolderChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Modified => write!(f, "changed"),
            Self::Added => write!(f, "was added"),
            Self::Removed => write!(f, "was removed"),
            Self::Unreadable(why) => write!(f, "cannot be read ({why})"),
        }
    }
}

/// A model's configured device can't be used, and nothing falls back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceError {
    pub(crate) model: String,
    pub(crate) device: DeviceSpec,
    pub(crate) origin: DeviceOrigin,
    pub(crate) problem: DeviceProblem,
    pub(crate) rule: &'static DeviceRule,
}

/// Why a configured device can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceProblem {
    /// The backend isn't compiled into this build.
    NotInBuild,
    /// The ordinal is at or past the number of devices of its backend.
    NoSuchOrdinal { count: usize },
    /// The backend refused to open the device, or to count its devices.
    Open(String),
    /// The device table doesn't allow this device for the model's kind.
    Refused,
    /// Metal on a macOS older than the floor Apollo opens Metal on.
    BelowMacosFloor {
        needed: MacosVersion,
        running: MacosVersion,
    },
}

impl DeviceError {
    pub(crate) fn new(
        model: &str, device: DeviceSpec, origin: DeviceOrigin, problem: DeviceProblem,
        rule: &'static DeviceRule,
    ) -> Self {
        Self {
            model: model.to_string(),
            device,
            origin,
            problem,
            rule,
        }
    }

    pub fn problem(&self) -> &DeviceProblem {
        &self.problem
    }
}

impl InferenceError {
    /// `Cancelled` once `cancel` has fired.
    pub(crate) fn unless_cancelled(cancel: &CancelToken) -> Result<(), Self> {
        if cancel.is_cancelled() {
            Err(Self::Cancelled)
        } else {
            Ok(())
        }
    }
}

impl From<DeviceError> for InferenceError {
    fn from(error: DeviceError) -> Self {
        Self::Device(Box::new(error))
    }
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            model,
            device,
            origin,
            problem,
            rule,
        } = self;
        let key = match origin {
            DeviceOrigin::Model => format!("[models.{model}].device"),
            DeviceOrigin::App => "[app].device".to_string(),
        };
        write!(f, "model `{model}`: device `{device}` from `{key}` ")?;
        match problem {
            DeviceProblem::NotInBuild => write!(f, "is not in this build")?,
            DeviceProblem::NoSuchOrdinal { count } => {
                let backend = match device {
                    DeviceSpec::Cuda(_) => "CUDA",
                    _ => "Metal",
                };
                let noun = if *count == 1 { "device" } else { "devices" };
                write!(
                    f,
                    "does not exist: this machine has {count} {backend} {noun}"
                )?;
            }
            DeviceProblem::Open(reason) => write!(f, "did not open: {reason}")?,
            DeviceProblem::Refused => write!(f, "is not allowed for {} models", rule.name())?,
            DeviceProblem::BelowMacosFloor { needed, running } => write!(
                f,
                "needs macOS {needed} or later, and this Mac runs macOS {running}"
            )?,
        }
        write!(f, "; use {}", rule.hint())
    }
}

impl std::error::Error for DeviceError {}
