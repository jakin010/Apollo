//! Whether bf16 kernels run on a device (F-004/R-34, for M3): Metal has
//! them only from language version 3.1, and candle compiles its kernels at
//! the version the OS picks. A missing kernel is a finding, not a failure.

use std::panic::{AssertUnwindSafe, catch_unwind};

use candle_core::{DType, Device, Tensor};

use crate::key::MetalProbe;

/// What a small bf16 cast and matmul through candle did on a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bf16Probe {
    pub(crate) cast: Result<(), String>,
    pub(crate) matmul: Result<(), String>,
}

const INPUT: [[f32; 2]; 2] = [[0.0, 1.0], [2.0, 3.0]];
/// `INPUT` times itself; exact in bf16.
const SQUARED: [[f32; 2]; 2] = [[2.0, 3.0], [6.0, 11.0]];

impl Bf16Probe {
    pub(crate) fn run(device: &Device) -> Self {
        let checked = |name: &str,
                       op: &dyn Fn() -> candle_core::Result<Vec<Vec<f32>>>,
                       want: Vec<Vec<f32>>| {
            match catch_unwind(AssertUnwindSafe(op)) {
                Ok(Ok(got)) if got == want => Ok(()),
                Ok(Ok(got)) => Err(format!("the bf16 {name} gave {got:?}, not {want:?}")),
                Ok(Err(e)) => Err(e.to_string()),
                Err(panic) => Err(panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_string()))
                    .unwrap_or_else(|| "it panicked".to_string())),
            }
        };
        let input = || Tensor::new(&INPUT, device)?.to_dtype(DType::BF16);
        let rows = |rows: &[[f32; 2]]| rows.iter().map(|row| row.to_vec()).collect::<Vec<_>>();
        Self {
            cast: checked(
                "cast",
                &|| input()?.to_dtype(DType::F32)?.to_vec2::<f32>(),
                rows(&INPUT),
            ),
            matmul: checked(
                "matmul",
                &|| {
                    let x = input()?;
                    x.matmul(&x)?.to_dtype(DType::F32)?.to_vec2::<f32>()
                },
                rows(&SQUARED),
            ),
        }
    }

    pub(crate) fn summary(&self, metal: &MetalProbe) -> String {
        let shown = |result: &Result<(), String>| match result {
            Ok(()) => "runs".to_string(),
            Err(e) => format!("doesn't run ({})", e.lines().next().unwrap_or_default()),
        };
        format!(
            "metal on {}: the OS picks the language version {}; a bf16 cast {}, a bf16 matmul {}",
            metal.architecture,
            metal.language(),
            shown(&self.cast),
            shown(&self.matmul)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metal() -> MetalProbe {
        MetalProbe {
            architecture: "applegpu_g13s".into(),
            os_build: "25A354".into(),
            language_version: (3 << 16) | 1,
            fast_math_env: None,
        }
    }

    #[test]
    fn the_probe_runs_on_the_cpu() {
        let probe = Bf16Probe::run(&Device::Cpu);
        assert_eq!(probe.cast, Ok(()));
        assert_eq!(probe.matmul, Ok(()));
        assert_eq!(
            probe.summary(&metal()),
            "metal on applegpu_g13s: the OS picks the language version msl3.1; a bf16 cast runs, a bf16 matmul runs"
        );
    }

    #[test]
    fn a_missing_kernel_is_reported_by_its_first_line() {
        let probe = Bf16Probe {
            cast: Ok(()),
            matmul: Err("no function bgemm\nin the library".into()),
        };
        assert_eq!(
            probe.summary(&metal()),
            "metal on applegpu_g13s: the OS picks the language version msl3.1; a bf16 cast runs, a bf16 matmul doesn't run (no function bgemm)"
        );
    }
}
