//! Compute devices: the table of the devices each model kind may run on,
//! and opening them.
//!
//! * **CUDA** — compiled in only with `--features cuda` (Linux/Windows + NVIDIA
//!   toolkit).
//! * **Metal** — compiled in automatically on macOS, and opened only at or
//!   above the macOS floor.
//! * **CPU** — always available.
//!
//! `auto` opens the first of CUDA, Metal and the CPU that opens. Any other
//! device (`cpu`, `metal:N`, `cuda:N`) opens as named or is a config error:
//! nothing falls back to the CPU.
//!
//! IMPORTANT — a CUDA build is not portable. candle links the CUDA runtime at
//! load time (cudarc's `dynamic-linking` feature), so a `--features cuda`
//! binary carries hard `NEEDED` entries for
//! `libcuda`/`libcudart`/`libcublas`/`libcurand`/`libnvrtc`; if those are absent
//! the dynamic loader aborts the process *before* `main()` and none of this code
//! runs. To run where CUDA may be missing, ship the CPU-only build (compiled
//! without `--features cuda`) — it links nothing CUDA-related and starts
//! anywhere.

mod device_kind;
mod device_numerics;
mod device_rule;
mod macos_version;

#[cfg(test)]
mod tests;

pub use device_kind::DeviceKind;
pub use device_numerics::DeviceNumerics;
pub use device_rule::{DeviceOrigin, DeviceRule, open_device};
pub use macos_version::{MacosVersion, MacosVersionError};
