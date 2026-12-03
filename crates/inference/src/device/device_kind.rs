/// Which backend a device represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Cuda,
    Metal,
    Cpu,
}

impl std::fmt::Display for DeviceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DeviceKind::Cuda => "cuda",
            DeviceKind::Metal => "metal",
            DeviceKind::Cpu => "cpu",
        })
    }
}

impl From<&candle_core::Device> for DeviceKind {
    fn from(device: &candle_core::Device) -> Self {
        match device {
            candle_core::Device::Cpu => DeviceKind::Cpu,
            candle_core::Device::Cuda(_) => DeviceKind::Cuda,
            candle_core::Device::Metal(_) => DeviceKind::Metal,
        }
    }
}
