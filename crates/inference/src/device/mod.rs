//! Compute-device selection.
//!
//! At runtime this picks the best backend that actually initializes, in the
//! order CUDA → Metal → CPU, considering only backends compiled into the binary:
//!
//! * **CUDA** — compiled in only with `--features cuda` (Linux/Windows + NVIDIA
//!   toolkit). Selected at runtime only if a CUDA device initializes.
//! * **Metal** — compiled in automatically on macOS. Selected only if a Metal
//!   device initializes.
//! * **CPU** — always available, the final fallback.
//!
//! `[app].device` can pin one backend instead (`cpu`, `metal`, `cuda`), e.g. to
//! keep a GPU free or to measure CPU-only performance on a GPU machine.
//!
//! `select_device()` therefore drops to CPU whenever the preferred backend is
//! compiled in but cannot bring up a device — no GPU present, driver mismatch,
//! device busy. On macOS it runs regardless, since Metal ships with the OS.
//!
//! IMPORTANT — this fallback only covers a backend that is *present but
//! unusable*. It does NOT make a CUDA build portable. candle links the CUDA
//! runtime at load time (cudarc's `dynamic-linking` feature), so a
//! `--features cuda` binary carries hard `NEEDED` entries for
//! `libcuda`/`libcudart`/`libcublas`/`libcurand`/`libnvrtc`; if those are absent
//! the dynamic loader aborts the process *before* `main()` and none of this code
//! runs. To run where CUDA may be missing, ship the CPU-only build (compiled
//! without `--features cuda`) — it links nothing CUDA-related and starts
//! anywhere, selecting CPU here.

mod device_kind;
mod select;

pub use device_kind::DeviceKind;
pub use select::{open_device, select_device};
