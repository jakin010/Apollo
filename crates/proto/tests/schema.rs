//! Schema-stability tests for the `apollo.v1` and `apollo.legacy.v1` protobuf
//! messages.
//!
//! Field numbers and wire types are the *contract*: a serialized `Task` in the
//! database, or a client built against an older schema, decodes purely by field
//! number. Renaming a field is source-compatible and harmless on the wire;
//! renumbering one, reusing a retired number, or changing a field's type is a
//! silent, backward-incompatible break that the compiler will not catch. These
//! tests pin the contract so any such change fails loudly and forces a conscious
//! decision.
//!
//! Two complementary layers:
//!   1. **Descriptor** — decode the generated `FileDescriptorSet` and assert every
//!      message's fields by (name → number, type, cardinality, referenced type).
//!      This reads the compiled schema directly, so it covers names and exact
//!      proto types (int32 vs uint32 vs enum, which share a wire type).
//!   2. **Behavioral** — encode the actual generated Rust structs and inspect the
//!      bytes, confirming the structs the rest of the codebase uses really do
//!      serialize with those field numbers and wire types; plus a full
//!      encode/decode round trip over a populated `Task`.

use apollo_proto::legacy::*;
// The legacy names the `apollo.v1` Tasks messages reuse, picked over the glob.
use apollo_proto::legacy::{
    ClassifyChunk, ClassifyRequest, ClassifyStreamInit, GetTaskRequest, Progress, Task,
    classify_chunk, classify_request,
};
use apollo_proto::*;
// The `apollo.v1` Tasks and Catalog messages, by path where a legacy name is
// the same.
use apollo_proto as v1;
use prost::Message;
use prost_types::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorSet,
    field_descriptor_proto::{Label, Type},
};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Descriptor helpers
// ---------------------------------------------------------------------------

/// Decode every service descriptor set and index every top-level message by
/// its full name (`apollo.v1.Task`, `apollo.legacy.v1.Task`), so a simple name
/// both packages use keeps both messages.
fn all_messages() -> BTreeMap<String, DescriptorProto> {
    let mut out = BTreeMap::new();
    for bytes in [
        INFERENCE_DESCRIPTOR_SET,
        TASKS_DESCRIPTOR_SET,
        CATALOG_DESCRIPTOR_SET,
        BLOCKLIST_DESCRIPTOR_SET,
        WEBHOOK_DESCRIPTOR_SET,
    ] {
        for file in files(bytes) {
            let package = file.package().to_string();
            for msg in file.message_type {
                let name = format!("{package}.{}", msg.name());
                out.entry(name).or_insert(msg);
            }
        }
    }
    out
}

/// The files of a descriptor set.
fn files(bytes: &[u8]) -> Vec<prost_types::FileDescriptorProto> {
    FileDescriptorSet::decode(bytes)
        .expect("descriptor set should decode")
        .file
}

/// A method's input type, output type, and whether the client and the server
/// stream.
type Method = (String, String, bool, bool);

/// The services a descriptor set describes by full name, each with its
/// methods by name.
fn services(bytes: &[u8]) -> BTreeMap<String, BTreeMap<String, Method>> {
    files(bytes)
        .into_iter()
        .flat_map(|f| {
            let package = f.package().to_string();
            f.service.into_iter().map(move |s| (package.clone(), s))
        })
        .map(|(package, s)| {
            let methods = s
                .method
                .iter()
                .map(|m| {
                    (
                        m.name().to_string(),
                        (
                            m.input_type().to_string(),
                            m.output_type().to_string(),
                            m.client_streaming(),
                            m.server_streaming(),
                        ),
                    )
                })
                .collect();
            (format!("{package}.{}", s.name()), methods)
        })
        .collect()
}

/// The top-level message names of a descriptor set.
fn message_names(bytes: &[u8]) -> Vec<String> {
    files(bytes)
        .into_iter()
        .flat_map(|f| f.message_type)
        .map(|m| m.name().to_string())
        .collect()
}

fn fields_by_name(msg: &DescriptorProto) -> BTreeMap<String, FieldDescriptorProto> {
    msg.field
        .iter()
        .map(|f| (f.name().to_string(), f.clone()))
        .collect()
}

/// Assert a scalar field's number, proto type, and cardinality.
#[track_caller]
fn scalar(f: &FieldDescriptorProto, number: i32, ty: Type, label: Label) {
    assert_eq!(f.number(), number, "`{}` field number", f.name());
    assert_eq!(f.r#type(), ty, "`{}` proto type", f.name());
    assert_eq!(f.label(), label, "`{}` cardinality", f.name());
}

/// Assert a message-typed field's number, referenced type, and cardinality.
#[track_caller]
fn message(f: &FieldDescriptorProto, number: i32, type_name: &str, label: Label) {
    assert_eq!(f.number(), number, "`{}` field number", f.name());
    assert_eq!(
        f.r#type(),
        Type::Message,
        "`{}` should be a message",
        f.name()
    );
    assert_eq!(f.type_name(), type_name, "`{}` referenced type", f.name());
    assert_eq!(f.label(), label, "`{}` cardinality", f.name());
}

/// The names of the fields in `msg`'s oneof `oneof`.
fn oneof_members(msg: &DescriptorProto, oneof: &str) -> Vec<String> {
    let index = msg
        .oneof_decl
        .iter()
        .position(|o| o.name() == oneof)
        .unwrap_or_else(|| panic!("`{}` has no oneof `{oneof}`", msg.name()));
    let index = i32::try_from(index).expect("oneof index fits i32");
    msg.field
        .iter()
        .filter(|f| f.oneof_index == Some(index))
        .map(|f| f.name().to_string())
        .collect()
}

/// Assert `msg` reserves exactly the field `number` under the name `name`.
#[track_caller]
fn reserved(msg: &DescriptorProto, number: i32, name: &str) {
    let ranges: Vec<(i32, i32)> = msg
        .reserved_range
        .iter()
        .map(|r| (r.start(), r.end()))
        .collect();
    assert_eq!(
        ranges,
        [(number, number + 1)],
        "`{}` reserved numbers",
        msg.name()
    );
    assert_eq!(msg.reserved_name, [name], "`{}` reserved names", msg.name());
    assert!(
        msg.field
            .iter()
            .all(|f| f.number() != number && f.name() != name),
        "`{}` uses its reserved field",
        msg.name()
    );
}

/// Assert an enum-typed field's number, referenced enum, and cardinality.
#[track_caller]
fn enumeration(f: &FieldDescriptorProto, number: i32, type_name: &str, label: Label) {
    assert_eq!(f.number(), number, "`{}` field number", f.name());
    assert_eq!(f.r#type(), Type::Enum, "`{}` should be an enum", f.name());
    assert_eq!(f.type_name(), type_name, "`{}` referenced type", f.name());
    assert_eq!(f.label(), label, "`{}` cardinality", f.name());
}

// ---------------------------------------------------------------------------
// Per-message field pins (numbers + types + cardinality)
// ---------------------------------------------------------------------------

use Label::{Optional, Repeated};

#[test]
fn classify_requests() {
    let msgs = all_messages();

    let m = fields_by_name(&msgs["apollo.legacy.v1.Media"]);
    enumeration(&m["kind"], 1, ".apollo.v1.MediaKind", Optional);
    scalar(&m["url"], 2, Type::String, Optional);
    scalar(&m["data"], 3, Type::Bytes, Optional);
    scalar(&m["fallback_url"], 4, Type::String, Optional);
    assert_eq!(m.len(), 4);

    let ml = fields_by_name(&msgs["apollo.v1.ModelList"]);
    scalar(&ml["names"], 1, Type::String, Repeated);
    assert_eq!(ml.len(), 1);

    let cr = fields_by_name(&msgs["apollo.legacy.v1.ClassifyRequest"]);
    message(&cr["media"], 1, ".apollo.legacy.v1.Media", Optional);
    scalar(&cr["text"], 8, Type::String, Optional);
    message(&cr["models"], 2, ".apollo.v1.ModelList", Optional);
    scalar(&cr["pipeline"], 3, Type::String, Optional);
    message(
        &cr["metadata"],
        4,
        ".apollo.legacy.v1.ClassifyRequest.MetadataEntry",
        Repeated,
    );
    scalar(&cr["request_id"], 5, Type::String, Optional);
    scalar(&cr["wait_seconds"], 6, Type::Uint32, Optional);
    enumeration(&cr["view"], 7, ".apollo.legacy.v1.ResultView", Optional);
    scalar(&cr["expected_blake3"], 9, Type::String, Optional);
    scalar(&cr["expected_size"], 10, Type::Uint64, Optional);
    assert_eq!(cr.len(), 10);

    // The stream's init mirrors ClassifyRequest, with `kind` for `media`.
    let si = fields_by_name(&msgs["apollo.legacy.v1.ClassifyStreamInit"]);
    enumeration(&si["kind"], 1, ".apollo.v1.MediaKind", Optional);
    message(&si["models"], 2, ".apollo.v1.ModelList", Optional);
    scalar(&si["pipeline"], 3, Type::String, Optional);
    message(
        &si["metadata"],
        4,
        ".apollo.legacy.v1.ClassifyStreamInit.MetadataEntry",
        Repeated,
    );
    scalar(&si["request_id"], 5, Type::String, Optional);
    scalar(&si["wait_seconds"], 6, Type::Uint32, Optional);
    enumeration(&si["view"], 7, ".apollo.legacy.v1.ResultView", Optional);
    scalar(&si["expected_blake3"], 8, Type::String, Optional);
    scalar(&si["expected_size"], 9, Type::Uint64, Optional);
    assert_eq!(si.len(), 9);

    let cc = fields_by_name(&msgs["apollo.legacy.v1.ClassifyChunk"]);
    message(
        &cc["init"],
        1,
        ".apollo.legacy.v1.ClassifyStreamInit",
        Optional,
    );
    scalar(&cc["data"], 2, Type::Bytes, Optional);
    assert_eq!(cc.len(), 2);
}

#[test]
fn task_requests() {
    let msgs = all_messages();

    for name in [
        "apollo.legacy.v1.GetTaskRequest",
        "apollo.legacy.v1.WatchTaskRequest",
    ] {
        let f = fields_by_name(&msgs[name]);
        scalar(&f["task_id"], 1, Type::String, Optional);
        enumeration(&f["view"], 2, ".apollo.legacy.v1.ResultView", Optional);
        assert_eq!(f.len(), 2, "{name}");
    }
    for name in [
        "apollo.legacy.v1.CancelTaskRequest",
        "apollo.legacy.v1.DeleteTaskRequest",
    ] {
        let c = fields_by_name(&msgs[name]);
        scalar(&c["task_id"], 1, Type::String, Optional);
        assert_eq!(c.len(), 1, "{name}");
    }

    let lt = fields_by_name(&msgs["apollo.legacy.v1.ListTasksRequest"]);
    enumeration(&lt["states"], 1, ".apollo.v1.TaskState", Repeated);
    message(
        &lt["created_after"],
        2,
        ".google.protobuf.Timestamp",
        Optional,
    );
    message(
        &lt["created_before"],
        3,
        ".google.protobuf.Timestamp",
        Optional,
    );
    scalar(&lt["page_size"], 4, Type::Uint32, Optional);
    scalar(&lt["page_token"], 5, Type::String, Optional);
    assert_eq!(lt.len(), 5);

    let ltr = fields_by_name(&msgs["apollo.legacy.v1.ListTasksResponse"]);
    message(&ltr["tasks"], 1, ".apollo.legacy.v1.Task", Repeated);
    scalar(&ltr["next_page_token"], 2, Type::String, Optional);
    assert_eq!(ltr.len(), 2);

    assert!(msgs["apollo.legacy.v1.ListModelsRequest"].field.is_empty());
    assert!(
        msgs["apollo.v1.Ack"].field.is_empty(),
        "Ack carries no fields"
    );
}

#[test]
fn model_discovery() {
    let msgs = all_messages();

    let r = fields_by_name(&msgs["apollo.legacy.v1.ListModelsResponse"]);
    message(&r["models"], 1, ".apollo.legacy.v1.ModelInfo", Repeated);
    message(
        &r["pipelines"],
        2,
        ".apollo.legacy.v1.PipelineInfo",
        Repeated,
    );
    assert_eq!(r.len(), 2);

    let mi = fields_by_name(&msgs["apollo.legacy.v1.ModelInfo"]);
    scalar(&mi["name"], 1, Type::String, Optional);
    scalar(&mi["architecture"], 2, Type::String, Optional);
    scalar(&mi["repo"], 3, Type::String, Optional);
    enumeration(&mi["accepts"], 4, ".apollo.v1.MediaKind", Repeated);
    scalar(&mi["enabled"], 5, Type::Bool, Optional);
    scalar(&mi["loaded"], 6, Type::Bool, Optional);
    message(&mi["labels"], 7, ".apollo.legacy.v1.Label", Repeated);
    message(&mi["trigger"], 8, ".apollo.legacy.v1.Trigger", Optional);
    scalar(&mi["video_strategy"], 9, Type::String, Optional);
    enumeration(
        &mi["output"],
        10,
        ".apollo.legacy.v1.ModelOutputKind",
        Optional,
    );
    scalar(&mi["config_revision"], 11, Type::String, Optional);
    assert_eq!(mi.len(), 11);

    let l = fields_by_name(&msgs["apollo.legacy.v1.Label"]);
    scalar(&l["id"], 1, Type::Uint32, Optional);
    scalar(&l["name"], 2, Type::String, Optional);
    assert_eq!(l.len(), 2);

    let t = fields_by_name(&msgs["apollo.legacy.v1.Trigger"]);
    scalar(&t["labels"], 1, Type::Uint32, Repeated);
    scalar(&t["threshold"], 2, Type::Float, Optional);
    assert_eq!(t.len(), 2);

    let p = fields_by_name(&msgs["apollo.legacy.v1.PipelineInfo"]);
    scalar(&p["name"], 1, Type::String, Optional);
    message(
        &p["steps"],
        2,
        ".apollo.legacy.v1.PipelineStepInfo",
        Repeated,
    );
    scalar(&p["revision"], 3, Type::String, Optional);
    assert_eq!(p.len(), 3);

    let ps = fields_by_name(&msgs["apollo.legacy.v1.PipelineStepInfo"]);
    scalar(&ps["models"], 1, Type::String, Repeated);
    message(&ps["stop_if"], 2, ".apollo.legacy.v1.StopIf", Optional);
    scalar(&ps["input"], 3, Type::String, Optional);
    assert_eq!(ps.len(), 3);

    let si = fields_by_name(&msgs["apollo.legacy.v1.StopIf"]);
    scalar(&si["model"], 1, Type::String, Optional);
    message(&si["trigger"], 2, ".apollo.legacy.v1.Trigger", Optional);
    assert_eq!(si.len(), 2);
}

#[test]
fn task_and_results() {
    let msgs = all_messages();

    let t = fields_by_name(&msgs["apollo.legacy.v1.Task"]);
    scalar(&t["id"], 1, Type::String, Optional);
    enumeration(&t["state"], 2, ".apollo.v1.TaskState", Optional);
    message(&t["error"], 3, ".apollo.v1.Error", Optional);
    message(&t["results"], 4, ".apollo.legacy.v1.ModelResult", Repeated);
    scalar(&t["pipeline"], 5, Type::String, Optional);
    message(
        &t["metadata"],
        6,
        ".apollo.legacy.v1.Task.MetadataEntry",
        Repeated,
    );
    scalar(&t["request_id"], 7, Type::String, Optional);
    message(&t["created_at"], 8, ".google.protobuf.Timestamp", Optional);
    message(&t["updated_at"], 9, ".google.protobuf.Timestamp", Optional);
    message(
        &t["finished_at"],
        10,
        ".google.protobuf.Timestamp",
        Optional,
    );
    message(&t["progress"], 11, ".apollo.legacy.v1.Progress", Optional);
    scalar(&t["retries"], 12, Type::Uint32, Optional);
    scalar(&t["content_hash"], 13, Type::String, Optional);
    scalar(&t["stopped_by"], 14, Type::String, Optional);
    scalar(&t["pipeline_revision"], 15, Type::String, Optional);
    assert_eq!(t.len(), 15);

    let p = fields_by_name(&msgs["apollo.legacy.v1.Progress"]);
    scalar(&p["models_total"], 1, Type::Uint32, Optional);
    scalar(&p["models_finished"], 2, Type::Uint32, Optional);
    assert_eq!(p.len(), 2);

    let m = fields_by_name(&msgs["apollo.legacy.v1.ModelResult"]);
    scalar(&m["model"], 1, Type::String, Optional);
    enumeration(&m["state"], 2, ".apollo.legacy.v1.ModelState", Optional);
    message(&m["error"], 3, ".apollo.v1.Error", Optional);
    message(
        &m["classification"],
        4,
        ".apollo.v1.Classification",
        Optional,
    );
    message(&m["scan"], 5, ".apollo.v1.Scan", Optional);
    message(&m["text"], 6, ".apollo.v1.TextOutput", Optional);
    message(&m["hashes"], 7, ".apollo.v1.PerceptualHash", Repeated);
    message(&m["list_versions"], 8, ".apollo.v1.ListVersions", Optional);
    scalar(&m["triggered"], 9, Type::Bool, Optional);
    scalar(&m["triggered_labels"], 10, Type::Uint32, Repeated);
    scalar(&m["low_quality"], 11, Type::Bool, Optional);
    scalar(&m["config_revision"], 12, Type::String, Optional);
    message(&m["matches"], 13, ".apollo.v1.ListMatch", Repeated);
    assert_eq!(m.len(), 13);
    // Outside the oneof: they come alongside any output.
    for field in [
        "hashes", "list_versions", "triggered", "triggered_labels", "low_quality",
        "config_revision", "matches",
    ] {
        assert_eq!(m[field].oneof_index, None, "{field}");
    }

    let lm = fields_by_name(&msgs["apollo.v1.ListMatch"]);
    scalar(&lm["hash"], 1, Type::String, Optional);
    scalar(&lm["category"], 2, Type::Uint32, Optional);
    scalar(&lm["distance"], 3, Type::Uint32, Optional);
    scalar(&lm["at"], 4, Type::Double, Optional);
    assert_eq!(lm.len(), 4);

    let lv = fields_by_name(&msgs["apollo.v1.ListVersions"]);
    scalar(&lv["min"], 1, Type::Uint64, Optional);
    scalar(&lv["max"], 2, Type::Uint64, Optional);
    assert_eq!(lv.len(), 2);

    let ph = fields_by_name(&msgs["apollo.v1.PerceptualHash"]);
    scalar(&ph["hash"], 1, Type::String, Optional);
    scalar(&ph["quality"], 2, Type::Uint32, Optional);
    scalar(&ph["at"], 3, Type::Double, Optional);
    assert_eq!(ph.len(), 3);

    let to = fields_by_name(&msgs["apollo.v1.TextOutput"]);
    scalar(&to["text"], 1, Type::String, Optional);
    scalar(&to["language"], 2, Type::String, Optional);
    message(&to["parts"], 3, ".apollo.v1.TimedText", Repeated);
    assert_eq!(to.len(), 3);

    let tt = fields_by_name(&msgs["apollo.v1.TimedText"]);
    scalar(&tt["start"], 1, Type::Double, Optional);
    scalar(&tt["end"], 2, Type::Double, Optional);
    scalar(&tt["text"], 3, Type::String, Optional);
    assert_eq!(tt.len(), 3);

    let e = fields_by_name(&msgs["apollo.v1.Error"]);
    enumeration(&e["kind"], 1, ".apollo.v1.ErrorType", Optional);
    scalar(&e["message"], 2, Type::String, Optional);
    assert_eq!(e.len(), 2);
}

#[test]
fn classification_and_scan() {
    let msgs = all_messages();

    let c = fields_by_name(&msgs["apollo.v1.Classification"]);
    message(&c["predictions"], 1, ".apollo.v1.Prediction", Repeated);
    assert_eq!(c.len(), 1);

    let p = fields_by_name(&msgs["apollo.v1.Prediction"]);
    scalar(&p["label"], 1, Type::Uint32, Optional);
    scalar(&p["name"], 2, Type::String, Optional);
    scalar(&p["score"], 3, Type::Float, Optional);
    assert_eq!(p.len(), 3);

    let s = fields_by_name(&msgs["apollo.v1.Scan"]);
    message(&s["aggregated"], 1, ".apollo.v1.Classification", Optional);
    message(&s["segments"], 2, ".apollo.v1.Segment", Repeated);
    message(&s["samples"], 3, ".apollo.v1.Sample", Repeated);
    scalar(&s["sample_count"], 4, Type::Uint32, Optional);
    assert_eq!(s.len(), 4);

    let sa = fields_by_name(&msgs["apollo.v1.Sample"]);
    scalar(&sa["index"], 1, Type::Uint32, Optional);
    scalar(&sa["start"], 2, Type::Double, Optional);
    scalar(&sa["end"], 3, Type::Double, Optional);
    message(
        &sa["classification"],
        4,
        ".apollo.v1.Classification",
        Optional,
    );
    assert_eq!(sa.len(), 4);

    let sg = fields_by_name(&msgs["apollo.v1.Segment"]);
    scalar(&sg["label"], 1, Type::Uint32, Optional);
    scalar(&sg["name"], 2, Type::String, Optional);
    scalar(&sg["start"], 3, Type::Double, Optional);
    scalar(&sg["end"], 4, Type::Double, Optional);
    scalar(&sg["peak"], 5, Type::Float, Optional);
    scalar(&sg["peak_at"], 6, Type::Double, Optional);
    scalar(&sg["samples"], 7, Type::Uint32, Optional);
    scalar(&sg["bound_start"], 8, Type::Double, Optional);
    scalar(&sg["bound_end"], 9, Type::Double, Optional);
    assert_eq!(sg.len(), 9);
}

#[test]
fn blocklist_messages() {
    let msgs = all_messages();

    let b = fields_by_name(&msgs["apollo.v1.BlockedHash"]);
    scalar(&b["hash"], 1, Type::String, Optional);
    scalar(&b["category"], 2, Type::Uint32, Optional);
    scalar(&b["reference"], 3, Type::String, Optional);
    assert_eq!(b.len(), 3);

    for name in ["apollo.v1.CreateListRequest", "apollo.v1.GetVersionRequest"] {
        let r = fields_by_name(&msgs[name]);
        scalar(&r["list"], 1, Type::String, Optional);
        assert_eq!(r.len(), 1, "{name}");
    }

    let g = fields_by_name(&msgs["apollo.v1.GetHashRequest"]);
    scalar(&g["list"], 1, Type::String, Optional);
    scalar(&g["hash"], 2, Type::String, Optional);
    assert_eq!(g.len(), 2);

    let add = fields_by_name(&msgs["apollo.v1.AddHashesRequest"]);
    scalar(&add["list"], 1, Type::String, Optional);
    message(&add["hashes"], 2, ".apollo.v1.BlockedHash", Repeated);
    assert_eq!(add.len(), 2);

    let remove = fields_by_name(&msgs["apollo.v1.RemoveHashesRequest"]);
    scalar(&remove["list"], 1, Type::String, Optional);
    scalar(&remove["hashes"], 2, Type::String, Repeated);
    assert_eq!(remove.len(), 2);

    let by_ref = fields_by_name(&msgs["apollo.v1.RemoveByReferenceRequest"]);
    scalar(&by_ref["list"], 1, Type::String, Optional);
    scalar(&by_ref["reference"], 2, Type::String, Optional);
    assert_eq!(by_ref.len(), 2);

    let from_task = fields_by_name(&msgs["apollo.v1.AddTaskHashesRequest"]);
    scalar(&from_task["list"], 1, Type::String, Optional);
    scalar(&from_task["task_id"], 2, Type::String, Optional);
    scalar(&from_task["category"], 3, Type::Uint32, Optional);
    scalar(&from_task["reference"], 4, Type::String, Optional);
    scalar(&from_task["model"], 5, Type::String, Optional);
    scalar(&from_task["hashes"], 6, Type::String, Repeated);
    scalar(&from_task["from"], 7, Type::Double, Optional);
    scalar(&from_task["to"], 8, Type::Double, Optional);
    assert_eq!(from_task.len(), 8);

    // Field 3 of both writes is kept for an `expected_version`.
    for name in [
        "apollo.v1.AddHashesRequest",
        "apollo.v1.RemoveHashesRequest",
    ] {
        let reserved: Vec<(i32, i32)> = msgs[name]
            .reserved_range
            .iter()
            .map(|r| (r.start(), r.end()))
            .collect();
        assert_eq!(reserved, [(3, 4)], "{name}");
    }

    let w = fields_by_name(&msgs["apollo.v1.WriteHashesResponse"]);
    scalar(&w["version"], 1, Type::Uint64, Optional);
    scalar(&w["changed"], 2, Type::Uint64, Optional);
    assert_eq!(w.len(), 2);

    let lr = fields_by_name(&msgs["apollo.v1.ListHashesRequest"]);
    scalar(&lr["list"], 1, Type::String, Optional);
    scalar(&lr["page_size"], 2, Type::Uint32, Optional);
    scalar(&lr["page_token"], 3, Type::String, Optional);
    assert_eq!(lr.len(), 3);

    let lp = fields_by_name(&msgs["apollo.v1.ListHashesResponse"]);
    message(&lp["hashes"], 1, ".apollo.v1.BlockedHash", Repeated);
    scalar(&lp["next_page_token"], 2, Type::String, Optional);
    scalar(&lp["version"], 3, Type::Uint64, Optional);
    assert_eq!(lp.len(), 3);

    let i = fields_by_name(&msgs["apollo.v1.BlocklistInfo"]);
    scalar(&i["version"], 1, Type::Uint64, Optional);
    scalar(&i["count"], 2, Type::Uint64, Optional);
    scalar(&i["epoch"], 3, Type::String, Optional);
    assert_eq!(i.len(), 3);
}

#[test]
fn services_and_methods() {
    let unary = |input: &str, output: &str| {
        (
            format!(".apollo.v1.{input}"),
            format!(".apollo.v1.{output}"),
            false,
            false,
        )
    };
    let blocklist = services(BLOCKLIST_DESCRIPTOR_SET);
    assert_eq!(
        blocklist.keys().collect::<Vec<_>>(),
        ["apollo.v1.Blocklist"],
        "the Blocklist set describes only its own service"
    );
    assert_eq!(
        blocklist["apollo.v1.Blocklist"],
        BTreeMap::from([
            (
                "CreateList".to_string(),
                unary("CreateListRequest", "BlocklistInfo")
            ),
            (
                "AddHashes".to_string(),
                unary("AddHashesRequest", "WriteHashesResponse")
            ),
            (
                "RemoveHashes".to_string(),
                unary("RemoveHashesRequest", "WriteHashesResponse")
            ),
            (
                "RemoveByReference".to_string(),
                unary("RemoveByReferenceRequest", "WriteHashesResponse")
            ),
            (
                "AddTaskHashes".to_string(),
                unary("AddTaskHashesRequest", "WriteHashesResponse")
            ),
            (
                "ListHashes".to_string(),
                unary("ListHashesRequest", "ListHashesResponse")
            ),
            (
                "GetVersion".to_string(),
                unary("GetVersionRequest", "BlocklistInfo")
            ),
            (
                "GetHash".to_string(),
                unary("GetHashRequest", "BlockedHash")
            ),
        ])
    );

    let inference = services(INFERENCE_DESCRIPTOR_SET);
    assert_eq!(
        inference.keys().collect::<Vec<_>>(),
        ["apollo.legacy.v1.Inference"]
    );
    let legacy_unary = |input: &str, output: &str| {
        (
            format!(".apollo.legacy.v1.{input}"),
            format!(".apollo.legacy.v1.{output}"),
            false,
            false,
        )
    };
    let streaming = |input: &str, output: &str, client: bool, server: bool| {
        (
            format!(".apollo.legacy.v1.{input}"),
            format!(".apollo.legacy.v1.{output}"),
            client,
            server,
        )
    };
    assert_eq!(
        inference["apollo.legacy.v1.Inference"],
        BTreeMap::from([
            (
                "Classify".to_string(),
                legacy_unary("ClassifyRequest", "Task")
            ),
            (
                "ClassifyStream".to_string(),
                streaming("ClassifyChunk", "Task", true, false)
            ),
            (
                "GetTask".to_string(),
                legacy_unary("GetTaskRequest", "Task")
            ),
            (
                "WatchTask".to_string(),
                streaming("WatchTaskRequest", "Task", false, true)
            ),
            (
                "ListTasks".to_string(),
                legacy_unary("ListTasksRequest", "ListTasksResponse")
            ),
            (
                "CancelTask".to_string(),
                legacy_unary("CancelTaskRequest", "Task")
            ),
            (
                "DeleteTask".to_string(),
                legacy_unary("DeleteTaskRequest", "Task")
            ),
            (
                "ListModels".to_string(),
                legacy_unary("ListModelsRequest", "ListModelsResponse")
            ),
        ])
    );
    assert_eq!(
        services(WEBHOOK_DESCRIPTOR_SET).keys().collect::<Vec<_>>(),
        ["apollo.v1.Webhook"]
    );

    let tasks_method = |input: &str, output: &str, client: bool, server: bool| {
        (
            format!(".apollo.v1.{input}"),
            format!(".apollo.v1.{output}"),
            client,
            server,
        )
    };
    let tasks = services(TASKS_DESCRIPTOR_SET);
    assert_eq!(
        tasks.keys().collect::<Vec<_>>(),
        ["apollo.v1.Tasks"],
        "the Tasks set describes only its own service"
    );
    assert_eq!(
        tasks["apollo.v1.Tasks"],
        BTreeMap::from([
            ("Classify".to_string(), unary("ClassifyRequest", "Task")),
            (
                "ClassifyStream".to_string(),
                tasks_method("ClassifyChunk", "Task", true, false)
            ),
            ("Get".to_string(), unary("GetTaskRequest", "Task")),
            (
                "Watch".to_string(),
                tasks_method("WatchTaskRequest", "WatchEvent", false, true)
            ),
            (
                "List".to_string(),
                unary("ListTasksRequest", "ListTasksReply")
            ),
            ("Cancel".to_string(), unary("CancelTaskRequest", "Task")),
            ("Delete".to_string(), unary("DeleteTaskRequest", "Task")),
        ])
    );

    let catalog = services(CATALOG_DESCRIPTOR_SET);
    assert_eq!(
        catalog.keys().collect::<Vec<_>>(),
        ["apollo.v1.Catalog"],
        "the Catalog set describes only its own service"
    );
    assert_eq!(
        catalog["apollo.v1.Catalog"],
        BTreeMap::from([("Get".to_string(), unary("CatalogRequest", "CatalogReply"))])
    );

    // A webhook receiver's schema has the hashes, list versions and matches
    // results carry, and none of the Blocklist service's messages.
    let webhook = message_names(WEBHOOK_DESCRIPTOR_SET);
    for name in ["PerceptualHash", "ListVersions", "ListMatch"] {
        assert!(webhook.iter().any(|m| m == name), "{name}");
    }
    for name in [
        "BlockedHash",
        "AddHashesRequest",
        "AddTaskHashesRequest",
        "RemoveByReferenceRequest",
        "BlocklistInfo",
        "GetHashRequest",
    ] {
        assert!(!webhook.iter().any(|m| m == name), "{name}");
    }
}

#[test]
fn item_era_messages_are_only_in_the_legacy_package() {
    let msgs = all_messages();
    for name in [
        "ModelResult", "Media", "ListTasksResponse", "ListModelsRequest", "ModelInfo", "Trigger",
        "PipelineInfo", "PipelineStepInfo", "StopIf",
    ] {
        assert!(
            msgs.contains_key(&format!("apollo.legacy.v1.{name}")),
            "{name}"
        );
        assert!(!msgs.contains_key(&format!("apollo.v1.{name}")), "{name}");
    }
}

#[test]
fn reused_simple_names_keep_both_messages() {
    let msgs = all_messages();
    for name in [
        "Task", "Progress", "ClassifyRequest", "ClassifyStreamInit", "ClassifyChunk",
        "GetTaskRequest", "WatchTaskRequest", "ListTasksRequest", "CancelTaskRequest",
        "DeleteTaskRequest", "Label",
    ] {
        let legacy = &msgs[&format!("apollo.legacy.v1.{name}")];
        let current = &msgs[&format!("apollo.v1.{name}")];
        assert_eq!(legacy.name(), name);
        assert_eq!(current.name(), name);
    }
    // The two Tasks are different messages, not one indexed twice.
    assert!(
        msgs["apollo.v1.Task"]
            .field
            .iter()
            .any(|f| f.name() == "revision")
    );
    assert!(
        msgs["apollo.legacy.v1.Task"]
            .field
            .iter()
            .any(|f| f.name() == "pipeline")
    );
}

#[test]
fn webhook_event() {
    let msgs = all_messages();
    let e = fields_by_name(&msgs["apollo.v1.TaskEvent"]);
    enumeration(&e["type"], 1, ".apollo.v1.TaskEventType", Optional);
    message(&e["task"], 2, ".apollo.legacy.v1.Task", Optional);
    scalar(&e["attempt"], 3, Type::Uint32, Optional);
    message(&e["sent_at"], 4, ".google.protobuf.Timestamp", Optional);
    assert_eq!(e.len(), 4);
}

// ---------------------------------------------------------------------------
// The Tasks and Catalog services (`apollo.v1`)
// ---------------------------------------------------------------------------

#[test]
fn tasks_classify_requests() {
    let msgs = all_messages();

    let cr = &msgs["apollo.v1.ClassifyRequest"];
    assert_eq!(oneof_members(cr, "plan"), ["plan_name", "models"]);
    let f = fields_by_name(cr);
    scalar(&f["plan_name"], 1, Type::String, Optional);
    message(&f["models"], 2, ".apollo.v1.ModelList", Optional);
    message(&f["source"], 3, ".apollo.v1.Source", Optional);
    enumeration(&f["profile"], 4, ".apollo.v1.RunProfile", Optional);
    scalar(&f["request_id"], 5, Type::String, Optional);
    scalar(&f["wait_seconds"], 6, Type::Uint32, Optional);
    message(
        &f["metadata"],
        7,
        ".apollo.v1.ClassifyRequest.MetadataEntry",
        Repeated,
    );
    assert_eq!(f.len(), 7);

    let source = &msgs["apollo.v1.Source"];
    assert_eq!(oneof_members(source, "content"), ["url", "data", "text"]);
    let s = fields_by_name(source);
    enumeration(&s["kind"], 1, ".apollo.v1.MediaKind", Optional);
    scalar(&s["url"], 2, Type::String, Optional);
    scalar(&s["data"], 3, Type::Bytes, Optional);
    scalar(&s["text"], 4, Type::String, Optional);
    scalar(&s["fallback_url"], 5, Type::String, Optional);
    scalar(&s["expected_blake3"], 6, Type::Bytes, Optional);
    scalar(&s["expected_size"], 7, Type::Uint64, Optional);
    assert_eq!(s.len(), 7);

    // The stream's init carries a ClassifyRequest without its content.
    let init = &msgs["apollo.v1.ClassifyStreamInit"];
    assert_eq!(oneof_members(init, "plan"), ["plan_name", "models"]);
    let si = fields_by_name(init);
    scalar(&si["plan_name"], 1, Type::String, Optional);
    message(&si["models"], 2, ".apollo.v1.ModelList", Optional);
    enumeration(&si["kind"], 3, ".apollo.v1.MediaKind", Optional);
    enumeration(&si["profile"], 4, ".apollo.v1.RunProfile", Optional);
    scalar(&si["request_id"], 5, Type::String, Optional);
    scalar(&si["wait_seconds"], 6, Type::Uint32, Optional);
    message(
        &si["metadata"],
        7,
        ".apollo.v1.ClassifyStreamInit.MetadataEntry",
        Repeated,
    );
    scalar(&si["expected_blake3"], 8, Type::Bytes, Optional);
    scalar(&si["expected_size"], 9, Type::Uint64, Optional);
    assert_eq!(si.len(), 9);

    let chunk = &msgs["apollo.v1.ClassifyChunk"];
    assert_eq!(oneof_members(chunk, "payload"), ["init", "data"]);
    let cc = fields_by_name(chunk);
    message(&cc["init"], 1, ".apollo.v1.ClassifyStreamInit", Optional);
    scalar(&cc["data"], 2, Type::Bytes, Optional);
    assert_eq!(cc.len(), 2);
}

#[test]
fn tasks_requests_and_replies() {
    let msgs = all_messages();

    for name in ["apollo.v1.GetTaskRequest", "apollo.v1.WatchTaskRequest"] {
        let f = fields_by_name(&msgs[name]);
        scalar(&f["task_id"], 1, Type::String, Optional);
        enumeration(&f["view"], 2, ".apollo.v1.TaskView", Optional);
        assert_eq!(f.len(), 2, "{name}");
    }
    for name in ["apollo.v1.CancelTaskRequest", "apollo.v1.DeleteTaskRequest"] {
        let f = fields_by_name(&msgs[name]);
        scalar(&f["task_id"], 1, Type::String, Optional);
        assert_eq!(f.len(), 1, "{name}");
    }

    let lt = fields_by_name(&msgs["apollo.v1.ListTasksRequest"]);
    enumeration(&lt["states"], 1, ".apollo.v1.TaskState", Repeated);
    message(
        &lt["created_after"],
        2,
        ".google.protobuf.Timestamp",
        Optional,
    );
    message(
        &lt["created_before"],
        3,
        ".google.protobuf.Timestamp",
        Optional,
    );
    scalar(&lt["page_size"], 4, Type::Uint32, Optional);
    scalar(&lt["page_token"], 5, Type::String, Optional);
    assert_eq!(lt.len(), 5);

    let ltr = fields_by_name(&msgs["apollo.v1.ListTasksReply"]);
    message(&ltr["tasks"], 1, ".apollo.v1.Task", Repeated);
    scalar(&ltr["next_page_token"], 2, Type::String, Optional);
    assert_eq!(ltr.len(), 2);

    let event = &msgs["apollo.v1.WatchEvent"];
    assert_eq!(oneof_members(event, "event"), ["progress", "task"]);
    let we = fields_by_name(event);
    message(&we["progress"], 1, ".apollo.v1.Progress", Optional);
    message(&we["task"], 2, ".apollo.v1.Task", Optional);
    assert_eq!(we.len(), 2);
}

#[test]
fn tasks_task_and_step_results() {
    let msgs = all_messages();

    let task = &msgs["apollo.v1.Task"];
    reserved(task, 6, "judgement");
    let t = fields_by_name(task);
    scalar(&t["id"], 1, Type::String, Optional);
    enumeration(&t["kind"], 2, ".apollo.v1.TaskKind", Optional);
    enumeration(&t["state"], 3, ".apollo.v1.TaskState", Optional);
    scalar(&t["revision"], 4, Type::String, Optional);
    message(&t["results"], 5, ".apollo.v1.StepResult", Repeated);
    scalar(&t["stopped_by"], 7, Type::String, Optional);
    scalar(&t["threshold_version"], 8, Type::Uint64, Optional);
    message(&t["metadata"], 9, ".apollo.v1.Task.MetadataEntry", Repeated);
    scalar(&t["request_id"], 10, Type::String, Optional);
    message(&t["error"], 11, ".apollo.v1.Error", Optional);
    scalar(&t["attempts"], 12, Type::Uint32, Optional);
    message(&t["created_at"], 13, ".google.protobuf.Timestamp", Optional);
    message(&t["updated_at"], 14, ".google.protobuf.Timestamp", Optional);
    message(
        &t["finished_at"],
        15,
        ".google.protobuf.Timestamp",
        Optional,
    );
    message(&t["progress"], 16, ".apollo.v1.Progress", Optional);
    assert_eq!(t.len(), 15);

    let p = fields_by_name(&msgs["apollo.v1.Progress"]);
    enumeration(&p["state"], 1, ".apollo.v1.TaskState", Optional);
    scalar(&p["steps_done"], 2, Type::Uint32, Optional);
    scalar(&p["steps_total"], 3, Type::Uint32, Optional);
    scalar(&p["queue_position"], 4, Type::Uint32, Optional);
    assert_eq!(p.len(), 4);

    let unit = &msgs["apollo.v1.Unit"];
    reserved(unit, 2, "field");
    assert_eq!(oneof_members(unit, "kind"), ["part"]);
    let u = fields_by_name(unit);
    scalar(&u["part"], 1, Type::Uint32, Optional);
    assert_eq!(u.len(), 1);

    let r = fields_by_name(&msgs["apollo.v1.StepResult"]);
    message(&r["unit"], 1, ".apollo.v1.Unit", Optional);
    scalar(&r["step"], 2, Type::String, Optional);
    scalar(&r["model"], 3, Type::String, Optional);
    scalar(&r["from"], 4, Type::String, Optional);
    enumeration(&r["state"], 5, ".apollo.v1.StepState", Optional);
    message(&r["value"], 6, ".apollo.v1.Value", Optional);
    scalar(&r["triggered"], 7, Type::Uint32, Repeated);
    message(&r["segments"], 8, ".apollo.v1.Segment", Repeated);
    scalar(&r["mr1"], 9, Type::String, Optional);
    message(&r["error"], 10, ".apollo.v1.Error", Optional);
    scalar(&r["low_quality"], 11, Type::Bool, Optional);
    scalar(&r["gated_by"], 12, Type::String, Optional);
    assert_eq!(r.len(), 12);
    assert!(msgs["apollo.v1.StepResult"].oneof_decl.is_empty());

    let value = &msgs["apollo.v1.Value"];
    assert_eq!(
        oneof_members(value, "output"),
        ["classification", "scan", "text"]
    );
    let v = fields_by_name(value);
    message(
        &v["classification"],
        1,
        ".apollo.v1.Classification",
        Optional,
    );
    message(&v["scan"], 2, ".apollo.v1.Scan", Optional);
    message(&v["text"], 3, ".apollo.v1.TextOutput", Optional);
    message(&v["hashes"], 4, ".apollo.v1.PerceptualHash", Repeated);
    message(&v["list_versions"], 5, ".apollo.v1.ListVersions", Optional);
    message(&v["matches"], 6, ".apollo.v1.ListMatch", Repeated);
    assert_eq!(v.len(), 6);
    // Outside the oneof: they come alongside any output.
    for field in ["hashes", "list_versions", "matches"] {
        assert_eq!(v[field].oneof_index, None, "{field}");
    }
}

#[test]
fn catalog_messages() {
    let msgs = all_messages();

    assert!(msgs["apollo.v1.CatalogRequest"].field.is_empty());

    let reply = fields_by_name(&msgs["apollo.v1.CatalogReply"]);
    message(&reply["models"], 1, ".apollo.v1.CatalogModel", Repeated);
    assert_eq!(reply.len(), 1);

    let m = fields_by_name(&msgs["apollo.v1.CatalogModel"]);
    scalar(&m["name"], 1, Type::String, Optional);
    scalar(&m["architecture"], 2, Type::String, Optional);
    enumeration(&m["modality"], 3, ".apollo.v1.MediaKind", Optional);
    message(&m["labels"], 4, ".apollo.v1.Label", Repeated);
    scalar(&m["labels_pending"], 5, Type::Bool, Optional);
    scalar(&m["repo"], 6, Type::String, Optional);
    scalar(&m["revision"], 7, Type::String, Optional);
    scalar(&m["device"], 8, Type::String, Optional);
    assert_eq!(m.len(), 8);

    let l = fields_by_name(&msgs["apollo.v1.Label"]);
    scalar(&l["id"], 1, Type::Uint32, Optional);
    scalar(&l["name"], 2, Type::String, Optional);
    assert_eq!(l.len(), 2);
}

// ---------------------------------------------------------------------------
// Enum value pins — enum numbers are equally part of the wire contract.
// ---------------------------------------------------------------------------

#[test]
fn enum_values() {
    assert_eq!(ErrorType::Unspecified as i32, 0);
    assert_eq!(ErrorType::Fetch as i32, 1);
    assert_eq!(ErrorType::Decode as i32, 2);
    assert_eq!(ErrorType::Inference as i32, 3);
    assert_eq!(ErrorType::Timeout as i32, 4);
    assert_eq!(ErrorType::Cancelled as i32, 5);
    assert_eq!(ErrorType::ModelUnavailable as i32, 6);
    assert_eq!(ErrorType::Internal as i32, 7);

    assert_eq!(TaskState::Unspecified as i32, 0);
    assert_eq!(TaskState::Queued as i32, 1);
    assert_eq!(TaskState::Processing as i32, 2);
    assert_eq!(TaskState::Completed as i32, 3);
    assert_eq!(TaskState::Failed as i32, 4);
    assert_eq!(TaskState::Cancelled as i32, 5);
    assert_eq!(TaskState::Deleted as i32, 6);

    assert_eq!(ModelState::Unspecified as i32, 0);
    assert_eq!(ModelState::Queued as i32, 1);
    assert_eq!(ModelState::Processing as i32, 2);
    assert_eq!(ModelState::Completed as i32, 3);
    assert_eq!(ModelState::Failed as i32, 4);
    assert_eq!(ModelState::Skipped as i32, 5);
    assert_eq!(ModelState::Cancelled as i32, 6);

    assert_eq!(MediaKind::Unspecified as i32, 0);
    assert_eq!(MediaKind::Image as i32, 1);
    assert_eq!(MediaKind::Video as i32, 2);
    assert_eq!(MediaKind::Audio as i32, 3);
    assert_eq!(MediaKind::Text as i32, 4);

    assert_eq!(ResultView::Unspecified as i32, 0);
    assert_eq!(ResultView::Summary as i32, 1);
    assert_eq!(ResultView::Full as i32, 2);

    assert_eq!(ModelOutputKind::Unspecified as i32, 0);
    assert_eq!(ModelOutputKind::Classification as i32, 1);
    assert_eq!(ModelOutputKind::Text as i32, 2);

    assert_eq!(TaskEventType::Unspecified as i32, 0);
    assert_eq!(TaskEventType::Progress as i32, 1);
    assert_eq!(TaskEventType::Finished as i32, 2);

    assert_eq!(TaskView::Unspecified as i32, 0);
    assert_eq!(TaskView::Default as i32, 1);
    assert_eq!(TaskView::Full as i32, 2);
    assert_eq!(TaskView::CurrentThresholds as i32, 3);

    assert_eq!(RunProfile::Unspecified as i32, 0);
    assert_eq!(RunProfile::Normal as i32, 1);
    assert_eq!(RunProfile::Calibration as i32, 2);

    assert_eq!(TaskKind::Unspecified as i32, 0);
    assert_eq!(TaskKind::Classify as i32, 1);

    assert_eq!(StepState::Unspecified as i32, 0);
    assert_eq!(StepState::Queued as i32, 1);
    assert_eq!(StepState::Running as i32, 2);
    assert_eq!(StepState::Done as i32, 3);
    assert_eq!(StepState::Failed as i32, 4);
    assert_eq!(StepState::Skipped as i32, 5);
    assert_eq!(StepState::Cancelled as i32, 6);
}

/// Every value of the new enums, by its proto name, so a renamed or added
/// value fails here too.
#[test]
fn tasks_enum_names() {
    let names = |as_str: fn(i32) -> Option<&'static str>| -> Vec<&'static str> {
        (0..).map_while(as_str).collect()
    };
    assert_eq!(
        names(|v| TaskView::try_from(v).ok().map(|e| e.as_str_name())),
        [
            "TASK_VIEW_UNSPECIFIED",
            "TASK_VIEW_DEFAULT",
            "TASK_VIEW_FULL",
            "TASK_VIEW_CURRENT_THRESHOLDS",
        ]
    );
    assert_eq!(
        names(|v| RunProfile::try_from(v).ok().map(|e| e.as_str_name())),
        [
            "RUN_PROFILE_UNSPECIFIED",
            "RUN_PROFILE_NORMAL",
            "RUN_PROFILE_CALIBRATION",
        ]
    );
    assert_eq!(
        names(|v| TaskKind::try_from(v).ok().map(|e| e.as_str_name())),
        ["TASK_KIND_UNSPECIFIED", "TASK_KIND_CLASSIFY"]
    );
    assert_eq!(
        names(|v| StepState::try_from(v).ok().map(|e| e.as_str_name())),
        [
            "STEP_STATE_UNSPECIFIED",
            "STEP_STATE_QUEUED",
            "STEP_STATE_RUNNING",
            "STEP_STATE_DONE",
            "STEP_STATE_FAILED",
            "STEP_STATE_SKIPPED",
            "STEP_STATE_CANCELLED",
        ]
    );
}

// ---------------------------------------------------------------------------
// Behavioral: the real Rust structs encode with the expected tags.
// ---------------------------------------------------------------------------

// protobuf wire types.
const VARINT: u64 = 0; // int32/64, uint32/64, bool, enum
const I64: u64 = 1; // double, fixed64
const LEN: u64 = 2; // string, bytes, embedded message, packed repeated
const I32: u64 = 5; // float, fixed32

/// Encode `msg` — which must have exactly ONE non-default field set — and return
/// the leading field key on the wire as `(field_number, wire_type)`. proto3 omits
/// default/zero fields, so the first varint emitted is that field's key:
/// `key = (field_number << 3) | wire_type`.
fn first_wire_tag<M: Message>(msg: &M) -> (u64, u64) {
    let mut buf = Vec::new();
    msg.encode(&mut buf).expect("encoding should not fail");
    assert!(
        !buf.is_empty(),
        "message encoded to zero bytes — set exactly one non-default field"
    );
    let mut key = 0u64;
    let mut shift = 0u32;
    for &b in &buf {
        key |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    (key >> 3, key & 0b111)
}

#[test]
fn wire_tags_cover_each_type() {
    // string (length-delimited), field 1
    assert_eq!(
        first_wire_tag(&GetTaskRequest {
            task_id: "x".into(),
            view: 0,
        }),
        (1, LEN)
    );
    // enum (varint), field 2
    assert_eq!(
        first_wire_tag(&GetTaskRequest {
            task_id: String::new(),
            view: ResultView::Full as i32,
        }),
        (2, VARINT)
    );

    // oneof arms carry their own field numbers: media #1, models #2, pipeline #3
    assert_eq!(
        first_wire_tag(&ClassifyRequest {
            input: Some(classify_request::Input::Media(Media::default())),
            ..Default::default()
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&ClassifyRequest {
            run: Some(classify_request::Run::Pipeline("p".into())),
            ..Default::default()
        }),
        (3, LEN)
    );
    assert_eq!(
        first_wire_tag(&ClassifyRequest {
            wait_seconds: 5,
            ..Default::default()
        }),
        (6, VARINT)
    );
    assert_eq!(
        first_wire_tag(&ClassifyRequest {
            expected_blake3: "ab".into(),
            ..Default::default()
        }),
        (9, LEN)
    );
    assert_eq!(
        first_wire_tag(&ClassifyRequest {
            expected_size: 5,
            ..Default::default()
        }),
        (10, VARINT)
    );
    assert_eq!(
        first_wire_tag(&ClassifyStreamInit {
            expected_blake3: "ab".into(),
            ..Default::default()
        }),
        (8, LEN)
    );
    assert_eq!(
        first_wire_tag(&ClassifyStreamInit {
            expected_size: 5,
            ..Default::default()
        }),
        (9, VARINT)
    );
    assert_eq!(
        first_wire_tag(&Media {
            source: Some(media::Source::Data(vec![1])),
            ..Default::default()
        }),
        (3, LEN)
    );

    // uint32 (varint) field 1 and float (32-bit) field 3 on Prediction
    assert_eq!(
        first_wire_tag(&Prediction {
            label: 7,
            ..Default::default()
        }),
        (1, VARINT)
    );
    assert_eq!(
        first_wire_tag(&Prediction {
            score: 1.5,
            ..Default::default()
        }),
        (3, I32)
    );

    // double (64-bit) field 2 on Sample
    assert_eq!(
        first_wire_tag(&Sample {
            start: 2.5,
            ..Default::default()
        }),
        (2, I64)
    );

    // bytes (length-delimited) field 2, via the ClassifyChunk oneof
    assert_eq!(
        first_wire_tag(&ClassifyChunk {
            payload: Some(classify_chunk::Payload::Data(vec![1, 2, 3])),
        }),
        (2, LEN)
    );

    // enum state on Task is field 2 (varint)
    assert_eq!(
        first_wire_tag(&Task {
            state: TaskState::Queued as i32,
            ..Default::default()
        }),
        (2, VARINT)
    );

    // repeated message (length-delimited) field 7 on ModelResult
    assert_eq!(
        first_wire_tag(&ModelResult {
            hashes: vec![PerceptualHash::default()],
            ..Default::default()
        }),
        (7, LEN)
    );
    // message field 8 on ModelResult, set even with both versions 0
    assert_eq!(
        first_wire_tag(&ModelResult {
            list_versions: Some(ListVersions::default()),
            ..Default::default()
        }),
        (8, LEN)
    );
    // bool (varint) field 9 and packed repeated uint32 field 10 on ModelResult
    assert_eq!(
        first_wire_tag(&ModelResult {
            triggered: true,
            ..Default::default()
        }),
        (9, VARINT)
    );
    assert_eq!(
        first_wire_tag(&ModelResult {
            triggered_labels: vec![1, 2],
            ..Default::default()
        }),
        (10, LEN)
    );
    assert_eq!(
        first_wire_tag(&ModelResult {
            low_quality: true,
            ..Default::default()
        }),
        (11, VARINT)
    );
    // string field 12 and repeated message field 13 on ModelResult
    assert_eq!(
        first_wire_tag(&ModelResult {
            config_revision: "cfg1:00".into(),
            ..Default::default()
        }),
        (12, LEN)
    );
    assert_eq!(
        first_wire_tag(&ModelResult {
            matches: vec![ListMatch::default()],
            ..Default::default()
        }),
        (13, LEN)
    );
    // string fields 14 and 15 on Task
    assert_eq!(
        first_wire_tag(&Task {
            stopped_by: "nsfw".into(),
            ..Default::default()
        }),
        (14, LEN)
    );
    assert_eq!(
        first_wire_tag(&Task {
            pipeline_revision: "pl1:00".into(),
            ..Default::default()
        }),
        (15, LEN)
    );
    // uint64 (varint) field 3 on ListHashesResponse
    assert_eq!(
        first_wire_tag(&ListHashesResponse {
            version: 9,
            ..Default::default()
        }),
        (3, VARINT)
    );

    // repeated string is NOT packed (only scalars-with-fixed-wire are): each
    // element is its own length-delimited field #1.
    assert_eq!(
        first_wire_tag(&ModelList {
            names: vec!["only".into()],
        }),
        (1, LEN)
    );
}

fn classification(label: u32, name: &str, score: f32) -> Classification {
    Classification {
        predictions: vec![Prediction {
            label,
            name: name.into(),
            score,
        }],
    }
}

#[test]
fn encoding_is_deterministic() {
    // Map entries are emitted in key order, so equal messages encode to equal
    // bytes regardless of insertion order — webhook signatures rely on this.
    let event = |pairs: &[(&str, &str)]| TaskEvent {
        r#type: TaskEventType::Finished as i32,
        task: Some(Task {
            id: "t".into(),
            metadata: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }),
        attempt: 1,
        sent_at: None,
    };
    let a = event(&[("zeta", "1"), ("alpha", "2"), ("mid", "3")]).encode_to_vec();
    let b = event(&[("mid", "3"), ("zeta", "1"), ("alpha", "2")]).encode_to_vec();
    assert_eq!(a, b);
    // Re-encoding a decoded message reproduces the bytes exactly.
    assert_eq!(TaskEvent::decode(&a[..]).unwrap().encode_to_vec(), a);
}

#[test]
fn full_task_round_trips() {
    // A completed task with a classification, a scan with a segment and
    // samples, and a failed model, plus every task-level field.
    let task = Task {
        id: "task-123".into(),
        state: TaskState::Completed as i32,
        error: None,
        results: vec![
            ModelResult {
                model: "vit".into(),
                state: ModelState::Completed as i32,
                error: None,
                output: Some(model_result::Output::Classification(classification(
                    3, "cat", 0.97,
                ))),
                hashes: vec![PerceptualHash {
                    hash: "ab".repeat(32),
                    quality: 87,
                    at: 0.0,
                }],
                list_versions: None,
                triggered: true,
                triggered_labels: vec![3],
                low_quality: false,
                config_revision: format!("cfg1:{}", "1".repeat(64)),
                matches: Vec::new(),
            },
            ModelResult {
                model: "nsfw".into(),
                state: ModelState::Completed as i32,
                error: None,
                output: Some(model_result::Output::Scan(Scan {
                    aggregated: Some(classification(1, "nsfw", 0.9)),
                    segments: vec![Segment {
                        label: 1,
                        name: "nsfw".into(),
                        start: 4.0,
                        end: 6.0,
                        peak: 0.9,
                        peak_at: 5.0,
                        samples: 3,
                        bound_start: 2.0,
                        bound_end: 8.0,
                    }],
                    samples: vec![Sample {
                        index: 0,
                        start: 5.0,
                        end: 5.0,
                        classification: Some(classification(1, "nsfw", 0.9)),
                    }],
                    sample_count: 1,
                })),
                hashes: vec![PerceptualHash {
                    hash: "cd".repeat(32),
                    quality: 64,
                    at: 5.0,
                }],
                list_versions: Some(ListVersions { min: 3, max: 4 }),
                triggered: true,
                triggered_labels: vec![1],
                low_quality: false,
                config_revision: format!("cfg1:{}", "2".repeat(64)),
                matches: vec![ListMatch {
                    hash: "ef".repeat(32),
                    category: 1,
                    distance: 7,
                    at: 5.0,
                }],
            },
            ModelResult {
                model: "siglip".into(),
                state: ModelState::Failed as i32,
                error: Some(Error {
                    kind: ErrorType::Inference as i32,
                    message: "model errored".into(),
                }),
                output: None,
                hashes: Vec::new(),
                list_versions: None,
                triggered: false,
                triggered_labels: Vec::new(),
                low_quality: false,
                config_revision: format!("cfg1:{}", "3".repeat(64)),
                matches: Vec::new(),
            },
        ],
        pipeline: "moderation".into(),
        metadata: BTreeMap::from([("ref".to_string(), "42".to_string())]),
        request_id: "r-1".into(),
        created_at: Some(Timestamp {
            seconds: 100,
            nanos: 0,
        }),
        updated_at: Some(Timestamp {
            seconds: 110,
            nanos: 0,
        }),
        finished_at: Some(Timestamp {
            seconds: 110,
            nanos: 0,
        }),
        progress: Some(Progress {
            models_total: 3,
            models_finished: 3,
        }),
        retries: 1,
        content_hash: "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262".into(),
        stopped_by: "nsfw".into(),
        pipeline_revision: format!("pl1:{}", "4".repeat(64)),
    };

    let decoded = Task::decode(&task.encode_to_vec()[..]).expect("decode");
    assert_eq!(
        task, decoded,
        "Task should survive an encode/decode round trip"
    );
}

#[test]
fn tasks_wire_tags_cover_each_type() {
    use v1::{
        classify_chunk, classify_request, classify_stream_init, source, unit, value, watch_event,
    };

    // ClassifyRequest: the plan oneof arms #1 and #2, then the plain fields.
    assert_eq!(
        first_wire_tag(&v1::ClassifyRequest {
            plan: Some(classify_request::Plan::PlanName("p".into())),
            ..Default::default()
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyRequest {
            plan: Some(classify_request::Plan::Models(ModelList::default())),
            ..Default::default()
        }),
        (2, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyRequest {
            source: Some(Source::default()),
            ..Default::default()
        }),
        (3, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyRequest {
            profile: RunProfile::Calibration as i32,
            ..Default::default()
        }),
        (4, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyRequest {
            wait_seconds: 5,
            ..Default::default()
        }),
        (6, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyRequest {
            metadata: BTreeMap::from([("k".to_string(), "v".to_string())]),
            ..Default::default()
        }),
        (7, LEN)
    );

    // Source: kind, the content oneof arms #2 to #4, and the checks.
    assert_eq!(
        first_wire_tag(&Source {
            kind: MediaKind::Image as i32,
            ..Default::default()
        }),
        (1, VARINT)
    );
    for (content, number) in [
        (source::Content::Url("u".into()), 2),
        (source::Content::Data(vec![1]), 3),
        (source::Content::Text("t".into()), 4),
    ] {
        assert_eq!(
            first_wire_tag(&Source {
                content: Some(content),
                ..Default::default()
            }),
            (number, LEN)
        );
    }
    assert_eq!(
        first_wire_tag(&Source {
            fallback_url: "u".into(),
            ..Default::default()
        }),
        (5, LEN)
    );
    assert_eq!(
        first_wire_tag(&Source {
            expected_blake3: vec![0; 32],
            ..Default::default()
        }),
        (6, LEN)
    );
    assert_eq!(
        first_wire_tag(&Source {
            expected_size: 5,
            ..Default::default()
        }),
        (7, VARINT)
    );

    // ClassifyStreamInit and ClassifyChunk.
    assert_eq!(
        first_wire_tag(&v1::ClassifyStreamInit {
            plan: Some(classify_stream_init::Plan::PlanName("p".into())),
            ..Default::default()
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyStreamInit {
            kind: MediaKind::Video as i32,
            ..Default::default()
        }),
        (3, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyStreamInit {
            expected_blake3: vec![0; 32],
            ..Default::default()
        }),
        (8, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyStreamInit {
            expected_size: 5,
            ..Default::default()
        }),
        (9, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyChunk {
            payload: Some(classify_chunk::Payload::Init(
                v1::ClassifyStreamInit::default()
            )),
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::ClassifyChunk {
            payload: Some(classify_chunk::Payload::Data(vec![1, 2, 3])),
        }),
        (2, LEN)
    );

    // The task requests and replies.
    assert_eq!(
        first_wire_tag(&v1::GetTaskRequest {
            task_id: "x".into(),
            view: 0,
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::GetTaskRequest {
            task_id: String::new(),
            view: TaskView::Full as i32,
        }),
        (2, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::WatchTaskRequest {
            task_id: String::new(),
            view: TaskView::CurrentThresholds as i32,
        }),
        (2, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::CancelTaskRequest {
            task_id: "x".into()
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::DeleteTaskRequest {
            task_id: "x".into()
        }),
        (1, LEN)
    );
    // Packed repeated enum, field 1.
    assert_eq!(
        first_wire_tag(&v1::ListTasksRequest {
            states: vec![TaskState::Queued as i32],
            ..Default::default()
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::ListTasksRequest {
            page_size: 10,
            ..Default::default()
        }),
        (4, VARINT)
    );
    assert_eq!(
        first_wire_tag(&ListTasksReply {
            next_page_token: "n".into(),
            ..Default::default()
        }),
        (2, LEN)
    );
    assert_eq!(
        first_wire_tag(&WatchEvent {
            event: Some(watch_event::Event::Progress(v1::Progress::default())),
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&WatchEvent {
            event: Some(watch_event::Event::Task(v1::Task::default())),
        }),
        (2, LEN)
    );

    // Task: the enums, the uint64 and the last field.
    assert_eq!(
        first_wire_tag(&v1::Task {
            kind: TaskKind::Classify as i32,
            ..Default::default()
        }),
        (2, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::Task {
            state: TaskState::Queued as i32,
            ..Default::default()
        }),
        (3, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::Task {
            results: vec![StepResult::default()],
            ..Default::default()
        }),
        (5, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::Task {
            stopped_by: "nsfw".into(),
            ..Default::default()
        }),
        (7, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::Task {
            threshold_version: 3,
            ..Default::default()
        }),
        (8, VARINT)
    );
    assert_eq!(
        first_wire_tag(&v1::Task {
            progress: Some(v1::Progress::default()),
            ..Default::default()
        }),
        (16, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::Progress {
            queue_position: 2,
            ..Default::default()
        }),
        (4, VARINT)
    );

    // Unit, StepResult and Value.
    assert_eq!(
        first_wire_tag(&Unit {
            kind: Some(unit::Kind::Part(0)),
        }),
        (1, VARINT)
    );
    assert_eq!(
        first_wire_tag(&StepResult {
            from: "ocr".into(),
            ..Default::default()
        }),
        (4, LEN)
    );
    assert_eq!(
        first_wire_tag(&StepResult {
            state: StepState::Done as i32,
            ..Default::default()
        }),
        (5, VARINT)
    );
    // Packed repeated uint32, field 7.
    assert_eq!(
        first_wire_tag(&StepResult {
            triggered: vec![1, 2],
            ..Default::default()
        }),
        (7, LEN)
    );
    assert_eq!(
        first_wire_tag(&StepResult {
            mr1: "mr1:00".into(),
            ..Default::default()
        }),
        (9, LEN)
    );
    assert_eq!(
        first_wire_tag(&StepResult {
            low_quality: true,
            ..Default::default()
        }),
        (11, VARINT)
    );
    assert_eq!(
        first_wire_tag(&StepResult {
            gated_by: "nsfw".into(),
            ..Default::default()
        }),
        (12, LEN)
    );
    for (output, number) in [
        (value::Output::Classification(Classification::default()), 1),
        (value::Output::Scan(Scan::default()), 2),
        (value::Output::Text(TextOutput::default()), 3),
    ] {
        assert_eq!(
            first_wire_tag(&Value {
                output: Some(output),
                ..Default::default()
            }),
            (number, LEN)
        );
    }
    assert_eq!(
        first_wire_tag(&Value {
            list_versions: Some(ListVersions::default()),
            ..Default::default()
        }),
        (5, LEN)
    );
    assert_eq!(
        first_wire_tag(&Value {
            matches: vec![ListMatch::default()],
            ..Default::default()
        }),
        (6, LEN)
    );

    // The catalog.
    assert!(CatalogRequest {}.encode_to_vec().is_empty());
    assert_eq!(
        first_wire_tag(&CatalogReply {
            models: vec![CatalogModel::default()],
        }),
        (1, LEN)
    );
    assert_eq!(
        first_wire_tag(&CatalogModel {
            modality: MediaKind::Text as i32,
            ..Default::default()
        }),
        (3, VARINT)
    );
    assert_eq!(
        first_wire_tag(&CatalogModel {
            labels_pending: true,
            ..Default::default()
        }),
        (5, VARINT)
    );
    assert_eq!(
        first_wire_tag(&CatalogModel {
            device: "metal:0".into(),
            ..Default::default()
        }),
        (8, LEN)
    );
    assert_eq!(
        first_wire_tag(&v1::Label {
            id: 7,
            ..Default::default()
        }),
        (1, VARINT)
    );
}

/// A completed Classify task: a classification with a pdq hash, a scan with
/// list matches, OCR text, a failed step, a skipped step, and every task-level
/// field.
fn populated_task() -> v1::Task {
    let done = |step: &str, value: Value, triggered: Vec<u32>| StepResult {
        unit: Some(Unit {
            kind: Some(v1::unit::Kind::Part(0)),
        }),
        step: step.into(),
        model: step.into(),
        state: StepState::Done as i32,
        value: Some(value),
        triggered,
        mr1: format!("mr1:{}", "1".repeat(64)),
        ..Default::default()
    };
    v1::Task {
        id: "task-123".into(),
        kind: TaskKind::Classify as i32,
        state: TaskState::Completed as i32,
        revision: format!("pl1:{}", "4".repeat(64)),
        results: vec![
            done(
                "vit",
                Value {
                    output: Some(v1::value::Output::Classification(classification(
                        3, "cat", 0.97,
                    ))),
                    hashes: vec![PerceptualHash {
                        hash: "ab".repeat(32),
                        quality: 87,
                        at: 0.0,
                    }],
                    ..Default::default()
                },
                vec![3],
            ),
            StepResult {
                segments: vec![Segment {
                    label: 1,
                    name: "nsfw".into(),
                    start: 4.0,
                    end: 6.0,
                    peak: 0.9,
                    peak_at: 5.0,
                    samples: 3,
                    bound_start: 2.0,
                    bound_end: 8.0,
                }],
                ..done(
                    "nsfw",
                    Value {
                        output: Some(v1::value::Output::Scan(Scan {
                            aggregated: Some(classification(1, "nsfw", 0.9)),
                            segments: Vec::new(),
                            samples: vec![Sample {
                                index: 0,
                                start: 5.0,
                                end: 5.0,
                                classification: Some(classification(1, "nsfw", 0.9)),
                            }],
                            sample_count: 1,
                        })),
                        hashes: Vec::new(),
                        list_versions: Some(ListVersions { min: 3, max: 4 }),
                        matches: vec![ListMatch {
                            hash: "ef".repeat(32),
                            category: 1,
                            distance: 7,
                            at: 5.0,
                        }],
                    },
                    vec![1],
                )
            },
            done(
                "ocr",
                Value {
                    output: Some(v1::value::Output::Text(TextOutput {
                        text: "hello".into(),
                        language: "en".into(),
                        parts: vec![TimedText {
                            start: 1.0,
                            end: 2.0,
                            text: "hello".into(),
                        }],
                    })),
                    ..Default::default()
                },
                Vec::new(),
            ),
            StepResult {
                unit: Some(Unit {
                    kind: Some(v1::unit::Kind::Part(0)),
                }),
                step: "ocr_text".into(),
                model: "bert".into(),
                from: "ocr".into(),
                state: StepState::Failed as i32,
                error: Some(Error {
                    kind: ErrorType::Inference as i32,
                    message: "model errored".into(),
                }),
                ..Default::default()
            },
            StepResult {
                step: "siglip".into(),
                model: "siglip".into(),
                state: StepState::Skipped as i32,
                gated_by: "nsfw".into(),
                low_quality: true,
                ..Default::default()
            },
        ],
        stopped_by: "nsfw".into(),
        threshold_version: 2,
        metadata: BTreeMap::from([
            ("ref".to_string(), "42".to_string()),
            ("source".to_string(), "upload".to_string()),
        ]),
        request_id: "r-1".into(),
        error: None,
        attempts: 1,
        created_at: Some(Timestamp {
            seconds: 100,
            nanos: 0,
        }),
        updated_at: Some(Timestamp {
            seconds: 110,
            nanos: 5,
        }),
        finished_at: Some(Timestamp {
            seconds: 110,
            nanos: 5,
        }),
        progress: Some(v1::Progress {
            state: TaskState::Completed as i32,
            steps_done: 5,
            steps_total: 5,
            queue_position: 0,
        }),
    }
}

#[test]
fn a_populated_tasks_task_round_trips() {
    let task = populated_task();
    let decoded = v1::Task::decode(&task.encode_to_vec()[..]).expect("decode");
    assert_eq!(task, decoded);
}

#[test]
fn a_populated_tasks_task_encodes_deterministically() {
    // Equal tasks encode to equal bytes, and re-encoding a decoded task or
    // Watch event reproduces them exactly.
    let task = populated_task();
    let bytes = task.encode_to_vec();
    assert_eq!(bytes, populated_task().encode_to_vec());
    assert_eq!(
        v1::Task::decode(&bytes[..])
            .expect("decode")
            .encode_to_vec(),
        bytes
    );
    let event = WatchEvent {
        event: Some(v1::watch_event::Event::Task(task)),
    };
    let event_bytes = event.encode_to_vec();
    assert_eq!(
        WatchEvent::decode(&event_bytes[..])
            .expect("decode")
            .encode_to_vec(),
        event_bytes
    );
}
