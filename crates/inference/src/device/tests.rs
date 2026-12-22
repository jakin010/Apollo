use apollo_domain::model::{Architecture, DeviceSpec};
use candle_core::Device;

use super::{DeviceKind, DeviceOrigin, DeviceRule, MacosVersion, open_device};
use crate::error::{DeviceError, DeviceProblem, InferenceError};
#[cfg(any(target_os = "macos", feature = "cuda"))]
use crate::testing::TestDevice;

const CLASSIFIERS: [Architecture; 8] = [
    Architecture::Vit,
    Architecture::Siglip,
    Architecture::Bert,
    Architecture::Distilbert,
    Architecture::XlmRoberta,
    Architecture::Modernbert,
    Architecture::DebertaV2,
    Architecture::PaddleocrVl,
];

fn classifier() -> &'static DeviceRule {
    DeviceRule::for_architecture(Architecture::Vit)
}

fn pdq() -> &'static DeviceRule {
    DeviceRule::for_architecture(Architecture::Pdq)
}

fn device_error(result: Result<Device, InferenceError>) -> DeviceError {
    match result {
        Err(InferenceError::Device(error)) => *error,
        Err(other) => panic!("expected a device error, got {other}"),
        Ok(device) => panic!("expected a device error, got {device:?}"),
    }
}

#[cfg(target_os = "macos")]
fn metal_count() -> usize {
    candle_metal_kernels::metal::Device::all().len()
}

/// The first device the classifier row's `auto` can open on this host when
/// it runs `macos`: below the floor that skips Metal.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn first_usable_classifier_device(macos: Option<MacosVersion>) -> DeviceKind {
    #[cfg(feature = "cuda")]
    if Device::new_cuda(0).is_ok() {
        return DeviceKind::Cuda;
    }
    #[cfg(target_os = "macos")]
    if macos.is_none_or(|running| running >= MacosVersion::METAL_FLOOR)
        && metal_count() > 0
        && Device::new_metal(0).is_ok()
    {
        return DeviceKind::Metal;
    }
    DeviceKind::Cpu
}

#[test]
fn every_architecture_but_pdq_takes_the_classifier_row() {
    for architecture in CLASSIFIERS {
        let rule = DeviceRule::for_architecture(architecture);
        assert_eq!(rule.name(), "classifier", "{architecture:?}");
        assert!(std::ptr::eq(rule, classifier()), "{architecture:?}");
    }
    assert_eq!(pdq().name(), "pdq");
    assert!(!std::ptr::eq(pdq(), classifier()));
}

#[test]
fn the_classifier_row_tries_cuda_then_metal_then_the_cpu() {
    let rule = classifier();
    assert_eq!(
        rule.auto_before_cpu,
        [DeviceSpec::Cuda(0), DeviceSpec::Metal(0)]
    );
    assert_eq!(
        rule.allowed,
        [DeviceKind::Cpu, DeviceKind::Metal, DeviceKind::Cuda]
    );
    assert!(rule.takes_inherited);
}

#[test]
fn the_pdq_row_allows_only_the_cpu() {
    let rule = pdq();
    assert!(rule.auto_before_cpu.is_empty());
    assert_eq!(rule.allowed, [DeviceKind::Cpu]);
    assert!(!rule.takes_inherited);
}

#[test]
fn auto_opens_the_first_usable_device_of_the_classifier_row() {
    for origin in [DeviceOrigin::Model, DeviceOrigin::App] {
        let device = classifier().open("nsfw", DeviceSpec::Auto, origin).unwrap();
        assert_eq!(
            DeviceKind::from(&device),
            first_usable_classifier_device(MacosVersion::current()),
            "{origin:?}"
        );
    }
}

#[test]
fn an_explicit_or_inherited_cpu_opens_the_cpu() {
    for origin in [DeviceOrigin::Model, DeviceOrigin::App] {
        let device = classifier().open("nsfw", DeviceSpec::Cpu, origin).unwrap();
        assert!(device.is_cpu(), "{origin:?}");
    }
}

#[test]
fn an_inherited_device_on_pdq_is_ignored_and_resolves_to_the_cpu() {
    for device in [
        DeviceSpec::Auto,
        DeviceSpec::Cpu,
        DeviceSpec::Metal(0),
        DeviceSpec::Metal(7),
        DeviceSpec::Cuda(0),
        DeviceSpec::Cuda(3),
    ] {
        let opened = pdq().open("blocklist", device, DeviceOrigin::App).unwrap();
        assert!(opened.is_cpu(), "{device}");
    }
}

#[test]
fn pdq_opens_the_cpu_for_its_own_cpu_or_auto() {
    for device in [DeviceSpec::Auto, DeviceSpec::Cpu] {
        let opened = pdq()
            .open("blocklist", device, DeviceOrigin::Model)
            .unwrap();
        assert!(opened.is_cpu(), "{device}");
    }
}

#[test]
fn the_table_refuses_a_gpu_for_pdq_and_the_hint_names_only_the_cpu() {
    for device in [DeviceSpec::Metal(0), DeviceSpec::Cuda(1)] {
        let error = device_error(pdq().open("blocklist", device, DeviceOrigin::Model));
        assert_eq!(error.problem(), &DeviceProblem::Refused);
        assert_eq!(
            error.to_string(),
            format!(
                "model `blocklist`: device `{device}` from `[models.blocklist].device` \
                 is not allowed for pdq models; use cpu"
            )
        );
    }
}

#[cfg(not(feature = "cuda"))]
#[test]
fn cuda_without_cuda_in_the_build_is_an_error_naming_model_device_and_origin() {
    for (device, origin, key) in [
        (
            DeviceSpec::Cuda(0),
            DeviceOrigin::Model,
            "[models.nsfw].device",
        ),
        (DeviceSpec::Cuda(2), DeviceOrigin::App, "[app].device"),
    ] {
        let error = device_error(classifier().open("nsfw", device, origin));
        assert_eq!(error.problem(), &DeviceProblem::NotInBuild);
        let message = error.to_string();
        assert!(
            message.starts_with(&format!(
                "model `nsfw`: device `{device}` from `{key}` is not in this build; use "
            )),
            "{message}"
        );
        assert!(!message.contains("cuda or"), "{message}");
        assert!(!message.ends_with("cuda:N"), "{message}");
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn metal_off_macos_is_not_in_this_build() {
    let error = device_error(classifier().open("nsfw", DeviceSpec::Metal(0), DeviceOrigin::App));
    assert_eq!(error.problem(), &DeviceProblem::NotInBuild);
    assert!(!error.to_string().contains("metal:N"), "{error}");
}

#[test]
fn the_classifier_hint_lists_only_the_backends_in_this_build() {
    let expected = match (cfg!(target_os = "macos"), cfg!(feature = "cuda")) {
        (true, true) => "auto, cpu, metal, metal:N, cuda or cuda:N",
        (true, false) => "auto, cpu, metal or metal:N",
        (false, true) => "auto, cpu, cuda or cuda:N",
        (false, false) => "auto or cpu",
    };
    assert_eq!(classifier().hint(), expected);
    assert_eq!(pdq().hint(), "cpu");
}

#[cfg(target_os = "macos")]
#[test]
fn metal_at_or_past_the_device_count_is_an_error_and_never_panics() {
    let count = metal_count();
    for ordinal in [count, count + 1, count + 3] {
        for (origin, key) in [
            (DeviceOrigin::Model, "[models.nsfw].device"),
            (DeviceOrigin::App, "[app].device"),
        ] {
            let device = DeviceSpec::Metal(ordinal);
            // At the floor, so a host below it still counts its devices.
            let floor = Some(MacosVersion::METAL_FLOOR);
            let error = device_error(classifier().open_on("nsfw", device, origin, floor));
            assert_eq!(error.problem(), &DeviceProblem::NoSuchOrdinal { count });
            let noun = if count == 1 { "device" } else { "devices" };
            assert_eq!(
                error.to_string(),
                format!(
                    "model `nsfw`: device `{device}` from `{key}` does not exist: \
                     this machine has {count} Metal {noun}; use {}",
                    classifier().hint()
                )
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn explicit_metal_opens_metal_when_the_mac_has_it() {
    if TestDevice::Metal.open("explicit Metal").is_none() {
        return;
    }
    for origin in [DeviceOrigin::Model, DeviceOrigin::App] {
        let device = classifier()
            .open("nsfw", DeviceSpec::Metal(0), origin)
            .unwrap();
        assert!(device.is_metal(), "{origin:?}");
    }
}

#[cfg(feature = "cuda")]
#[test]
fn cuda_past_the_device_count_is_an_error_and_never_panics() {
    if TestDevice::Cuda.open("CUDA past the count").is_none() {
        return;
    }
    let count = candle_core::cuda_backend::cudarc::driver::CudaContext::device_count().unwrap();
    let count = usize::try_from(count).unwrap();
    let device = DeviceSpec::Cuda(count);
    let error = device_error(classifier().open("nsfw", device, DeviceOrigin::Model));
    assert_eq!(error.problem(), &DeviceProblem::NoSuchOrdinal { count });
    assert!(error.to_string().contains("CUDA"), "{error}");
}

#[cfg(feature = "cuda")]
#[test]
fn explicit_cuda_opens_cuda_when_the_host_has_it() {
    if TestDevice::Cuda.open("explicit CUDA").is_none() {
        return;
    }
    let device = classifier()
        .open("nsfw", DeviceSpec::Cuda(0), DeviceOrigin::Model)
        .unwrap();
    assert!(device.is_cuda());
}

/// No host can be made to fail an open on demand, so the message is checked
/// on a built error.
#[test]
fn an_open_error_names_model_device_origin_and_the_reason() {
    let error = DeviceError::new(
        "nsfw",
        DeviceSpec::Metal(0),
        DeviceOrigin::App,
        DeviceProblem::Open("no command queue".to_string()),
        classifier(),
    );
    assert_eq!(
        error.to_string(),
        format!(
            "model `nsfw`: device `metal` from `[app].device` did not open: \
             no command queue; use {}",
            classifier().hint()
        )
    );
    let error = InferenceError::from(error);
    assert!(matches!(error, InferenceError::Device(_)));
}

#[test]
fn a_device_error_with_one_device_or_many_reads_right() {
    let error = |count| {
        DeviceError::new(
            "ocr",
            DeviceSpec::Cuda(4),
            DeviceOrigin::Model,
            DeviceProblem::NoSuchOrdinal { count },
            classifier(),
        )
        .to_string()
    };
    assert!(error(1).contains("does not exist: this machine has 1 CUDA device;"));
    assert!(error(0).contains("this machine has 0 CUDA devices;"));
    assert!(error(2).contains("this machine has 2 CUDA devices;"));
    assert!(error(1).contains("from `[models.ocr].device`"));
}

#[test]
fn a_below_the_floor_error_names_model_device_origin_and_the_needed_macos() {
    let error = DeviceError::new(
        "nsfw",
        DeviceSpec::Metal(1),
        DeviceOrigin::Model,
        DeviceProblem::BelowMacosFloor {
            needed: MacosVersion::new(26, 0, 0),
            running: MacosVersion::new(15, 4, 1),
        },
        classifier(),
    );
    assert_eq!(
        error.to_string(),
        format!(
            "model `nsfw`: device `metal:1` from `[models.nsfw].device` needs macOS 26 \
             or later, and this Mac runs macOS 15.4.1; use {}",
            classifier().hint()
        )
    );
}

/// macOS releases below the pinned floor (macOS 26).
#[cfg(target_os = "macos")]
fn below_the_floor() -> Vec<MacosVersion> {
    ["11", "15", "15.7.1", "25.9.9"]
        .into_iter()
        .map(|text| text.parse().unwrap())
        .filter(|version| *version < MacosVersion::METAL_FLOOR)
        .collect()
}

/// The floor itself, a release above it, and a system whose version is
/// unknown, where nothing is checked.
#[cfg(target_os = "macos")]
fn at_or_above_the_floor() -> [Option<MacosVersion>; 3] {
    [
        Some(MacosVersion::METAL_FLOOR),
        Some(MacosVersion::new(27, 0, 1)),
        None,
    ]
}

#[cfg(target_os = "macos")]
#[test]
fn below_the_floor_auto_resolves_to_the_cpu_for_classifiers() {
    let below = below_the_floor();
    assert_eq!(below.len(), 4);
    for macos in below {
        for origin in [DeviceOrigin::Model, DeviceOrigin::App] {
            let device = classifier()
                .open_on("nsfw", DeviceSpec::Auto, origin, Some(macos))
                .unwrap();
            let expected = first_usable_classifier_device(Some(macos));
            assert_eq!(DeviceKind::from(&device), expected, "{macos} {origin:?}");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn below_the_floor_explicit_or_inherited_metal_is_an_error_naming_the_needed_macos() {
    let count = metal_count();
    for macos in below_the_floor() {
        for ordinal in [0, 1, count, count + 3] {
            for (origin, key) in [
                (DeviceOrigin::Model, "[models.nsfw].device"),
                (DeviceOrigin::App, "[app].device"),
            ] {
                let device = DeviceSpec::Metal(ordinal);
                let error = device_error(classifier().open_on("nsfw", device, origin, Some(macos)));
                assert_eq!(
                    error.problem(),
                    &DeviceProblem::BelowMacosFloor {
                        needed: MacosVersion::METAL_FLOOR,
                        running: macos,
                    }
                );
                assert_eq!(
                    error.to_string(),
                    format!(
                        "model `nsfw`: device `{device}` from `{key}` needs macOS 26 or later, \
                         and this Mac runs macOS {macos}; use {}",
                        classifier().hint()
                    )
                );
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn below_the_floor_pdq_still_refuses_metal_and_ignores_an_inherited_one() {
    for macos in below_the_floor() {
        let error = device_error(pdq().open_on(
            "blocklist",
            DeviceSpec::Metal(0),
            DeviceOrigin::Model,
            Some(macos),
        ));
        assert_eq!(error.problem(), &DeviceProblem::Refused);
        let opened = pdq()
            .open_on(
                "blocklist",
                DeviceSpec::Metal(0),
                DeviceOrigin::App,
                Some(macos),
            )
            .unwrap();
        assert!(opened.is_cpu());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn at_or_above_the_floor_the_rule_behaves_as_before() {
    let count = metal_count();
    for macos in at_or_above_the_floor() {
        for origin in [DeviceOrigin::Model, DeviceOrigin::App] {
            let device = classifier()
                .open_on("nsfw", DeviceSpec::Auto, origin, macos)
                .unwrap();
            assert_eq!(
                DeviceKind::from(&device),
                first_usable_classifier_device(macos),
                "{macos:?} {origin:?}"
            );
            let error =
                device_error(classifier().open_on("nsfw", DeviceSpec::Metal(count), origin, macos));
            assert_eq!(error.problem(), &DeviceProblem::NoSuchOrdinal { count });
            if count > 0 {
                let device = classifier()
                    .open_on("nsfw", DeviceSpec::Metal(0), origin, macos)
                    .unwrap();
                assert!(device.is_metal(), "{macos:?} {origin:?}");
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn off_macos_metal_is_not_in_the_build_whatever_the_macos_version() {
    for macos in [Some(MacosVersion::new(11, 0, 0)), None] {
        let error = device_error(classifier().open_on(
            "nsfw",
            DeviceSpec::Metal(0),
            DeviceOrigin::Model,
            macos,
        ));
        assert_eq!(error.problem(), &DeviceProblem::NotInBuild);
        let device = classifier()
            .open_on("nsfw", DeviceSpec::Auto, DeviceOrigin::Model, macos)
            .unwrap();
        assert_eq!(
            DeviceKind::from(&device),
            first_usable_classifier_device(macos)
        );
    }
}

#[test]
fn open_device_opens_the_app_device_with_the_classifier_row() {
    let auto = open_device("nsfw", DeviceSpec::Auto).unwrap();
    assert_eq!(
        DeviceKind::from(&auto),
        first_usable_classifier_device(MacosVersion::current())
    );
    assert!(open_device("nsfw", DeviceSpec::Cpu).unwrap().is_cpu());
}

#[test]
fn open_device_never_falls_back_and_names_app_device() {
    #[cfg(target_os = "macos")]
    let device = DeviceSpec::Metal(metal_count());
    #[cfg(not(target_os = "macos"))]
    let device = DeviceSpec::Metal(0);
    let error = device_error(open_device("nsfw", device)).to_string();
    assert!(
        error.starts_with(&format!(
            "model `nsfw`: device `{device}` from `[app].device` "
        )),
        "{error}"
    );
}

fn check_error(result: Result<(), InferenceError>) -> DeviceError {
    match result {
        Err(InferenceError::Device(error)) => *error,
        Err(other) => panic!("expected a device error, got {other}"),
        Ok(()) => panic!("expected a device error, the check passed"),
    }
}

/// A Metal ordinal this host has no device for.
fn missing_metal() -> DeviceSpec {
    #[cfg(target_os = "macos")]
    return DeviceSpec::Metal(metal_count());
    #[cfg(not(target_os = "macos"))]
    DeviceSpec::Metal(0)
}

#[test]
fn the_check_passes_a_usable_own_or_inherited_device() {
    for (own, app) in [
        (None, DeviceSpec::Auto),
        (None, DeviceSpec::Cpu),
        (Some(DeviceSpec::Auto), DeviceSpec::Cpu),
        (Some(DeviceSpec::Cpu), DeviceSpec::Auto),
        // The model's own device wins over an unusable inherited one.
        (Some(DeviceSpec::Cpu), missing_metal()),
        (Some(DeviceSpec::Cpu), DeviceSpec::Cuda(64)),
    ] {
        classifier()
            .check("nsfw", own, app)
            .unwrap_or_else(|error| panic!("{own:?} over {app}: {error}"));
    }
}

#[test]
fn the_check_fails_an_unusable_own_device_naming_the_model_key() {
    for (own, app) in [
        (missing_metal(), DeviceSpec::Cpu),
        (DeviceSpec::Cuda(64), DeviceSpec::Auto),
    ] {
        let error = check_error(classifier().check("nsfw", Some(own), app));
        let message = error.to_string();
        assert!(
            message.starts_with(&format!(
                "model `nsfw`: device `{own}` from `[models.nsfw].device` "
            )),
            "{message}"
        );
        assert!(
            message.ends_with(&format!("; use {}", classifier().hint())),
            "{message}"
        );
    }
}

#[test]
fn the_check_fails_an_unusable_inherited_device_naming_app_device() {
    for app in [missing_metal(), DeviceSpec::Cuda(64)] {
        let error = check_error(classifier().check("nsfw", None, app));
        let message = error.to_string();
        assert!(
            message.starts_with(&format!(
                "model `nsfw`: device `{app}` from `[app].device` "
            )),
            "{message}"
        );
    }
}

#[test]
fn the_check_passes_pdq_with_any_inherited_device_on_the_cpu() {
    for app in [
        DeviceSpec::Auto,
        DeviceSpec::Cpu,
        DeviceSpec::Metal(0),
        missing_metal(),
        DeviceSpec::Cuda(0),
        DeviceSpec::Cuda(64),
    ] {
        pdq()
            .check("blocklist", None, app)
            .unwrap_or_else(|error| panic!("{app}: {error}"));
    }
}

#[test]
fn the_check_refuses_an_own_gpu_on_pdq() {
    for own in [DeviceSpec::Metal(0), DeviceSpec::Cuda(0)] {
        let error = check_error(pdq().check("blocklist", Some(own), DeviceSpec::Cpu));
        assert_eq!(error.problem(), &DeviceProblem::Refused, "{own}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn the_check_applies_the_macos_floor_to_an_own_or_inherited_metal() {
    for macos in below_the_floor() {
        for (own, app, key) in [
            (
                Some(DeviceSpec::Metal(0)),
                DeviceSpec::Cpu,
                "[models.nsfw].device",
            ),
            (None, DeviceSpec::Metal(0), "[app].device"),
        ] {
            let error = check_error(classifier().check_on("nsfw", own, app, Some(macos)));
            assert!(
                matches!(error.problem(), DeviceProblem::BelowMacosFloor { .. }),
                "{macos} {key}: {error}"
            );
            assert!(error.to_string().contains(key), "{error}");
        }
        classifier()
            .check_on("nsfw", None, DeviceSpec::Auto, Some(macos))
            .unwrap();
        pdq()
            .check_on("blocklist", None, DeviceSpec::Metal(0), Some(macos))
            .unwrap();
    }
}
