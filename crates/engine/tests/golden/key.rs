//! The key a fixture file is stored under: the F-004/R-26 `numerics` string
//! of the device a case ran on, built from parts read on this machine.
//!
//! - CPU: `cpu-<arch>` and the speed flags, as `numerics` in
//!   `crates/inference/src/model/fingerprint.rs` gives them, `+threads=<n>`
//!   when the thread count changes scores (`threads.rs`), then
//!   `-macos<build>` when candle runs its matmuls on Accelerate.
//! - Metal: `metal-<architecture>-macos<build>-msl<major>.<minor>[-fastmath]`.

use std::fmt;
use std::process::Command;

/// A `numerics` string, and the kind of device it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Numerics {
    Cpu(String),
    Metal(String),
}

impl Numerics {
    /// The CPU key of `probe`.
    pub(crate) fn cpu(probe: &CpuProbe) -> Self {
        let mut key = format!("cpu-{}", probe.arch);
        let fast_gelu = probe.fast_gelu_built
            && !probe
                .fast_gelu_env
                .as_deref()
                .is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("false"));
        for (on, name) in [
            (probe.without_fma, "no-fma"),
            (probe.accelerate, "accelerate"),
            (probe.avx512, "avx512"),
            (fast_gelu, "fast-gelu"),
        ] {
            if on {
                key.push('+');
                key.push_str(name);
            }
        }
        if probe.avx512
            && let Some(factor) = &probe.v4_factor_env
        {
            key.push_str("+v4-factor=");
            key.push_str(factor.trim());
        }
        if let Some(threads) = probe.threads {
            key.push_str("+threads=");
            key.push_str(&threads.to_string());
        }
        if probe.accelerate
            && let Some(build) = &probe.os_build
        {
            key.push_str("-macos");
            key.push_str(build);
        }
        Self::Cpu(key)
    }

    /// The Metal key of `probe`.
    pub(crate) fn metal(probe: &MetalProbe) -> Self {
        // candle's `CANDLE_METAL_ENABLE_FAST_MATH`: on when unset, and when set
        // only to one of the words candle takes for true.
        let fast_math = probe
            .fast_math_env
            .as_deref()
            .is_none_or(|v| matches!(v, "true" | "t" | "yes" | "y" | "1"));
        Self::Metal(format!(
            "metal-{}-macos{}-{}{}",
            probe.architecture,
            probe.os_build,
            probe.language(),
            if fast_math { "-fastmath" } else { "" }
        ))
    }

    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Cpu(key) | Self::Metal(key) => key,
        }
    }

    pub(crate) fn is_cpu(&self) -> bool {
        matches!(self, Self::Cpu(_))
    }

    /// Why the key can't name a folder, if it can't: it holds only letters,
    /// digits and `._+=-`, and isn't empty.
    pub(crate) fn unusable(&self) -> Option<String> {
        let key = self.as_str();
        let usable = !key.is_empty()
            && !key.starts_with('.')
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._+=-".contains(c));
        (!usable).then(|| {
            format!("the numerics key `{key}` can't name a folder: use letters, digits and `._+=-`")
        })
    }
}

impl fmt::Display for Numerics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What the CPU key is made of.
#[derive(Debug, Clone, Default)]
pub(crate) struct CpuProbe {
    pub(crate) arch: String,
    /// An x86-64 CPU without FMA.
    pub(crate) without_fma: bool,
    /// candle built with Accelerate.
    pub(crate) accelerate: bool,
    /// The `avx512` feature built in, on a CPU that has AVX-512.
    pub(crate) avx512: bool,
    /// The `fast-gelu` feature built in.
    pub(crate) fast_gelu_built: bool,
    pub(crate) fast_gelu_env: Option<String>,
    pub(crate) v4_factor_env: Option<String>,
    /// `kern.osversion`, read only with Accelerate.
    pub(crate) os_build: Option<String>,
    /// The CPU thread count, set only for a run whose scores depend on it.
    pub(crate) threads: Option<usize>,
}

impl CpuProbe {
    /// This build and machine. `avx512` and `fast-gelu` are the engine's
    /// features, which forward to the inference crate's.
    pub(crate) fn current() -> Self {
        let accelerate = candle_core::utils::has_accelerate();
        Self {
            arch: std::env::consts::ARCH.to_string(),
            without_fma: cfg!(target_arch = "x86_64") && !x86_has("fma"),
            accelerate,
            avx512: cfg!(feature = "avx512") && x86_has("avx512f"),
            fast_gelu_built: cfg!(feature = "fast-gelu"),
            fast_gelu_env: std::env::var("CANDLE_FAST_GELU").ok(),
            v4_factor_env: std::env::var("GEMM_X86_V4_FACTOR").ok(),
            os_build: if accelerate { os_build() } else { None },
            threads: None,
        }
    }
}

/// What the Metal key is made of.
#[derive(Debug, Clone, Default)]
pub(crate) struct MetalProbe {
    /// The GPU architecture's name, such as `applegpu_g13s`.
    pub(crate) architecture: String,
    /// `kern.osversion`.
    pub(crate) os_build: String,
    /// The default Metal language version, as `MTLLanguageVersion`:
    /// `major << 16 | minor`.
    pub(crate) language_version: usize,
    pub(crate) fast_math_env: Option<String>,
}

impl MetalProbe {
    /// The system's default Metal device, or `None` when there is none.
    #[cfg(target_os = "macos")]
    pub(crate) fn current() -> Option<Self> {
        use objc2_metal::{MTLCompileOptions, MTLCreateSystemDefaultDevice, MTLDevice};

        let device = MTLCreateSystemDefaultDevice()?;
        Some(Self {
            architecture: device.architecture().name().to_string(),
            os_build: os_build()?,
            // What the OS picks when candle leaves the version unset.
            language_version: MTLCompileOptions::new().languageVersion().0,
            fast_math_env: std::env::var("CANDLE_METAL_ENABLE_FAST_MATH").ok(),
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn current() -> Option<Self> {
        None
    }

    /// The language version as the key writes it, such as `msl4.0`.
    pub(crate) fn language(&self) -> String {
        let major = self.language_version >> 16;
        let minor = self.language_version & 0xffff;
        format!("msl{major}.{minor}")
    }
}

/// macOS's build (`kern.osversion`, such as `25A354`), or `None` elsewhere.
fn os_build() -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let output = Command::new("sysctl")
        .args(["-n", "kern.osversion"])
        .output()
        .ok()?;
    let build = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (output.status.success() && !build.is_empty()).then_some(build)
}

/// Whether this x86-64 CPU has `feature` (`avx512f` or `fma`), as the
/// matmul kernels check. False elsewhere.
fn x86_has(feature: &str) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        match feature {
            "avx512f" => std::arch::is_x86_feature_detected!("avx512f"),
            "fma" => std::arch::is_x86_feature_detected!("fma"),
            _ => false,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = feature;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu(arch: &str) -> CpuProbe {
        CpuProbe {
            arch: arch.into(),
            ..CpuProbe::default()
        }
    }

    fn metal() -> MetalProbe {
        MetalProbe {
            architecture: "applegpu_g13s".into(),
            os_build: "25A354".into(),
            language_version: (3 << 16) | 2,
            fast_math_env: None,
        }
    }

    #[test]
    fn a_plain_cpu_build_is_cpu_and_its_architecture() {
        assert_eq!(Numerics::cpu(&cpu("aarch64")).as_str(), "cpu-aarch64");
        assert!(Numerics::cpu(&cpu("x86_64")).is_cpu());
    }

    #[test]
    fn the_cpu_flags_come_in_fingerprint_order() {
        let probe = CpuProbe {
            without_fma: true,
            avx512: true,
            fast_gelu_built: true,
            ..cpu("x86_64")
        };
        assert_eq!(
            Numerics::cpu(&probe).as_str(),
            "cpu-x86_64+no-fma+avx512+fast-gelu"
        );
    }

    #[test]
    fn fast_gelu_turned_off_by_its_variable_leaves_the_key() {
        for off in ["0", "false", "FALSE"] {
            let probe = CpuProbe {
                fast_gelu_built: true,
                fast_gelu_env: Some(off.into()),
                ..cpu("x86_64")
            };
            assert_eq!(Numerics::cpu(&probe).as_str(), "cpu-x86_64", "{off}");
        }
        let on = CpuProbe {
            fast_gelu_built: true,
            fast_gelu_env: Some("1".into()),
            ..cpu("x86_64")
        };
        assert_eq!(Numerics::cpu(&on).as_str(), "cpu-x86_64+fast-gelu");
        let not_built = CpuProbe {
            fast_gelu_env: Some("1".into()),
            ..cpu("x86_64")
        };
        assert_eq!(Numerics::cpu(&not_built).as_str(), "cpu-x86_64");
    }

    #[test]
    fn the_v4_factor_counts_only_with_avx512_and_is_trimmed() {
        let with = CpuProbe {
            avx512: true,
            v4_factor_env: Some(" 2 ".into()),
            ..cpu("x86_64")
        };
        assert_eq!(
            Numerics::cpu(&with).as_str(),
            "cpu-x86_64+avx512+v4-factor=2"
        );
        let without = CpuProbe {
            v4_factor_env: Some("2".into()),
            ..cpu("x86_64")
        };
        assert_eq!(Numerics::cpu(&without).as_str(), "cpu-x86_64");
    }

    #[test]
    fn accelerate_adds_the_os_build_and_nothing_else_does() {
        let accelerate = CpuProbe {
            accelerate: true,
            os_build: Some("25A354".into()),
            ..cpu("aarch64")
        };
        assert_eq!(
            Numerics::cpu(&accelerate).as_str(),
            "cpu-aarch64+accelerate-macos25A354"
        );
        let plain = CpuProbe {
            os_build: Some("25A354".into()),
            ..cpu("aarch64")
        };
        assert_eq!(Numerics::cpu(&plain).as_str(), "cpu-aarch64");
    }

    #[test]
    fn a_thread_count_goes_after_the_flags_and_before_the_os_build() {
        let plain = CpuProbe {
            threads: Some(1),
            ..cpu("x86_64")
        };
        assert_eq!(Numerics::cpu(&plain).as_str(), "cpu-x86_64+threads=1");
        let full = CpuProbe {
            avx512: true,
            v4_factor_env: Some("2".into()),
            threads: Some(8),
            ..cpu("x86_64")
        };
        assert_eq!(
            Numerics::cpu(&full).as_str(),
            "cpu-x86_64+avx512+v4-factor=2+threads=8"
        );
        let accelerate = CpuProbe {
            accelerate: true,
            os_build: Some("25A354".into()),
            threads: Some(10),
            ..cpu("aarch64")
        };
        let key = Numerics::cpu(&accelerate);
        assert_eq!(
            key.as_str(),
            "cpu-aarch64+accelerate+threads=10-macos25A354"
        );
        assert_eq!(key.unusable(), None);
    }

    #[test]
    fn the_language_version_is_major_dot_minor() {
        assert_eq!(metal().language(), "msl3.2");
        let four = MetalProbe {
            language_version: 4 << 16,
            ..metal()
        };
        assert_eq!(four.language(), "msl4.0");
    }

    #[test]
    fn the_metal_key_names_architecture_build_language_and_fast_math() {
        let key = Numerics::metal(&metal());
        assert_eq!(
            key.as_str(),
            "metal-applegpu_g13s-macos25A354-msl3.2-fastmath"
        );
        assert!(!key.is_cpu());
    }

    #[test]
    fn metal_fast_math_follows_candle_s_variable() {
        for (value, fast) in [
            ("1", true),
            ("true", true),
            ("y", true),
            ("0", false),
            ("false", false),
            ("TRUE", false),
            ("", false),
        ] {
            let probe = MetalProbe {
                fast_math_env: Some(value.into()),
                ..metal()
            };
            assert_eq!(
                Numerics::metal(&probe).as_str().ends_with("-fastmath"),
                fast,
                "{value:?}"
            );
        }
    }

    #[test]
    fn a_key_with_a_path_character_can_t_name_a_folder() {
        for bad in ["", ".", "cpu-x86_64+v4-factor=../x", "cpu x", "cpu/x"] {
            assert!(Numerics::Cpu(bad.into()).unusable().is_some(), "{bad:?}");
        }
        let fine = Numerics::metal(&metal());
        assert_eq!(fine.unusable(), None);
        assert_eq!(
            Numerics::Cpu("cpu-x86_64+avx512+v4-factor=2".into()).unusable(),
            None
        );
    }

    #[test]
    fn this_machine_s_cpu_key_matches_today_s_fingerprint_shape() {
        let key = Numerics::cpu(&CpuProbe::current());
        assert!(
            key.as_str()
                .starts_with(&format!("cpu-{}", std::env::consts::ARCH)),
            "{key}"
        );
        assert_eq!(
            key.as_str().contains("-macos"),
            candle_core::utils::has_accelerate(),
            "{key}"
        );
        assert_eq!(key.unusable(), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_s_metal_key_reads_a_build_and_a_language_version() {
        let Some(probe) = MetalProbe::current() else {
            eprintln!("skipping: no Metal device");
            return;
        };
        assert!(!probe.architecture.is_empty());
        assert!(!probe.os_build.is_empty());
        assert!(probe.language_version >> 16 >= 2, "{probe:?}");
        assert_eq!(Numerics::metal(&probe).unusable(), None);
    }
}
