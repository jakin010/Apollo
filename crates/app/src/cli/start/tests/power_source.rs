use std::sync::Arc;

use super::super::PowerSource;

const ON_BATTERY: &str = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1234567)\t87%; discharging; 4:12 remaining present: true\n";
const LAPTOP_ON_AC: &str = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1234567)\t100%; charged; 0:00 remaining present: true\n";
const NO_BATTERY: &str = "Now drawing from 'AC Power'\n";
const ON_UPS: &str = "Now drawing from 'UPS Power'\n -UPS-1 (id=7654321)\t60%; discharging; 0:20 remaining present: true\n";

/// What `source.warn_on_battery()` logs at warn level and above.
fn warnings(source: PowerSource) -> String {
    let file = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(Arc::new(file.reopen().unwrap()))
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    tracing::subscriber::with_default(subscriber, || source.warn_on_battery());
    std::fs::read_to_string(file.path()).unwrap()
}

#[test]
fn pmset_output_names_the_power_source() {
    assert_eq!(PowerSource::from_pmset(ON_BATTERY), PowerSource::Battery);
    assert_eq!(PowerSource::from_pmset(LAPTOP_ON_AC), PowerSource::Ac);
    assert_eq!(PowerSource::from_pmset(NO_BATTERY), PowerSource::Ac);
}

#[test]
fn other_or_unreadable_pmset_output_is_unknown() {
    assert_eq!(PowerSource::from_pmset(ON_UPS), PowerSource::Unknown);
    assert_eq!(PowerSource::from_pmset(""), PowerSource::Unknown);
    assert_eq!(
        PowerSource::from_pmset("Now drawing from 'Battery Power"),
        PowerSource::Unknown
    );
    assert_eq!(
        PowerSource::from_pmset("no power source here\n"),
        PowerSource::Unknown
    );
}

#[test]
fn startup_on_battery_logs_a_warning() {
    let logs = warnings(PowerSource::from_pmset(ON_BATTERY));
    assert!(logs.contains("WARN"), "{logs}");
    assert!(logs.contains("running on battery power"), "{logs}");
}

#[test]
fn startup_on_ac_power_or_without_a_battery_logs_no_warning() {
    for output in [LAPTOP_ON_AC, NO_BATTERY, ON_UPS, ""] {
        let logs = warnings(PowerSource::from_pmset(output));
        assert!(logs.is_empty(), "{output:?} logged {logs}");
    }
}

#[test]
fn this_macs_power_source_can_be_read() {
    assert_ne!(PowerSource::read(), PowerSource::Unknown);
}
