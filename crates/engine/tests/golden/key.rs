//! The key a fixture file is stored under: the F-004/R-26 `numerics` string
//! of the device a case ran on, [`DeviceNumerics`] of the opened device.

use std::fmt;

use apollo_inference::DeviceNumerics;
use candle_core::Device;

/// A `numerics` string, and the kind of device it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Numerics {
    Cpu(String),
    Metal(String),
}

impl Numerics {
    /// The key of the opened `device`.
    pub(crate) fn of(device: &Device) -> Self {
        let numerics = DeviceNumerics::from(device).to_string();
        if device.is_cpu() {
            Self::Cpu(numerics)
        } else {
            Self::Metal(numerics)
        }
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use apollo_inference::testing::{DeviceTestRules, TestDevice};

    use super::*;

    /// The folders of the committed fixtures.
    fn recorded() -> Vec<String> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_key_with_a_path_character_can_t_name_a_folder() {
        for bad in ["", ".", "cpu-x86_64+v4-factor=../x", "cpu x", "cpu/x"] {
            assert!(Numerics::Cpu(bad.into()).unusable().is_some(), "{bad:?}");
        }
        assert_eq!(
            Numerics::Metal("metal-applegpu_g13s-macos25A354-msl4.0-fastmath".into()).unusable(),
            None
        );
        assert_eq!(
            Numerics::Cpu("cpu-x86_64+avx512+v4-factor=2".into()).unusable(),
            None
        );
    }

    #[test]
    fn the_cpu_key_is_the_cpu_s_device_numerics() {
        let key = Numerics::of(&Device::Cpu);
        assert!(key.is_cpu());
        assert_eq!(key.as_str(), DeviceNumerics::from(&Device::Cpu).as_str());
        assert_eq!(key.unusable(), None);
    }

    /// The dev Mac's default build is the one whose CPU fixtures are
    /// `cpu-aarch64`; elsewhere the recorded folder may not exist yet.
    #[test]
    fn the_cpu_key_finds_its_recorded_folder_on_the_dev_mac() {
        let key = Numerics::of(&Device::Cpu);
        let default_mac_build = cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && !candle_core::utils::has_accelerate()
            && !cfg!(feature = "fast-gelu");
        if !default_mac_build {
            eprintln!("skipping: `{key}` is not the dev Mac's default CPU key");
            return;
        }
        assert_eq!(key.as_str(), "cpu-aarch64");
        assert!(recorded().iter().any(|folder| folder == key.as_str()));
    }

    /// The dev Mac is the machine whose GPU architecture and macOS build a
    /// recorded Metal folder names; there the whole key, language version
    /// and fast math included, is that folder's name.
    #[test]
    fn the_metal_key_finds_its_recorded_folder_on_the_dev_mac() {
        let Some(device) = TestDevice::Metal.open("the Metal key") else {
            return;
        };
        let key = Numerics::of(&device);
        assert!(!key.is_cpu());
        assert_eq!(key.unusable(), None);
        let (machine, _) = key.as_str().split_once("-msl").unwrap();
        let prefix = format!("{machine}-msl");
        let Some(folder) = recorded()
            .into_iter()
            .find(|folder| folder.starts_with(&prefix))
        else {
            assert!(
                !DeviceTestRules::from_env(TestDevice::Metal).required(),
                "no Metal fixtures recorded for `{machine}`, and APOLLO_TEST_REQUIRE_METAL is set"
            );
            eprintln!("skipping: no Metal fixtures recorded for `{machine}`");
            return;
        };
        assert_eq!(key.as_str(), folder);
    }
}
