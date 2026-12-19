//! Device tests (F-004/R-36), as the SurrealDB tests: a Metal or CUDA test
//! runs when its device opens and skips with a line when it doesn't.
//!
//! - `APOLLO_TEST_METAL=0` skips Metal tests, and the engine's test
//!   constructors then turn on [`AutoOnCpu`], so test configs resolve `auto`
//!   to the CPU.
//! - `APOLLO_TEST_REQUIRE_METAL=1` (`bin/check --metal`) turns a skipped
//!   Metal test into a failure; `APOLLO_TEST_REQUIRE_CUDA=1` does the same for
//!   CUDA tests.

use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

use apollo_domain::model::DeviceSpec;
use candle_core::Device;

use crate::device::open_device;

/// A device that some tests need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestDevice {
    Metal,
    Cuda,
}

impl TestDevice {
    /// Ordinal 0 of this device, for the test named `test`, opened with
    /// every rule of [`open_device`]. `None` when the test skips, after a
    /// line saying why; a panic instead under the device's require flag.
    pub fn open(self, test: &str) -> Option<Device> {
        match DeviceTestRules::from_env(self).verdict(|| self.try_open(test)) {
            DeviceVerdict::Run(device) => Some(device),
            DeviceVerdict::Skip(reason) => {
                // Not captured by the test harness, so every run shows it.
                let _ = writeln!(std::io::stderr().lock(), "skipping {test}: {reason}");
                None
            }
            DeviceVerdict::Fail(reason) => panic!("{test}: {reason}"),
        }
    }

    fn try_open(self, test: &str) -> Result<Device, String> {
        let device = open_device(test, self.spec()).map_err(|error| error.to_string())?;
        let opened = match self {
            Self::Metal => device.is_metal(),
            Self::Cuda => device.is_cuda(),
        };
        if opened {
            Ok(device)
        } else {
            Err(format!("`{}` opened {device:?}", self.spec()))
        }
    }

    fn spec(self) -> DeviceSpec {
        match self {
            Self::Metal => DeviceSpec::Metal(0),
            Self::Cuda => DeviceSpec::Cuda(0),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Metal => "Metal",
            Self::Cuda => "CUDA",
        }
    }

    fn require_variable(self) -> &'static str {
        match self {
            Self::Metal => "APOLLO_TEST_REQUIRE_METAL",
            Self::Cuda => "APOLLO_TEST_REQUIRE_CUDA",
        }
    }
}

/// What a test on a device does.
#[derive(Debug)]
pub enum DeviceVerdict {
    Run(Device),
    /// The test skips, and why.
    Skip(String),
    /// The test fails, and why.
    Fail(String),
}

/// The switches of one device's tests, read from the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceTestRules {
    device: TestDevice,
    /// `APOLLO_TEST_METAL=0`: Metal tests skip. Always false for CUDA.
    off: bool,
    /// `APOLLO_TEST_REQUIRE_METAL` or `APOLLO_TEST_REQUIRE_CUDA`.
    required: bool,
}

impl DeviceTestRules {
    pub fn from_env(device: TestDevice) -> Self {
        Self::from_vars(device, |name| std::env::var(name).ok())
    }

    /// The rules from `var`. A require flag is on when set to anything but
    /// empty, `0` or `false`; `APOLLO_TEST_METAL` turns Metal off when `0` or
    /// `false`.
    pub fn from_vars(device: TestDevice, var: impl Fn(&str) -> Option<String>) -> Self {
        let off_value = |value: &str| {
            let value = value.trim();
            value == "0" || value.eq_ignore_ascii_case("false")
        };
        Self {
            device,
            off: device == TestDevice::Metal
                && var("APOLLO_TEST_METAL").is_some_and(|value| off_value(&value)),
            required: var(device.require_variable())
                .is_some_and(|value| !value.trim().is_empty() && !off_value(&value)),
        }
    }

    /// Whether a skip, or a missing fixture of this device, fails.
    pub fn required(&self) -> bool {
        self.required
    }

    /// Whether this device's tests are turned off.
    pub fn off(&self) -> bool {
        self.off
    }

    /// What the test does when `open` gives its device, or why none opens.
    /// `open` isn't called when the device's tests are off.
    pub fn verdict(&self, open: impl FnOnce() -> Result<Device, String>) -> DeviceVerdict {
        let name = self.device.name();
        let require = self.device.require_variable();
        if self.off {
            return if self.required {
                DeviceVerdict::Fail(format!(
                    "{require} is set, but APOLLO_TEST_METAL=0 turns {name} tests off"
                ))
            } else {
                DeviceVerdict::Skip(format!("APOLLO_TEST_METAL=0 turns {name} tests off"))
            };
        }
        match open() {
            Ok(device) => DeviceVerdict::Run(device),
            Err(reason) if self.required => DeviceVerdict::Fail(format!(
                "no {name} device opens, and {require} is set: {reason}"
            )),
            Err(reason) => DeviceVerdict::Skip(format!("no {name} device opens: {reason}")),
        }
    }
}

static AUTO_ON_CPU: AtomicBool = AtomicBool::new(false);

/// The test override of the device table: once on, every `auto` device in
/// this process opens the CPU, as test configs need under
/// `APOLLO_TEST_METAL=0`. Named devices open as before. It exists only with
/// `test-util`, is off until a test turns it on, and never turns off.
#[derive(Debug)]
pub struct AutoOnCpu;

impl AutoOnCpu {
    pub fn turn_on() {
        AUTO_ON_CPU.store(true, Ordering::SeqCst);
    }

    /// Turns the override on when `APOLLO_TEST_METAL=0`; says whether it is
    /// on.
    pub fn turn_on_when_metal_is_off() -> bool {
        if DeviceTestRules::from_env(TestDevice::Metal).off() {
            Self::turn_on();
        }
        Self::is_on()
    }

    pub fn is_on() -> bool {
        AUTO_ON_CPU.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::process::Command;

    use super::*;
    use crate::{DeviceOrigin, DeviceRule};
    use apollo_domain::model::Architecture;

    fn rules(device: TestDevice, set: &[(&str, &str)]) -> DeviceTestRules {
        DeviceTestRules::from_vars(device, |name| {
            set.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_string())
        })
    }

    #[test]
    fn the_rules_read_the_require_flags_and_metal_off() {
        fn metal(set: &[(&str, &str)]) -> DeviceTestRules {
            rules(TestDevice::Metal, set)
        }
        fn cuda(set: &[(&str, &str)]) -> DeviceTestRules {
            rules(TestDevice::Cuda, set)
        }
        for device in [metal(&[]), cuda(&[])] {
            assert!(!device.off() && !device.required(), "{device:?}");
        }
        for value in ["1", "true", "yes"] {
            assert!(metal(&[("APOLLO_TEST_REQUIRE_METAL", value)]).required());
            assert!(cuda(&[("APOLLO_TEST_REQUIRE_CUDA", value)]).required());
        }
        for value in ["", " ", "0", "false", "FALSE"] {
            assert!(!metal(&[("APOLLO_TEST_REQUIRE_METAL", value)]).required());
            assert!(!cuda(&[("APOLLO_TEST_REQUIRE_CUDA", value)]).required());
        }
        assert!(!metal(&[("APOLLO_TEST_REQUIRE_CUDA", "1")]).required());
        assert!(!cuda(&[("APOLLO_TEST_REQUIRE_METAL", "1")]).required());
        for value in ["0", " 0 ", "false", "False"] {
            assert!(metal(&[("APOLLO_TEST_METAL", value)]).off(), "{value:?}");
            assert!(!cuda(&[("APOLLO_TEST_METAL", value)]).off(), "{value:?}");
        }
        for value in ["", "1", "true", "no"] {
            assert!(!metal(&[("APOLLO_TEST_METAL", value)]).off(), "{value:?}");
        }
    }

    fn verdict(rules: DeviceTestRules, open: Result<Device, String>) -> (DeviceVerdict, bool) {
        let called = Cell::new(false);
        let verdict = rules.verdict(|| {
            called.set(true);
            open
        });
        (verdict, called.get())
    }

    #[test]
    fn a_device_that_opens_runs_and_one_that_doesnt_skips_unless_required() {
        for (device, require) in [
            (TestDevice::Metal, "APOLLO_TEST_REQUIRE_METAL"),
            (TestDevice::Cuda, "APOLLO_TEST_REQUIRE_CUDA"),
        ] {
            let name = device.name();
            for set in [&[][..], &[(require, "1")][..]] {
                let (outcome, _) = verdict(rules(device, set), Ok(Device::Cpu));
                assert!(
                    matches!(outcome, DeviceVerdict::Run(Device::Cpu)),
                    "{outcome:?}"
                );
            }
            let (outcome, _) = verdict(rules(device, &[]), Err("gone".into()));
            let DeviceVerdict::Skip(reason) = outcome else {
                panic!("{outcome:?}");
            };
            assert_eq!(reason, format!("no {name} device opens: gone"));
            let (outcome, _) = verdict(rules(device, &[(require, "1")]), Err("gone".into()));
            let DeviceVerdict::Fail(reason) = outcome else {
                panic!("{outcome:?}");
            };
            assert_eq!(
                reason,
                format!("no {name} device opens, and {require} is set: gone")
            );
        }
    }

    #[test]
    fn metal_off_skips_without_opening_and_fails_when_metal_is_required() {
        let (outcome, called) = verdict(
            rules(TestDevice::Metal, &[("APOLLO_TEST_METAL", "0")]),
            Ok(Device::Cpu),
        );
        let DeviceVerdict::Skip(reason) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(reason, "APOLLO_TEST_METAL=0 turns Metal tests off");
        assert!(!called);
        let (outcome, called) = verdict(
            rules(
                TestDevice::Metal,
                &[
                    ("APOLLO_TEST_METAL", "0"),
                    ("APOLLO_TEST_REQUIRE_METAL", "1"),
                ],
            ),
            Ok(Device::Cpu),
        );
        let DeviceVerdict::Fail(reason) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(
            reason,
            "APOLLO_TEST_REQUIRE_METAL is set, but APOLLO_TEST_METAL=0 turns Metal tests off"
        );
        assert!(!called);
        let (outcome, called) = verdict(
            rules(TestDevice::Cuda, &[("APOLLO_TEST_METAL", "0")]),
            Ok(Device::Cpu),
        );
        assert!(matches!(outcome, DeviceVerdict::Run(_)), "{outcome:?}");
        assert!(called);
    }

    /// Fails here under a require flag when the device doesn't open, also in
    /// a build without the backend, where no other test of it exists.
    #[test]
    fn a_device_opens_as_itself_or_skips_unless_required() {
        if let Some(device) = TestDevice::Metal.open("the Metal open test") {
            assert!(device.is_metal(), "{device:?}");
        }
        if let Some(device) = TestDevice::Cuda.open("the CUDA open test") {
            assert!(device.is_cuda(), "{device:?}");
        }
    }

    const CHILD: &str = "APOLLO_TEST_AUTO_ON_CPU_CHILD";

    /// The override is process-wide, so each case runs in a child run of
    /// this test binary and never changes `auto` for the other tests.
    #[test]
    fn the_override_turns_auto_to_the_cpu_and_only_when_asked() {
        if let Some(case) = std::env::var_os(CHILD) {
            return auto_on_cpu_case(case.to_str().unwrap());
        }
        let exe = std::env::current_exe().unwrap();
        for (case, metal) in [
            ("explicit", None),
            ("metal-off", Some("0")),
            ("metal-on", Some("1")),
            ("metal-unset", None),
        ] {
            let mut child = Command::new(&exe);
            child
                .args([
                    "testing::device::tests::the_override_turns_auto_to_the_cpu_and_only_when_asked",
                    "--exact",
                    "--test-threads=1",
                ])
                .env(CHILD, case)
                .env_remove("APOLLO_TEST_REQUIRE_METAL");
            match metal {
                Some(value) => child.env("APOLLO_TEST_METAL", value),
                None => child.env_remove("APOLLO_TEST_METAL"),
            };
            let output = child.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "case {case}: {stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn auto_on_cpu_case(case: &str) {
        assert!(
            !AutoOnCpu::is_on(),
            "a fresh process starts without the override"
        );
        let on = match case {
            "explicit" => {
                AutoOnCpu::turn_on();
                true
            }
            "metal-off" => AutoOnCpu::turn_on_when_metal_is_off(),
            "metal-on" | "metal-unset" => {
                assert!(!AutoOnCpu::turn_on_when_metal_is_off());
                false
            }
            other => panic!("unknown case {other}"),
        };
        assert_eq!(AutoOnCpu::is_on(), on, "{case}");
        let rule = DeviceRule::for_architecture(Architecture::Vit);
        for origin in [DeviceOrigin::Model, DeviceOrigin::App] {
            let device = rule.open("nsfw", DeviceSpec::Auto, origin).unwrap();
            if on {
                assert!(device.is_cpu(), "{case} {origin:?}: {device:?}");
            }
        }
        rule.check("nsfw", None, DeviceSpec::Auto).unwrap();
        let device = open_device("nsfw", DeviceSpec::Auto).unwrap();
        if on {
            assert!(device.is_cpu(), "{case}: {device:?}");
            // A named device still opens as named.
            #[cfg(target_os = "macos")]
            if let Ok(metal) = open_device("nsfw", DeviceSpec::Metal(0)) {
                assert!(metal.is_metal(), "{metal:?}");
            }
        }
    }
}
