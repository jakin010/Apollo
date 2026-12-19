use std::fmt;
use std::fmt::Write as _;
#[cfg(target_os = "macos")]
use std::sync::OnceLock;

use candle_core::Device;

/// What computes a model's numbers on an opened device: the parts that move
/// scores in the last digits, and nothing that names this machine, its user
/// or the device's ordinal.
///
/// - CPU: `cpu-<arch>` and the speed flags in use, then `-macos<build>` when
///   candle runs its matmuls on Accelerate.
/// - Metal: `metal-<architecture>-macos<build>-msl<major>.<minor>[-fastmath]`,
///   with the language version and fast math the fork compiles its kernels
///   with.
/// - CUDA: `cuda-sm<major><minor>-<device name>-cublas<major>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeviceNumerics(String);

/// What a part reads as when the system doesn't say.
const UNKNOWN: &str = "unknown";

/// Whether the CPU thread count changes scores: no, as T0 found for every
/// family (F-004 spec §12). When it does, the CPU string carries
/// `+threads=<n>` after the speed flags.
const THREADS_CHANGE_SCORES: bool = false;

impl DeviceNumerics {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The Metal language version the fork compiles its kernels with, such
    /// as `4.0`; `None` for a device other than Metal.
    pub fn metal_language_version(&self) -> Option<&str> {
        let rest = self.0.strip_prefix("metal-")?;
        let (_, language) = rest.split_once("-msl")?;
        Some(language.split('-').next().unwrap_or(language))
    }

    /// macOS's build in the string, such as `25A354`: on Metal, and on the
    /// CPU when candle runs on Accelerate; `None` otherwise.
    pub fn macos_build(&self) -> Option<&str> {
        let (_, build) = self.0.rsplit_once("-macos")?;
        Some(build.split('-').next().unwrap_or(build))
    }

    /// `cpu-<arch>` and the speed features in use: those compiled in, where
    /// they apply at run time. The output fingerprint's CPU string.
    pub(crate) fn cpu_flags() -> String {
        let mut cpu = format!("cpu-{}", std::env::consts::ARCH);
        let avx512 = cfg!(feature = "avx512") && x86_has("avx512f");
        for (on, name) in [
            // The matmul kernels without FMA are other code (old x86 CPUs).
            (cfg!(target_arch = "x86_64") && !x86_has("fma"), "no-fma"),
            (cfg!(feature = "accelerate"), "accelerate"),
            // Its kernels are picked only on CPUs that have AVX-512.
            (avx512, "avx512"),
            // `CANDLE_FAST_GELU=0` (or `false`) turns it off, as candle reads it.
            (
                cfg!(feature = "fast-gelu")
                    && !std::env::var("CANDLE_FAST_GELU")
                        .is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false")),
                "fast-gelu",
            ),
        ] {
            if on {
                cpu.push('+');
                cpu.push_str(name);
            }
        }
        // Which matmuls the AVX-512 kernels take (the fork's switch).
        if avx512 && let Ok(factor) = std::env::var("GEMM_X86_V4_FACTOR") {
            // Writing to a String cannot fail.
            let _ = write!(cpu, "+v4-factor={}", factor.trim());
        }
        cpu
    }

    fn cpu() -> Self {
        let threads = THREADS_CHANGE_SCORES.then(candle_core::utils::get_num_threads);
        let accelerate = cfg!(all(target_os = "macos", feature = "accelerate"));
        let os_build = accelerate.then(|| os_build().unwrap_or(UNKNOWN));
        Self::from_cpu_parts(Self::cpu_flags(), threads, os_build)
    }

    fn from_cpu_parts(flags: String, threads: Option<usize>, os_build: Option<&str>) -> Self {
        let mut cpu = flags;
        if let Some(threads) = threads {
            let _ = write!(cpu, "+threads={threads}");
        }
        if let Some(build) = os_build {
            let _ = write!(cpu, "-macos{build}");
        }
        Self(cpu)
    }

    /// `language_version` as `MTLLanguageVersion` writes it, `(major << 16) +
    /// minor`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn from_metal_parts(
        architecture: &str, os_build: &str, language_version: usize, fast_math: bool,
    ) -> Self {
        let major = language_version >> 16;
        let minor = language_version & 0xffff;
        let fast_math = if fast_math { "-fastmath" } else { "" };
        Self(format!(
            "metal-{architecture}-macos{os_build}-msl{major}.{minor}{fast_math}"
        ))
    }

    /// The device name with every character but letters, digits, `.` and
    /// `-` written as `_`, so the string can name a folder.
    #[cfg_attr(not(feature = "cuda"), allow(dead_code))]
    fn from_cuda_parts(capability: (i32, i32), name: &str, cublas_major: i32) -> Self {
        let (major, minor) = capability;
        let name: String = name
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Self(format!("cuda-sm{major}{minor}-{name}-cublas{cublas_major}"))
    }

    #[cfg(target_os = "macos")]
    fn metal(device: &candle_core::MetalDevice) -> Self {
        Self::from_metal_parts(
            &device.device().architecture_name(),
            os_build().unwrap_or(UNKNOWN),
            candle_metal_kernels::METAL_LANGUAGE_VERSION.0,
            candle_metal_kernels::fast_math_enabled(),
        )
    }

    #[cfg(feature = "cuda")]
    fn cuda(device: &candle_core::CudaDevice) -> Self {
        use candle_core::cuda_backend::cudarc::cublas::sys;

        let stream = device.cuda_stream();
        let context = stream.context();
        let capability = context.compute_capability().unwrap_or((0, 0));
        let name = context.name().unwrap_or_else(|_| UNKNOWN.to_string());
        let mut cublas_major = 0;
        // SAFETY: `cublasGetProperty` only writes one `c_int` through the
        // pointer, which points at a live local.
        let status = unsafe {
            sys::cublasGetProperty(
                sys::libraryPropertyType::MAJOR_VERSION,
                &raw mut cublas_major,
            )
        };
        if status != sys::cublasStatus_t::CUBLAS_STATUS_SUCCESS {
            cublas_major = 0;
        }
        Self::from_cuda_parts(capability, &name, cublas_major)
    }
}

impl From<&Device> for DeviceNumerics {
    fn from(device: &Device) -> Self {
        match device {
            Device::Cpu => Self::cpu(),
            #[cfg(target_os = "macos")]
            Device::Metal(metal) => Self::metal(metal),
            // Without Metal compiled in, no Metal device opens.
            #[cfg(not(target_os = "macos"))]
            Device::Metal(_) => Self("metal".into()),
            #[cfg(feature = "cuda")]
            Device::Cuda(cuda) => Self::cuda(cuda),
            // Without the `cuda` feature, no CUDA device opens.
            #[cfg(not(feature = "cuda"))]
            Device::Cuda(_) => Self("cuda".into()),
        }
    }
}

impl fmt::Display for DeviceNumerics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// macOS's build (`kern.osversion`, such as `25A354`), read once. `None`
/// off macOS, or when the system doesn't say.
fn os_build() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        static BUILD: OnceLock<Option<String>> = OnceLock::new();
        BUILD
            .get_or_init(|| {
                super::macos_version::sysctl_text(c"kern.osversion")
                    .map(|build| build.trim().to_string())
                    .filter(|build| !build.is_empty())
            })
            .as_deref()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Whether this x86-64 CPU has `feature` (as the matmul kernels check):
/// `avx512f` or `fma`. False elsewhere.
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
    #[cfg(any(target_os = "macos", feature = "cuda"))]
    use crate::testing::TestDevice;

    /// Whether `numerics` holds only letters, digits and `._+=-`, so it can
    /// name a folder and carries no path.
    fn names_a_folder(numerics: &DeviceNumerics) -> bool {
        let text = numerics.as_str();
        !text.is_empty()
            && !text.starts_with('.')
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._+=-".contains(c))
    }

    #[test]
    fn the_cpu_string_is_the_fingerprint_s_flags_without_accelerate() {
        let numerics = DeviceNumerics::from(&Device::Cpu);
        if cfg!(all(target_os = "macos", feature = "accelerate")) {
            let build = numerics
                .as_str()
                .strip_prefix(&DeviceNumerics::cpu_flags())
                .and_then(|rest| rest.strip_prefix("-macos"));
            assert!(build.is_some_and(|b| !b.is_empty()), "{numerics}");
        } else {
            assert_eq!(numerics.as_str(), DeviceNumerics::cpu_flags());
        }
        assert!(
            numerics
                .as_str()
                .starts_with(&format!("cpu-{}", std::env::consts::ARCH)),
            "{numerics}"
        );
        assert!(names_a_folder(&numerics), "{numerics}");
    }

    #[test]
    fn the_cpu_string_carries_no_thread_count_as_t0_found() {
        let numerics = DeviceNumerics::from(&Device::Cpu);
        const { assert!(!THREADS_CHANGE_SCORES) };
        assert!(!numerics.as_str().contains("+threads="), "{numerics}");
    }

    #[test]
    fn the_cpu_parts_put_threads_after_the_flags_and_the_build_last() {
        let cases = [
            (None, None, "cpu-aarch64"),
            (Some(8), None, "cpu-aarch64+threads=8"),
            (None, Some("25A354"), "cpu-aarch64-macos25A354"),
            (Some(1), Some("25A354"), "cpu-aarch64+threads=1-macos25A354"),
        ];
        for (threads, build, want) in cases {
            let numerics = DeviceNumerics::from_cpu_parts("cpu-aarch64".into(), threads, build);
            assert_eq!(numerics.as_str(), want);
            assert!(names_a_folder(&numerics), "{numerics}");
        }
        let flags =
            DeviceNumerics::from_cpu_parts("cpu-x86_64+avx512+v4-factor=2".into(), Some(4), None);
        assert_eq!(flags.as_str(), "cpu-x86_64+avx512+v4-factor=2+threads=4");
    }

    #[test]
    fn the_metal_parts_name_architecture_build_language_and_fast_math() {
        let fast = DeviceNumerics::from_metal_parts("applegpu_g13s", "25A354", 4 << 16, true);
        assert_eq!(
            fast.as_str(),
            "metal-applegpu_g13s-macos25A354-msl4.0-fastmath"
        );
        let exact = DeviceNumerics::from_metal_parts("applegpu_g14d", "26A1", (3 << 16) | 2, false);
        assert_eq!(exact.as_str(), "metal-applegpu_g14d-macos26A1-msl3.2");
        assert!(names_a_folder(&fast) && names_a_folder(&exact));
    }

    #[test]
    fn the_language_version_and_build_read_back_from_their_strings() {
        let fast = DeviceNumerics::from_metal_parts("applegpu_g13s", "25A354", 4 << 16, true);
        assert_eq!(fast.metal_language_version(), Some("4.0"));
        assert_eq!(fast.macos_build(), Some("25A354"));
        let exact = DeviceNumerics::from_metal_parts("applegpu_g14d", "26A1", (3 << 16) | 2, false);
        assert_eq!(exact.metal_language_version(), Some("3.2"));
        assert_eq!(exact.macos_build(), Some("26A1"));
        let unknown = DeviceNumerics::from_metal_parts("applegpu_g13s", UNKNOWN, 4 << 16, false);
        assert_eq!(unknown.macos_build(), Some(UNKNOWN));

        let accelerate =
            DeviceNumerics::from_cpu_parts("cpu-aarch64+accelerate".into(), None, Some("25A354"));
        assert_eq!(accelerate.macos_build(), Some("25A354"));
        assert_eq!(accelerate.metal_language_version(), None);
        let plain = DeviceNumerics::from_cpu_parts("cpu-x86_64+avx512".into(), Some(4), None);
        assert_eq!(
            (plain.macos_build(), plain.metal_language_version()),
            (None, None)
        );
        let cuda = DeviceNumerics::from_cuda_parts((8, 9), "NVIDIA GeForce RTX 4090", 12);
        assert_eq!(
            (cuda.macos_build(), cuda.metal_language_version()),
            (None, None)
        );
    }

    #[test]
    fn the_cuda_parts_name_capability_device_and_cublas_major() {
        let numerics = DeviceNumerics::from_cuda_parts((8, 9), " NVIDIA GeForce RTX 4090 ", 12);
        assert_eq!(
            numerics.as_str(),
            "cuda-sm89-NVIDIA_GeForce_RTX_4090-cublas12"
        );
        let odd = DeviceNumerics::from_cuda_parts((9, 0), "H100/80GB (PCIe)", 13);
        assert_eq!(odd.as_str(), "cuda-sm90-H100_80GB__PCIe_-cublas13");
        assert!(names_a_folder(&numerics) && names_a_folder(&odd));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_metal_string_takes_language_and_fast_math_from_the_fork() {
        let Some(device) = TestDevice::Metal.open("the Metal numerics") else {
            return;
        };
        let numerics = DeviceNumerics::from(&device);
        let version = candle_metal_kernels::METAL_LANGUAGE_VERSION.0;
        let language = format!("-msl{}.{}", version >> 16, version & 0xffff);
        let text = numerics.as_str();
        let (before, after) = text
            .split_once(&language)
            .unwrap_or_else(|| panic!("{text}"));
        let fast_math = candle_metal_kernels::fast_math_enabled();
        assert_eq!(after, if fast_math { "-fastmath" } else { "" }, "{text}");
        let build = os_build().unwrap_or(UNKNOWN);
        assert!(before.starts_with("metal-") && before.ends_with(&format!("-macos{build}")));
        assert!(!before.contains("unknown"), "{text}");
        assert!(names_a_folder(&numerics), "{text}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn two_metal_handles_give_one_string_without_an_ordinal() {
        let Some(first) = TestDevice::Metal.open("two Metal handles") else {
            return;
        };
        let second = Device::new_metal(0).unwrap();
        assert_eq!(DeviceNumerics::from(&first), DeviceNumerics::from(&second));
        assert!(!DeviceNumerics::from(&first).as_str().contains(":0"));
    }

    #[cfg(feature = "cuda")]
    #[test]
    fn the_cuda_string_names_the_opened_device() {
        let Some(device) = TestDevice::Cuda.open("the CUDA numerics") else {
            return;
        };
        let numerics = DeviceNumerics::from(&device);
        let text = numerics.as_str();
        assert!(
            text.starts_with("cuda-sm") && !text.starts_with("cuda-sm00"),
            "{text}"
        );
        assert!(!text.ends_with("-cublas0"), "{text}");
        assert!(names_a_folder(&numerics), "{text}");
    }
}
