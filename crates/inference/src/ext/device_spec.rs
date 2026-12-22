use apollo_domain::model::DeviceSpec;
use candle_core::Device;

use crate::device::MacosVersion;
use crate::error::DeviceProblem;

pub(crate) trait DeviceSpecExt {
    /// Whether this build has the device's backend.
    fn in_build(self) -> bool;

    /// Opens exactly this device on a system that runs `macos`. Metal checks
    /// the macOS floor first; the ordinal is checked against the device count
    /// before the open, so that error says how many devices there are.
    fn open_backend(self, macos: Option<MacosVersion>) -> BackendOpen;
}

/// What opening one backend gave.
pub(crate) enum BackendOpen {
    Opened(Device),
    NotInBuild,
    // Only the Metal and CUDA backends can fail to open.
    #[cfg_attr(not(any(target_os = "macos", feature = "cuda")), expect(dead_code))]
    Failed(DeviceProblem),
}

impl DeviceSpecExt for DeviceSpec {
    fn in_build(self) -> bool {
        match self {
            DeviceSpec::Auto | DeviceSpec::Cpu => true,
            DeviceSpec::Metal(_) => cfg!(target_os = "macos"),
            DeviceSpec::Cuda(_) => cfg!(feature = "cuda"),
        }
    }

    fn open_backend(
        self,
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] macos: Option<MacosVersion>,
    ) -> BackendOpen {
        match self {
            DeviceSpec::Auto | DeviceSpec::Cpu => BackendOpen::Opened(Device::Cpu),
            #[cfg(target_os = "macos")]
            DeviceSpec::Metal(ordinal) => {
                let needed = MacosVersion::METAL_FLOOR;
                if let Some(running) = macos
                    && running < needed
                {
                    return BackendOpen::Failed(DeviceProblem::BelowMacosFloor { needed, running });
                }
                let count = candle_metal_kernels::metal::Device::all().len();
                open_counted(ordinal, Ok(count), Device::new_metal)
            }
            #[cfg(feature = "cuda")]
            DeviceSpec::Cuda(ordinal) => {
                let count = candle_core::cuda_backend::cudarc::driver::CudaContext::device_count()
                    .map(|count| usize::try_from(count).unwrap_or(0))
                    .map_err(|error| error.to_string());
                open_counted(ordinal, count, Device::new_cuda)
            }
            #[allow(unreachable_patterns)]
            _ => BackendOpen::NotInBuild,
        }
    }
}

#[cfg(any(target_os = "macos", feature = "cuda"))]
fn open_counted(
    ordinal: usize, count: Result<usize, String>, open: fn(usize) -> candle_core::Result<Device>,
) -> BackendOpen {
    match count {
        Err(reason) => BackendOpen::Failed(DeviceProblem::Open(reason)),
        Ok(count) if ordinal >= count => {
            BackendOpen::Failed(DeviceProblem::NoSuchOrdinal { count })
        }
        Ok(_) => match open(ordinal) {
            Ok(opened) => BackendOpen::Opened(opened),
            Err(error) => BackendOpen::Failed(DeviceProblem::Open(error.to_string())),
        },
    }
}
