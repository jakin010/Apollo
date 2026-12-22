//! Compiles the `apollo.v1` protobuf schema into Rust (messages + gRPC
//! server/client) via tonic-prost-build, and emits a SEPARATE, self-contained
//! `FileDescriptorSet` per service so each side's gRPC reflection advertises
//! only the service it serves:
//!   * `tasks_descriptor.bin`     — shared messages + the `Tasks` service.
//!   * `catalog_descriptor.bin`   — shared messages + the `Catalog` service.
//!   * `blocklist_descriptor.bin` — the `Blocklist` service and its messages.
//!   * `webhook_descriptor.bin`   — shared messages + the `Webhook` service.
//!
//! All four land in `OUT_DIR` and are pulled in by `lib.rs`.
//!
//! Requires `protoc` on the build host (e.g. `apt-get install protobuf-compiler`
//! or `brew install protobuf`); set `PROTOC` to point at a specific binary.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let proto_dir = manifest.join("..").join("..").join("proto");

    let common = proto_dir.join("common.proto");
    let tasks = proto_dir.join("tasks.proto");
    let catalog = proto_dir.join("catalog.proto");
    let blocklist = proto_dir.join("blocklist.proto");
    let webhook = proto_dir.join("webhook.proto");

    for p in [&common, &tasks, &catalog, &blocklist, &webhook] {
        println!("cargo:rerun-if-changed={}", p.display());
    }

    // Generate Rust once from all five files: the shared messages and the four
    // service stubs, in package `apollo.v1`. Maps are BTreeMaps so encoding is
    // deterministic (entries sorted by key): webhook signatures cover the
    // encoded bytes, and a receiver can reproduce them by re-encoding.
    //
    // The messages that carry a subject's texts, attributes and key get no
    // `Debug`, so none can be printed or logged.
    //
    // `double_must_use` (clippy >= 1.99) flags the `#[must_use]` that
    // `async_trait` puts on the generated service-trait methods; it is generated
    // code we do not control, so the lint is allowed on those traits only.
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .btree_map(".")
        .skip_debug([
            ".apollo.v1.JudgeRequest",
            ".apollo.v1.SubjectField",
            ".apollo.v1.Part",
            ".apollo.v1.AttributeValue",
            ".apollo.v1.DeleteSubjectRequest",
        ])
        .trait_attribute(".", "#[allow(clippy::double_must_use)]")
        .compile_protos(
            &[
                common.clone(),
                tasks.clone(),
                catalog.clone(),
                blocklist.clone(),
                webhook.clone(),
            ],
            std::slice::from_ref(&proto_dir),
        )?;

    // Emit one self-contained descriptor set per service. `--include_imports`
    // folds the imported message files into each set (blocklist.proto imports
    // nothing), so no set references another service.
    let protoc = env::var_os("PROTOC").unwrap_or_else(|| OsString::from("protoc"));
    descriptor_set(
        &protoc,
        &proto_dir,
        &tasks,
        &out_dir.join("tasks_descriptor.bin"),
    )?;
    descriptor_set(
        &protoc,
        &proto_dir,
        &catalog,
        &out_dir.join("catalog_descriptor.bin"),
    )?;
    descriptor_set(
        &protoc,
        &proto_dir,
        &blocklist,
        &out_dir.join("blocklist_descriptor.bin"),
    )?;
    descriptor_set(
        &protoc,
        &proto_dir,
        &webhook,
        &out_dir.join("webhook_descriptor.bin"),
    )?;

    Ok(())
}

/// Run `protoc` to write a self-contained `FileDescriptorSet` for `proto`.
fn descriptor_set(
    protoc: &OsString, include: &Path, proto: &Path, out: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let status = Command::new(protoc)
        .arg("--experimental_allow_proto3_optional")
        .arg("--include_imports")
        .arg("-I")
        .arg(include)
        .arg(format!("--descriptor_set_out={}", out.display()))
        .arg(proto)
        .status()
        .map_err(|e| format!("failed to run protoc ({protoc:?}): {e}"))?;
    if !status.success() {
        return Err(format!("protoc failed to emit a descriptor for {}", proto.display()).into());
    }
    Ok(())
}
