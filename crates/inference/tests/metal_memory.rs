//! Memory a model held on Metal comes back once the device is synchronized
//! after the model is dropped (F-004/AC-7): candle keeps a dropped tensor's
//! buffer in its pool until the next synchronize frees unused buffers.
//!
//! It reads the process's `phys_footprint`, which counts Metal buffers, so it
//! runs alone on the main thread: `harness = false` in Cargo.toml, and no
//! other test in this binary (F-004/R-36). Like every Metal test it skips
//! without Metal or under `APOLLO_TEST_METAL=0`, and fails instead under
//! `APOLLO_TEST_REQUIRE_METAL=1`.

// A test binary: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use apollo_inference::testing::{
    TestDevice, folder_classifier, model_folder, tiny_vit_config, tiny_vit_weights,
};
use apollo_inference::{LoadedModel, ModelFiles};
use candle_core::Device;

/// The tiny vit's head gets this many outputs, so its weights (8 floats
/// each) fill 8 MiB of Metal buffers: well above the footprint's page-sized
/// noise.
const OUTPUTS: usize = 1 << 18;
const HEAD_BYTES: u64 = (OUTPUTS * 8 * size_of::<f32>()) as u64;
/// How long Metal may take to let go of memory it no longer uses.
const SETTLE: Duration = Duration::from_secs(2);

fn main() {
    let Some(device) = TestDevice::Metal.open("metal_memory") else {
        return;
    };
    a_synchronize_after_a_drop_lowers_the_footprint(&device);
    println!("metal_memory: a synchronize after a drop lowers phys_footprint ... ok");
    a_synchronize_after_dropping_a_warmed_up_model_lowers_the_footprint(&device);
    println!(
        "metal_memory: a synchronize after dropping a warmed-up model lowers phys_footprint ... ok"
    );
}

fn a_synchronize_after_a_drop_lowers_the_footprint(device: &Device) {
    let folder = wide_vit_folder();
    let cfg = folder_classifier("vit", folder.path(), "");
    let model = LoadedModel::load(&cfg, &ModelFiles::read(&cfg), device, None).unwrap();
    synchronized_drop_gives_back_the_head(device, model);
}

/// The model worker's path (F-004/R-30): load, warm up with one forward
/// pass, drop the model, synchronize the device.
fn a_synchronize_after_dropping_a_warmed_up_model_lowers_the_footprint(device: &Device) {
    let folder = wide_vit_folder();
    let cfg = folder_classifier("vit", folder.path(), "");
    let model = LoadedModel::load(&cfg, &ModelFiles::read(&cfg), device, None).unwrap();
    model.warm_up().unwrap();
    synchronized_drop_gives_back_the_head(device, model);
}

/// Drops `model`, synchronizes `device`, and checks the synchronize gave
/// back at least half of the head's buffers. After a forward pass Metal
/// lets the last command buffer go, and with it the buffers it used, a
/// moment after the synchronize returns, so the footprint is read until it
/// falls, for at most [`SETTLE`].
fn synchronized_drop_gives_back_the_head(device: &Device, model: LoadedModel) {
    device.synchronize().unwrap();
    let loaded = footprint();

    drop(model);
    let dropped = footprint();
    device.synchronize().unwrap();
    let started = Instant::now();
    let mut synchronized = footprint();
    while dropped.saturating_sub(synchronized) < HEAD_BYTES / 2 && started.elapsed() < SETTLE {
        std::thread::sleep(Duration::from_millis(10));
        synchronized = footprint();
    }

    let shown = format!(
        "phys_footprint: {loaded} loaded, {dropped} after the drop, \
         {synchronized} after the synchronize; the head is {HEAD_BYTES} bytes"
    );
    assert!(
        dropped.saturating_sub(synchronized) >= HEAD_BYTES / 2,
        "the synchronize gave back less than half the head: {shown}"
    );
}

/// A tiny vit whose head has [`OUTPUTS`] outputs, its labels in its
/// `config.json`.
fn wide_vit_folder() -> tempfile::TempDir {
    let mut labels = String::from(r#", "id2label": {"#);
    for id in 0..OUTPUTS {
        let comma = if id == 0 { "" } else { ", " };
        write!(labels, r#"{comma}"{id}": "label {id}""#).unwrap();
    }
    labels.push('}');
    let config = tiny_vit_config(&labels);
    let weights = tiny_vit_weights(OUTPUTS);
    model_folder(&[("config.json", &config), ("model.safetensors", &weights)])
}

/// The process's `phys_footprint`, as Activity Monitor shows it: unlike the
/// resident set size it counts Metal buffers.
#[cfg(target_os = "macos")]
fn footprint() -> u64 {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `info` is a writable `rusage_info_v4`, the struct the
    // `RUSAGE_INFO_V4` flavor fills, and lives through the call.
    let status = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            info.as_mut_ptr().cast(),
        )
    };
    assert_eq!(
        status,
        0,
        "proc_pid_rusage failed: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: the call succeeded, so the kernel filled `info`; it was zeroed
    // before, and every field is an integer.
    unsafe { info.assume_init() }.ri_phys_footprint
}

/// Metal opens only on macOS, so the test never reaches this elsewhere.
#[cfg(not(target_os = "macos"))]
fn footprint() -> u64 {
    unreachable!("a Metal device opened outside macOS")
}
