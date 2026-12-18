use std::collections::BTreeMap;

use apollo_domain as dom;
use apollo_engine::{Catalog, Run, TaskCursor, TaskHashes};
use apollo_proto as pb;

use super::blocklist::{DEFAULT_HASH_PAGE, MAX_HASH_BATCH, MAX_HASH_PAGE, MAX_REFERENCE};
use super::task_query::MAX_PAGE_SIZE;
use super::{
    Source, TaskHashesWrite, View, catalog_to_proto, check_metadata, classify_run, expected_blake3,
    hash_page, hash_page_to_proto, hashes_from_proto, list_name, page_token, removal_reference,
    removals_from_proto, request_id, task_query, task_to_proto, wait_seconds,
};

fn media(
    kind: pb::MediaKind, source: pb::legacy::media::Source, fallback: &str,
) -> Option<pb::legacy::Media> {
    Some(pb::legacy::Media {
        kind: kind as i32,
        source: Some(source),
        fallback_url: fallback.into(),
    })
}

#[test]
fn media_urls_map_to_inputs_by_kind() {
    use pb::legacy::media::Source as S;
    let image = Source::from_media(media(
        pb::MediaKind::Image,
        S::Url("http://x/cat.jpg".into()),
        "file:///cat.jpg",
    ))
    .unwrap();
    assert_eq!(
        image,
        Source::Input(dom::Input::Image(dom::Url {
            main: "http://x/cat.jpg".into(),
            fallback: Some("file:///cat.jpg".into()),
        }))
    );
    let video = Source::from_media(media(pb::MediaKind::Video, S::Url("v".into()), "")).unwrap();
    assert!(matches!(
        video,
        Source::Input(dom::Input::Video(dom::Url { fallback: None, .. }))
    ));
    let data = Source::from_media(media(pb::MediaKind::Video, S::Data(vec![1, 2]), "")).unwrap();
    assert_eq!(
        data,
        Source::Data {
            kind: dom::MediaKind::Video,
            bytes: vec![1, 2]
        }
    );
}

#[test]
fn text_comes_inline_or_as_data_but_not_from_a_url() {
    use pb::legacy::classify_request::Input;
    use pb::legacy::media::Source as S;
    assert_eq!(
        Source::from_classify_input(Some(Input::Text("hello".into()))),
        Ok(Source::Input(dom::Input::Text("hello".into())))
    );
    assert!(Source::from_classify_input(Some(Input::Text(String::new()))).is_err());
    assert!(Source::from_classify_input(None).is_err());
    let data = Source::from_media(media(pb::MediaKind::Text, S::Data(b"hi".to_vec()), "")).unwrap();
    assert_eq!(
        data,
        Source::Data {
            kind: dom::MediaKind::Text,
            bytes: b"hi".to_vec()
        }
    );
    let err = Source::from_media(media(
        pb::MediaKind::Text,
        S::Url("https://x/a.txt".into()),
        "",
    ))
    .unwrap_err();
    assert!(err.contains("cannot come from a `url`"), "{err}");
}

#[test]
fn incomplete_media_is_rejected() {
    use pb::legacy::media::Source as S;
    assert!(Source::from_media(None).is_err());
    assert!(Source::from_media(media(pb::MediaKind::Unspecified, S::Url("u".into()), "")).is_err());
    assert!(Source::from_media(media(pb::MediaKind::Image, S::Url(String::new()), "")).is_err());
    assert!(Source::from_media(media(pb::MediaKind::Image, S::Data(Vec::new()), "")).is_err());
    assert!(Source::from_media(media(pb::MediaKind::Image, S::Data(vec![1]), "x")).is_err());
}

#[test]
fn run_needs_models_or_a_pipeline() {
    use pb::legacy::classify_request::Run as R;
    assert_eq!(
        classify_run(Some(R::Models(pb::ModelList {
            names: vec!["a".into(), "b".into()]
        }))),
        Ok(Run::Models(vec!["a".into(), "b".into()]))
    );
    assert_eq!(
        classify_run(Some(R::Pipeline("p".into()))),
        Ok(Run::Pipeline("p".into()))
    );
    assert!(classify_run(None).is_err());
    assert!(classify_run(Some(R::Models(pb::ModelList::default()))).is_err());
    assert!(classify_run(Some(R::Pipeline(String::new()))).is_err());
}

#[test]
fn metadata_limits_are_enforced() {
    let ok: BTreeMap<String, String> = [("ref".to_string(), "42".to_string())].into();
    assert!(check_metadata(&ok).is_ok());
    let many: BTreeMap<String, String> =
        (0..17).map(|i| (format!("k{i}"), String::new())).collect();
    assert!(check_metadata(&many).is_err());
    let long_key: BTreeMap<String, String> = [("k".repeat(65), String::new())].into();
    assert!(check_metadata(&long_key).is_err());
    let long_value: BTreeMap<String, String> = [("k".into(), "v".repeat(513))].into();
    assert!(check_metadata(&long_value).is_err());
    assert!(wait_seconds(300).is_ok() && wait_seconds(301).is_err());
    assert_eq!(request_id(String::new()), Ok(None));
    assert!(request_id("r".repeat(129)).is_err());
}

#[test]
fn expected_hashes_are_64_hex_digits_in_either_case() {
    assert_eq!(expected_blake3(""), Ok(None));
    let upper = "AF1349B9F5F9A1A6A0404DEA36DCC9499BCB25C9ADC112B7CC9A93CAE41F3262";
    assert_eq!(expected_blake3(upper), Ok(Some(upper.to_ascii_lowercase())));
    for bad in [
        &upper[..63],
        &format!("{upper}0"),
        &format!("{}g", &upper[..63]),
    ] {
        assert!(expected_blake3(bad).is_err(), "{bad}");
    }
    // Not a hex string of another length in disguise.
    assert!(expected_blake3(&format!("{}é", &upper[..62])).is_err());
}

#[test]
fn page_tokens_round_trip() {
    let cursor = TaskCursor {
        created_at: 1_760_000_000,
        id: "6d1c-..".into(),
    };
    let query = task_query(
        &pb::legacy::ListTasksRequest {
            page_token: page_token(&cursor),
            page_size: 9999,
            states: vec![pb::TaskState::Failed as i32],
            ..Default::default()
        },
        Some(Some("alice".into())),
    )
    .unwrap();
    assert_eq!(query.after, Some(cursor));
    assert_eq!(query.limit, MAX_PAGE_SIZE);
    assert_eq!(query.states, [dom::TaskState::Failed]);
    assert_eq!(query.owner, Some(Some("alice".into())));
    let bad = pb::legacy::ListTasksRequest {
        page_token: "nope".into(),
        ..Default::default()
    };
    assert!(task_query(&bad, None).is_err());
}

fn scan() -> dom::ModelOutput {
    let frame = |index, t, score| {
        dom::Sample::frame(
            index,
            t,
            dom::Classification::new(vec![dom::Prediction::new(1, "nsfw", score)]),
        )
    };
    dom::ModelOutput::Scan(dom::Scan {
        aggregated: dom::Classification::new(vec![dom::Prediction::new(1, "nsfw", 0.9)]),
        segments: vec![dom::Segment {
            label: 1,
            name: "nsfw".into(),
            start: 2.0,
            end: 2.0,
            peak: 0.9,
            peak_at: 2.0,
            samples: 1,
            bound_start: 1.0,
            bound_end: 3.0,
        }],
        samples: vec![frame(0, 1.0, 0.1), frame(1, 2.0, 0.9), frame(2, 3.0, 0.2)],
    })
}

fn task(state: dom::TaskState, results: Vec<(&str, dom::ModelResult)>) -> dom::Task {
    let mut item = dom::Item::new(
        dom::Input::Image(dom::Url {
            main: "u".into(),
            fallback: None,
        }),
        vec!["nsfw".into(), "general".into(), "extra".into()],
        Some("moderation".into()),
    );
    item.results = results
        .into_iter()
        .map(|(m, r)| (m.to_string(), r))
        .collect();
    let mut task = dom::Task::new("t1", vec![item], None);
    task.state = state;
    task.metadata = [("ref".to_string(), "42".to_string())].into();
    task.request_id = Some("r1".into());
    task.created_at = 100;
    task.updated_at = 105;
    task
}

#[test]
fn results_come_in_run_order_with_explicit_states() {
    let t = task(
        dom::TaskState::Processing,
        vec![
            ("general", dom::ModelResult::processing()),
            ("nsfw", dom::ModelResult::done(scan())),
        ],
    );
    let pt = task_to_proto(t, View::Summary);
    assert_eq!(pt.state(), pb::TaskState::Processing);
    assert_eq!(pt.pipeline, "moderation");
    assert_eq!(pt.metadata["ref"], "42");
    assert_eq!(pt.request_id, "r1");
    assert_eq!(pt.created_at.unwrap().seconds, 100);
    assert!(pt.finished_at.is_none());
    let order: Vec<(&str, pb::legacy::ModelState)> = pt
        .results
        .iter()
        .map(|r| (r.model.as_str(), r.state()))
        .collect();
    assert_eq!(
        order,
        [
            ("nsfw", pb::legacy::ModelState::Completed),
            ("general", pb::legacy::ModelState::Processing),
            ("extra", pb::legacy::ModelState::Queued),
        ]
    );
    let progress = pt.progress.unwrap();
    assert_eq!((progress.models_total, progress.models_finished), (3, 1));

    // SUMMARY leaves the samples out but keeps their count and the segments.
    let Some(pb::legacy::model_result::Output::Scan(s)) = &pt.results[0].output else {
        panic!("expected a scan");
    };
    assert!(s.samples.is_empty());
    assert_eq!(s.sample_count, 3);
    assert_eq!(s.segments[0].name, "nsfw");
    assert_eq!(s.aggregated.as_ref().unwrap().predictions[0].name, "nsfw");
    assert!(pt.results[0].hashes.is_empty());
}

#[test]
fn results_say_what_fired_and_the_task_whose_gate_stopped_it() {
    let mut fired = dom::ModelResult::done(scan());
    fired.triggered_labels = vec![1, 4];
    let mut unreadable = dom::ModelResult::done(dom::ModelOutput::Classification(
        dom::Classification::new(Vec::new()),
    ));
    unreadable.low_quality = true;
    for view in [View::Summary, View::Full] {
        let mut t = task(
            dom::TaskState::Completed,
            vec![
                ("nsfw", fired.clone()),
                ("general", unreadable.clone()),
                ("extra", dom::ModelResult::skipped()),
            ],
        );
        t.items[0].stopped_by = Some("nsfw".into());
        let pt = task_to_proto(t, view);
        assert_eq!(pt.stopped_by, "nsfw");
        let got: Vec<(bool, Vec<u32>, bool)> = pt
            .results
            .iter()
            .map(|r| (r.triggered, r.triggered_labels.clone(), r.low_quality))
            .collect();
        assert_eq!(
            got,
            [
                (true, vec![1, 4], false),
                (false, vec![], true),
                (false, vec![], false),
            ],
            "{view:?}"
        );
    }
    // Only a completed result reports what fired; no gate, no name.
    let mut stale = fired;
    stale.state = dom::ModelState::Failed;
    let pt = task_to_proto(
        task(dom::TaskState::Completed, vec![("nsfw", stale)]),
        View::Summary,
    );
    assert!(!pt.results[0].triggered && pt.results[0].triggered_labels.is_empty());
    assert_eq!(pt.stopped_by, "");
}

#[test]
fn results_carry_their_config_revision_and_the_task_its_pipeline_revision() {
    let revised = |mut r: dom::ModelResult, revision: &str| {
        r.config_revision = Some(revision.into());
        r
    };
    let mut t = task(
        dom::TaskState::Completed,
        vec![
            ("nsfw", revised(dom::ModelResult::done(scan()), "cfg1:a")),
            (
                "general",
                revised(
                    dom::ModelResult::failed(dom::TaskError::internal("boom")),
                    "cfg1:b",
                ),
            ),
            // A result still running reports none, whatever is stored.
            ("extra", revised(dom::ModelResult::processing(), "cfg1:c")),
        ],
    );
    t.items[0].pipeline_revision = Some("pl1:p".into());
    for view in [View::Summary, View::Full] {
        let pt = task_to_proto(t.clone(), view);
        assert_eq!(pt.pipeline_revision, "pl1:p");
        let got: Vec<&str> = pt
            .results
            .iter()
            .map(|r| r.config_revision.as_str())
            .collect();
        assert_eq!(got, ["cfg1:a", "cfg1:b", ""], "{view:?}");
    }
    // None recorded: empty.
    let pt = task_to_proto(
        task(
            dom::TaskState::Completed,
            vec![("nsfw", dom::ModelResult::done(scan()))],
        ),
        View::Summary,
    );
    assert_eq!(pt.results[0].config_revision, "");
    assert_eq!(pt.pipeline_revision, "");
}

#[test]
fn the_catalog_carries_the_current_revisions() {
    let catalog = Catalog {
        models: vec![apollo_engine::ModelInfo {
            name: "nsfw".into(),
            architecture: dom::Architecture::Vit,
            repo: "org/nsfw".into(),
            accepts: vec![dom::MediaKind::Image],
            output: dom::OutputKind::Classification,
            enabled: true,
            loaded: false,
            labels: Vec::new(),
            trigger: None,
            video_strategy: None,
            config_revision: Some("cfg1:a".into()),
        }],
        pipelines: vec![apollo_engine::PipelineInfo {
            name: "moderation".into(),
            steps: Vec::new(),
            revision: "pl1:p".into(),
        }],
    };
    let mut disabled = catalog.clone();
    disabled.models[0].enabled = false;
    disabled.models[0].config_revision = None;
    let resp = catalog_to_proto(catalog);
    assert_eq!(resp.models[0].config_revision, "cfg1:a");
    assert_eq!(resp.pipelines[0].revision, "pl1:p");
    assert_eq!(catalog_to_proto(disabled).models[0].config_revision, "");
}

#[test]
fn hashes_come_with_the_result_in_every_view() {
    let hash = |at| dom::PerceptualHash {
        hash: "ab".repeat(32),
        quality: 80,
        at,
    };
    let mut image = dom::Classification::new(vec![dom::Prediction::new(1, "known", 1.0)]);
    image.hashes = vec![hash(0.0)];
    let dom::ModelOutput::Scan(mut video) = scan() else {
        unreachable!()
    };
    video.aggregated.hashes = vec![hash(1.0), hash(3.0)];
    // A sample's own hash is not returned.
    video.samples[0].classification.hashes = vec![hash(1.0)];
    for view in [View::Summary, View::Full] {
        let t = task(
            dom::TaskState::Completed,
            vec![
                (
                    "nsfw",
                    dom::ModelResult::done(dom::ModelOutput::Classification(image.clone())),
                ),
                (
                    "general",
                    dom::ModelResult::done(dom::ModelOutput::Scan(video.clone())),
                ),
            ],
        );
        let pt = task_to_proto(t, view);
        let got = |i: usize| -> Vec<(String, u32, f64)> {
            pt.results[i]
                .hashes
                .iter()
                .map(|h| (h.hash.clone(), h.quality, h.at))
                .collect()
        };
        assert_eq!(got(0), [("ab".repeat(32), 80, 0.0)], "{view:?}");
        assert_eq!(
            got(1),
            [("ab".repeat(32), 80, 1.0), ("ab".repeat(32), 80, 3.0)],
            "{view:?}"
        );
        assert!(pt.results[2].hashes.is_empty());
    }
}

#[test]
fn a_completed_result_names_the_list_entries_it_matched_in_every_view() {
    let m = |hash: &str, category, distance, at| dom::ListMatch {
        hash: hash.repeat(32),
        category,
        distance,
        at,
    };
    let mut image = dom::Classification::new(vec![dom::Prediction::new(1, "known", 1.0)]);
    image.matches = vec![m("ab", 1, 0, 0.0), m("cd", 2, 7, 0.0)];
    let dom::ModelOutput::Scan(mut video) = scan() else {
        unreachable!()
    };
    video.aggregated.matches = vec![m("ef", 1, 3, 2.0)];
    // A sample's own matches are not returned.
    video.samples[0].classification.matches = vec![m("01", 1, 9, 0.0)];
    // Not finished: none, whatever it holds.
    let mut running = dom::ModelResult::done(dom::ModelOutput::Classification(image.clone()));
    running.state = dom::ModelState::Processing;
    for view in [View::Summary, View::Full] {
        let t = task(
            dom::TaskState::Processing,
            vec![
                (
                    "nsfw",
                    dom::ModelResult::done(dom::ModelOutput::Classification(image.clone())),
                ),
                (
                    "general",
                    dom::ModelResult::done(dom::ModelOutput::Scan(video.clone())),
                ),
                ("extra", running.clone()),
            ],
        );
        let pt = task_to_proto(t, view);
        let got = |i: usize| -> Vec<(String, u32, u32, f64)> {
            pt.results[i]
                .matches
                .iter()
                .map(|m| (m.hash.clone(), m.category, m.distance, m.at))
                .collect()
        };
        assert_eq!(
            got(0),
            [("ab".repeat(32), 1, 0, 0.0), ("cd".repeat(32), 2, 7, 0.0)],
            "{view:?}"
        );
        assert_eq!(got(1), [("ef".repeat(32), 1, 3, 2.0)], "{view:?}");
        assert!(got(2).is_empty(), "{view:?}");
    }
}

#[test]
fn results_carry_the_list_versions_they_were_matched_against() {
    let mut image = dom::Classification::new(Vec::new());
    image.list_version = Some(4);
    // A resumed scan's frames may span versions; its aggregate has none.
    let dom::ModelOutput::Scan(mut video) = scan() else {
        unreachable!()
    };
    for (sample, version) in video.samples.iter_mut().zip([5, 3, 5]) {
        sample.classification.list_version = Some(version);
    }
    for view in [View::Summary, View::Full] {
        let t = task(
            dom::TaskState::Completed,
            vec![
                (
                    "nsfw",
                    dom::ModelResult::done(dom::ModelOutput::Classification(image.clone())),
                ),
                (
                    "general",
                    dom::ModelResult::done(dom::ModelOutput::Scan(video.clone())),
                ),
                ("extra", dom::ModelResult::done(scan())),
            ],
        );
        let pt = task_to_proto(t, view);
        let versions = |i: usize| pt.results[i].list_versions.map(|v| (v.min, v.max));
        assert_eq!(versions(0), Some((4, 4)), "{view:?}");
        assert_eq!(versions(1), Some((3, 5)), "{view:?}");
        assert_eq!(versions(2), None, "{view:?}");
    }
}

#[test]
fn blocklist_writes_are_normalized_and_bounded() {
    let entry = |hash: &str, reference: &str| pb::BlockedHash {
        hash: hash.into(),
        category: 1,
        reference: reference.into(),
    };
    let lower = "0123456789abcdef".repeat(4);
    let other = "ab".repeat(32);
    let adds = hashes_from_proto(vec![
        entry(&lower.to_uppercase(), "case 7"),
        entry(&other, ""),
    ])
    .unwrap();
    assert_eq!(
        adds,
        [
            dom::BlockedHash {
                hash: lower.clone(),
                category: 1,
                reference: Some("case 7".into()),
            },
            dom::BlockedHash {
                hash: other.clone(),
                category: 1,
                reference: None,
            },
        ]
    );
    assert_eq!(
        removals_from_proto(&[lower.to_uppercase(), other.clone()]).unwrap(),
        [lower.clone(), other.clone()]
    );

    let many = |n: usize| (0..n).map(|i| format!("{i:064x}")).collect::<Vec<_>>();
    assert_eq!(
        removals_from_proto(&many(MAX_HASH_BATCH)).unwrap().len(),
        MAX_HASH_BATCH
    );
    for (adds, needle) in [
        (vec![], "`hashes` is empty"),
        (vec![entry("abc", "")], "hashes[0] is not a PDQ hash"),
        (
            vec![entry(&other, ""), entry(&other.to_uppercase(), "")],
            "hashes[1] repeats an earlier hash",
        ),
        (
            vec![entry(&other, &"r".repeat(MAX_REFERENCE + 1))],
            "hashes[0]: `reference` is over 256 bytes",
        ),
        (
            many(MAX_HASH_BATCH + 1)
                .iter()
                .map(|h| entry(h, ""))
                .collect(),
            "5001 hashes in one call; send at most 5000",
        ),
    ] {
        let err = hashes_from_proto(adds).unwrap_err();
        assert!(err.contains(needle), "{err}");
        // Errors name a hash by its place, never by the hash.
        assert!(!err.contains(&other), "{err}");
    }
    let err = removals_from_proto(&[lower.clone(), lower.to_uppercase()]).unwrap_err();
    assert_eq!(err, "hashes[1] repeats an earlier hash");
    assert!(hashes_from_proto(vec![entry(&other, &"r".repeat(MAX_REFERENCE))]).is_ok());

    assert_eq!(list_name("").unwrap_err(), "`list` is empty");
    assert_eq!(list_name("my-list").unwrap().as_str(), "my-list");
    for name in ["my list", &"l".repeat(65)] {
        assert_eq!(
            list_name(name).unwrap_err(),
            "`list`: use 1 to 64 letters, digits, `.`, `_` or `-`"
        );
    }
}

#[test]
fn blocklist_writes_by_reference_and_from_a_task_are_checked() {
    assert_eq!(removal_reference("case 7".into()).unwrap(), "case 7");
    assert_eq!(
        removal_reference(String::new()).unwrap_err(),
        "`reference` is empty"
    );
    assert!(removal_reference("r".repeat(MAX_REFERENCE)).is_ok());
    assert_eq!(
        removal_reference("r".repeat(MAX_REFERENCE + 1)).unwrap_err(),
        "`reference` is over 256 bytes"
    );

    let hash = "ab".repeat(32);
    let req = |f: &dyn Fn(&mut pb::AddTaskHashesRequest)| {
        let mut r = pb::AddTaskHashesRequest {
            list: "known".into(),
            task_id: "t".into(),
            category: 2,
            ..Default::default()
        };
        f(&mut r);
        TaskHashesWrite::try_from(r)
    };
    // Empty fields select everything, with no reference.
    assert_eq!(
        req(&|_| {}).unwrap(),
        TaskHashesWrite {
            list: "known".parse().unwrap(),
            task_id: "t".into(),
            category: 2,
            reference: None,
            pick: TaskHashes::default(),
        }
    );
    let full = req(&|r| {
        r.reference = "case 7".into();
        r.model = "hash".into();
        r.hashes = vec![hash.to_uppercase()];
        r.from = 1.5;
        r.to = 1.5;
    })
    .unwrap();
    assert_eq!(full.reference.as_deref(), Some("case 7"));
    assert_eq!(
        full.pick,
        TaskHashes {
            model: Some("hash".into()),
            hashes: vec![hash.clone()],
            between: Some((1.5, 1.5)),
        }
    );
    // `to` alone is a range from the start.
    assert_eq!(req(&|r| r.to = 3.0).unwrap().pick.between, Some((0.0, 3.0)));

    for (f, needle) in [
        (
            &(|r: &mut pb::AddTaskHashesRequest| r.list.clear())
                as &dyn Fn(&mut pb::AddTaskHashesRequest),
            "`list` is empty",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.reference = "r".repeat(MAX_REFERENCE + 1),
            "`reference` is over 256 bytes",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.hashes = vec![hash.clone(), "x".into()],
            "hashes[1] is not a PDQ hash",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| {
                r.hashes = vec![hash.clone(), hash.to_uppercase()];
            },
            "hashes[1] repeats an earlier hash",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| {
                r.hashes = (0..=MAX_HASH_BATCH).map(|i| format!("{i:064x}")).collect();
            },
            "5001 hashes in one call",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| {
                r.from = 5.0;
                r.to = 1.0;
            },
            "0 <= from <= to",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.from = -1.0,
            "0 <= from <= to",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.to = f64::INFINITY,
            "0 <= from <= to",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.to = f64::NAN,
            "0 <= from <= to",
        ),
    ] {
        let err = req(f).unwrap_err();
        assert!(err.contains(needle), "{err}");
        assert!(!err.contains(&hash), "{err}");
    }
}

#[test]
fn hash_pages_start_after_their_token() {
    let hash = "ab".repeat(32);
    assert_eq!(hash_page("", 0).unwrap(), (None, DEFAULT_HASH_PAGE));
    assert_eq!(hash_page("", 9_999).unwrap(), (None, MAX_HASH_PAGE));
    assert_eq!(
        hash_page(&hash.to_uppercase(), 2).unwrap(),
        (Some(hash.parse().unwrap()), 2)
    );
    assert_eq!(hash_page("nope", 2).unwrap_err(), "invalid `page_token`");

    let entry = |n: u8| dom::BlockedHash {
        hash: format!("{n:02x}").repeat(32),
        category: 1,
        reference: None,
    };
    // A page read one entry long says another follows.
    let page = hash_page_to_proto(vec![entry(1), entry(2), entry(3)], 2, 7);
    assert_eq!(page.hashes.len(), 2);
    assert_eq!(page.next_page_token, entry(2).hash);
    assert_eq!(page.version, 7);
    let last = hash_page_to_proto(vec![entry(3)], 2, 7);
    assert_eq!(last.hashes[0].hash, entry(3).hash);
    assert!(last.next_page_token.is_empty());
}

#[test]
fn the_full_view_includes_samples() {
    let t = task(
        dom::TaskState::Completed,
        vec![("nsfw", dom::ModelResult::done(scan()))],
    );
    let pt = task_to_proto(t, View::Full);
    let Some(pb::legacy::model_result::Output::Scan(s)) = &pt.results[0].output else {
        panic!("expected a scan");
    };
    let times: Vec<(f64, f64)> = s.samples.iter().map(|x| (x.start, x.end)).collect();
    assert_eq!(times, [(1.0, 1.0), (2.0, 2.0), (3.0, 3.0)]);
}

#[test]
fn a_failed_task_carries_its_error() {
    let mut t = task(dom::TaskState::Failed, vec![]);
    t.items[0].state = dom::ItemState::Failed;
    t.items[0].error = Some(dom::TaskError::fetch("unreachable"));
    t.finished_at = Some(110);
    let pt = task_to_proto(t, View::Summary);
    assert_eq!(pt.state(), pb::TaskState::Failed);
    let err = pt.error.unwrap();
    assert_eq!(
        (err.kind(), err.message.as_str()),
        (pb::ErrorType::Fetch, "unreachable")
    );
    assert_eq!(pt.finished_at.unwrap().seconds, 110);
}

#[test]
fn a_tombstone_is_deleted_with_nothing_but_its_key_and_times() {
    let mut t = dom::Task::new("gone", Vec::new(), Some("alice".into()));
    t.state = dom::TaskState::Deleted;
    t.request_id = Some("order-1".into());
    t.created_at = 100;
    t.updated_at = 120;
    let pt = task_to_proto(t, View::Full);
    assert_eq!(
        pt,
        pb::legacy::Task {
            id: "gone".into(),
            state: pb::TaskState::Deleted as i32,
            request_id: "order-1".into(),
            created_at: Some(pb::Timestamp {
                seconds: 100,
                nanos: 0
            }),
            updated_at: Some(pb::Timestamp {
                seconds: 120,
                nanos: 0
            }),
            ..Default::default()
        }
    );
    // ListTasks takes DELETED as a filter.
    let query = task_query(
        &pb::legacy::ListTasksRequest {
            states: vec![pb::TaskState::Deleted as i32],
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(query.states, [dom::TaskState::Deleted]);
}

#[test]
fn a_retrying_task_is_processing_without_an_error() {
    let mut t = task(dom::TaskState::Processing, vec![]);
    t.items[0].state = dom::ItemState::Retrying;
    t.items[0].error = Some(dom::TaskError::fetch("connection refused"));
    t.items[0].retries = 2;
    let pt = task_to_proto(t, View::Summary);
    assert_eq!(pt.state(), pb::TaskState::Processing);
    assert!(pt.error.is_none());
    assert_eq!(pt.retries, 2);
}

#[test]
fn unfinished_models_of_a_cancelled_task_are_cancelled() {
    let t = task(
        dom::TaskState::Cancelled,
        vec![
            ("nsfw", dom::ModelResult::done(scan())),
            ("general", dom::ModelResult::processing()),
        ],
    );
    let states: Vec<pb::legacy::ModelState> = task_to_proto(t, View::Summary)
        .results
        .iter()
        .map(apollo_proto::legacy::ModelResult::state)
        .collect();
    assert_eq!(
        states,
        [
            pb::legacy::ModelState::Completed,
            pb::legacy::ModelState::Cancelled,
            pb::legacy::ModelState::Cancelled
        ]
    );
}
