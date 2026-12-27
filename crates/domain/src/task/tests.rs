use super::{
    Basis, ErrorKind, Input, MediaKind, Progress, RedactedSource, RequestKey, RunProfile,
    SkipReason, StepResult, StepState, Task, TaskError, TaskKind, TaskState, Url, WorkClass,
};
use crate::judgement::{Coverage, JudgedLabel, JudgedSet, Judgement, SetAbout, SetKind};
use crate::plan::{StepName, ValueRef};
use crate::slot::{Slot, Unit};
use crate::value::{TextOutput, Value};

fn redacted(source: &str) -> String {
    RedactedSource::from(source).to_string()
}

#[test]
fn a_local_path_shows_as_written() {
    assert_eq!(redacted("/data/in/a.png"), "/data/in/a.png");
    assert_eq!(redacted("relative/a b?.png"), "relative/a b?.png");
    assert_eq!(redacted(""), "");
}

#[test]
fn a_url_without_userinfo_query_or_fragment_shows_as_written() {
    assert_eq!(
        redacted("https://cdn.example.com:8443/v/clip.mp4"),
        "https://cdn.example.com:8443/v/clip.mp4"
    );
    assert_eq!(
        redacted("file:///srv/media/a.png"),
        "file:///srv/media/a.png"
    );
    assert_eq!(redacted("https://example.com"), "https://example.com");
}

#[test]
fn userinfo_with_a_password_is_dropped() {
    assert_eq!(
        redacted("https://alice:s3cret@example.com/a.png"),
        "https://example.com/a.png"
    );
}

#[test]
fn userinfo_without_a_password_is_dropped() {
    assert_eq!(redacted("http://alice@example.com"), "http://example.com");
}

#[test]
fn a_password_containing_at_signs_is_dropped_whole() {
    assert_eq!(
        redacted("https://alice:p@ss@w0rd@example.com/a.png"),
        "https://example.com/a.png"
    );
}

#[test]
fn userinfo_before_an_ipv6_host_is_dropped() {
    assert_eq!(
        redacted("http://u:p@[2606:4700::1]:8080/a.png"),
        "http://[2606:4700::1]:8080/a.png"
    );
}

#[test]
fn an_at_sign_in_the_path_is_over_redacted_up_to_it() {
    assert_eq!(
        redacted("https://example.com/users/@bob/a.png"),
        "https://…@bob/a.png"
    );
}

#[test]
fn a_password_containing_a_slash_is_dropped() {
    assert_eq!(
        redacted("https://alice:ab/cd@host/a.png"),
        "https://…@host/a.png"
    );
}

#[test]
fn a_password_containing_a_slash_after_a_numeric_start_is_dropped() {
    // A URL parser reads `alice` as host and `12` as port here.
    assert_eq!(
        redacted("https://alice:12/cd@host/a.png"),
        "https://…@host/a.png"
    );
}

#[test]
fn a_password_containing_a_question_mark_shows_only_the_scheme() {
    assert_eq!(redacted("http://u:p?x@host/"), "http://…");
    assert_eq!(redacted("http://u:1234?x@host/"), "http://…");
}

#[test]
fn a_password_containing_a_hash_shows_only_the_scheme() {
    assert_eq!(redacted("http://u:p#x@host/"), "http://…");
    assert_eq!(redacted("http://u:1234#x@host/"), "http://…");
}

#[test]
fn a_host_that_is_not_a_plain_host_and_port_shows_only_the_scheme() {
    assert_eq!(redacted("http://exa mple.com/a.png"), "http://…");
    assert_eq!(redacted("http://u:p@[::1/a.png"), "http://…");
    assert_eq!(redacted("http://[::1]x/a.png"), "http://…");
}

#[test]
fn a_port_with_an_at_sign_in_the_query_is_over_redacted() {
    assert_eq!(
        redacted("https://example.com:8443/a?email=a@b.com"),
        "https://…"
    );
}

#[test]
fn a_query_is_replaced_whole_including_a_fragment_after_it() {
    assert_eq!(
        redacted("https://bucket.s3.example.com/a.mp4?X-Amz-Signature=abc#t=5"),
        "https://bucket.s3.example.com/a.mp4?…"
    );
    assert_eq!(
        redacted("https://example.com/a?"),
        "https://example.com/a?…"
    );
}

#[test]
fn an_at_sign_in_a_query_is_not_read_as_userinfo() {
    assert_eq!(
        redacted("https://example.com?email=a@b.com"),
        "https://example.com?…"
    );
}

#[test]
fn a_fragment_without_a_query_is_replaced() {
    assert_eq!(
        redacted("https://example.com/cb#access_token=abc"),
        "https://example.com/cb#…"
    );
}

#[test]
fn userinfo_and_query_are_both_redacted() {
    assert_eq!(
        redacted("https://u:pw@example.com/a.png?token=t#f"),
        "https://example.com/a.png?…"
    );
}

#[test]
fn finished_task_states_are_terminal() {
    for state in [
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Cancelled,
        TaskState::Deleted,
    ] {
        assert!(state.is_terminal(), "{state:?}");
    }
    for state in [TaskState::Queued, TaskState::Processing] {
        assert!(!state.is_terminal(), "{state:?}");
    }
}

fn step(name: &str) -> StepName {
    name.parse().unwrap()
}

fn gated_by(name: &str) -> StepState {
    StepState::Skipped(SkipReason::Gated { by: step(name) })
}

fn every_step_state() -> Vec<StepState> {
    vec![
        StepState::Queued,
        StepState::Running,
        StepState::Done,
        StepState::Failed,
        gated_by("ocr"),
        StepState::Cancelled,
    ]
}

fn result_in(name: &str, state: StepState) -> StepResult {
    let mut result = StepResult::queued(
        Unit::Part(0),
        step(name),
        "nsfw".parse().unwrap(),
        ValueRef::Input,
    );
    result.state = state;
    result
}

fn classify_task() -> Task {
    Task::new(
        "t1",
        TaskKind::Classify,
        "plan-hash",
        RunProfile::Normal,
        Some("alice".into()),
    )
}

/// A finished judge task whose judgement scored one label.
fn judge_task() -> Task {
    let mut task = Task::new("j1", TaskKind::Judge, "rev", RunProfile::Normal, None);
    task.class = WorkClass::Bulk;
    task.judge = Some("profiles".parse().unwrap());
    task.deadline_at = Some(1_700_000_600);
    task.judgement = Some(Judgement {
        sets: vec![JudgedSet {
            id: "harm".into(),
            kind: SetKind::Multi,
            about: SetAbout::Content,
            labels: vec![JudgedLabel {
                id: "hate".into(),
                score: Some(0.8125),
                triggered: true,
                provisional: false,
                abstained: None,
                floor_hit: false,
                partial: false,
                evidence: None,
                audited: false,
                margin: Some(1.4375),
                audit_probability: Some(0.0625),
            }],
            abstained: None,
        }],
        review: Vec::new(),
        tier: Some("urgent".into()),
        low_coverage: false,
        coverage: Coverage::default(),
        policy_revision: "policy-rev".into(),
        model_revision: None,
        judge_revision: None,
        secret_id: "none".parse().unwrap(),
    });
    task
}

#[test]
fn step_state_tokens_round_trip() {
    for state in every_step_state() {
        let skip_reason = state.skip_reason().map(SkipReason::to_string);
        let read = StepState::from_tokens(state.as_str(), skip_reason.as_deref()).unwrap();
        assert_eq!(read, state);
    }
}

#[test]
fn step_state_tokens_are_stable() {
    let tokens: Vec<_> = every_step_state()
        .iter()
        .map(|state| {
            (
                state.as_str(),
                state.skip_reason().map(SkipReason::to_string),
            )
        })
        .collect();
    assert_eq!(
        tokens,
        [
            ("queued", None),
            ("running", None),
            ("done", None),
            ("failed", None),
            ("skipped", Some("gated:ocr".to_string())),
            ("cancelled", None),
        ]
    );
}

#[test]
fn an_unknown_step_state_fails_naming_it() {
    let err = StepState::from_tokens("processing", None).unwrap_err();
    assert_eq!(err.to_string(), r#"unknown step state "processing""#);
}

#[test]
fn a_skipped_step_state_without_a_reason_fails() {
    let err = StepState::from_tokens("skipped", None).unwrap_err();
    assert_eq!(err.to_string(), "step state `skipped` has no skip reason");
}

#[test]
fn a_step_state_other_than_skipped_with_a_reason_fails_naming_both() {
    let err = StepState::from_tokens("done", Some("gated:ocr")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "step state `done` has a skip reason `gated:ocr`; only `skipped` may"
    );
}

#[test]
fn an_unknown_skip_reason_fails_naming_it() {
    for reason in ["", "gated", "stopped:ocr", "Gated:ocr"] {
        let err = StepState::from_tokens("skipped", Some(reason)).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("skip reason `{reason}` is unknown")
        );
    }
}

#[test]
fn a_skip_reason_with_a_bad_step_name_fails_naming_it() {
    let err = "gated:a b".parse::<SkipReason>().unwrap_err();
    assert!(
        err.to_string()
            .starts_with("skip reason `gated:a b` is invalid: step name `a b` is invalid"),
        "{err}"
    );
    let err = "gated:input".parse::<SkipReason>().unwrap_err();
    assert!(
        err.to_string()
            .starts_with("skip reason `gated:input` is invalid: step name `input` is reserved"),
        "{err}"
    );
}

#[test]
fn a_gated_skip_round_trips_through_serde() {
    let state = gated_by("ocr");
    let json = serde_json::to_string(&state).unwrap();
    assert_eq!(json, r#"{"Skipped":{"Gated":{"by":"ocr"}}}"#);
    assert_eq!(serde_json::from_str::<StepState>(&json).unwrap(), state);
    let err =
        serde_json::from_str::<StepState>(r#"{"Skipped":{"Gated":{"by":"a b"}}}"#).unwrap_err();
    assert!(
        err.to_string().contains("step name `a b` is invalid"),
        "{err}"
    );
}

#[test]
fn only_queued_and_running_steps_are_unfinished() {
    for state in every_step_state() {
        let unfinished = matches!(state, StepState::Queued | StepState::Running);
        assert_eq!(state.is_finished(), !unfinished, "{state:?}");
    }
}

#[test]
fn task_kind_tokens_round_trip_and_an_unknown_one_fails_naming_it() {
    for (kind, token) in [(TaskKind::Classify, "classify"), (TaskKind::Judge, "judge")] {
        assert_eq!(kind.as_str(), token);
        assert_eq!(token.parse::<TaskKind>().unwrap(), kind);
    }
    let err = "Judge".parse::<TaskKind>().unwrap_err();
    assert_eq!(err.to_string(), "task kind `Judge` is unknown");
}

#[test]
fn work_class_tokens_round_trip_and_an_unknown_one_fails_naming_it() {
    for (class, token) in [
        (WorkClass::Interactive, "interactive"),
        (WorkClass::Bulk, "bulk"),
    ] {
        assert_eq!(class.as_str(), token);
        assert_eq!(token.parse::<WorkClass>().unwrap(), class);
    }
    let err = "Bulk".parse::<WorkClass>().unwrap_err();
    assert_eq!(err.to_string(), "work class `Bulk` is unknown");
}

#[test]
fn run_profile_tokens_round_trip_and_an_unknown_one_fails_naming_it() {
    for (profile, token) in [
        (RunProfile::Normal, "normal"),
        (RunProfile::Calibration, "calibration"),
    ] {
        assert_eq!(profile.as_str(), token);
        assert_eq!(token.parse::<RunProfile>().unwrap(), profile);
    }
    let err = "Calibration".parse::<RunProfile>().unwrap_err();
    assert_eq!(err.to_string(), "run profile `Calibration` is unknown");
}

#[test]
fn basis_tokens_round_trip_and_an_unknown_one_fails_naming_it() {
    assert_eq!(Basis::Dataset.as_str(), "dataset");
    assert_eq!("dataset".parse::<Basis>().unwrap(), Basis::Dataset);
    let err = "audit".parse::<Basis>().unwrap_err();
    assert_eq!(err.to_string(), "basis `audit` is unknown");
}

#[test]
fn the_calibration_profile_keeps_every_score_without_early_exit_or_cache() {
    let profile = RunProfile::Calibration;
    assert!(!profile.early_exit());
    assert!(!profile.uses_cache());
    assert!(profile.keeps_every_score());
    assert_eq!(profile.basis(), Some(Basis::Dataset));
}

#[test]
fn the_normal_profile_leaves_every_setting_as_configured() {
    let profile = RunProfile::default();
    assert_eq!(profile, RunProfile::Normal);
    assert!(profile.early_exit());
    assert!(profile.uses_cache());
    assert!(!profile.keeps_every_score());
    assert_eq!(profile.basis(), None);
}

#[test]
fn progress_counts_done_failed_skipped_and_cancelled_steps_as_done() {
    let mut task = classify_task();
    task.state = TaskState::Processing;
    task.results = every_step_state()
        .into_iter()
        .enumerate()
        .map(|(i, state)| result_in(&format!("s{i}"), state))
        .collect();
    assert_eq!(
        Progress::new(&task, 0),
        Progress {
            state: TaskState::Processing,
            steps_done: 4,
            steps_total: 6,
            queue_position: 0,
        }
    );
}

#[test]
fn progress_of_a_queued_task_carries_its_queue_position() {
    let mut task = classify_task();
    task.results = vec![
        result_in("a", StepState::Queued),
        result_in("b", StepState::Queued),
    ];
    assert_eq!(
        Progress::new(&task, 3),
        Progress {
            state: TaskState::Queued,
            steps_done: 0,
            steps_total: 2,
            queue_position: 3,
        }
    );
}

#[test]
fn progress_of_a_task_without_results_is_zero_of_zero() {
    let progress = Progress::new(&classify_task(), 1);
    assert_eq!((progress.steps_done, progress.steps_total), (0, 0));
}

#[test]
fn a_new_task_is_a_queued_task_with_nothing_set() {
    let task = classify_task();
    assert_eq!(task.kind, TaskKind::Classify);
    assert_eq!(task.state, TaskState::Queued);
    assert_eq!(task.revision, "plan-hash");
    assert!(task.results.is_empty());
    assert!(task.field_names.is_empty());
    assert_eq!(task.class, WorkClass::Interactive);
    assert_eq!(task.judge, None);
    assert_eq!(task.deadline_at, None);
    assert_eq!(task.judgement, None);
    assert_eq!(task.threshold_version, None);
    assert_eq!(task.stopped_by, None);
    assert_eq!(task.request_key(), None);
}

#[test]
fn a_task_with_a_request_id_has_a_request_key_with_its_owner() {
    let mut task = classify_task();
    task.request_id = Some("r1".into());
    assert_eq!(
        task.request_key(),
        Some(RequestKey::new(Some("alice".into()), "r1"))
    );
    task.owner = None;
    assert_eq!(task.request_key(), Some(RequestKey::new(None, "r1")));
}

#[test]
fn a_step_result_lives_in_the_slot_of_its_unit_and_step() {
    let result = result_in("ocr", StepState::Queued);
    assert_eq!(
        result.slot(),
        Slot::Unit {
            unit: Unit::Part(0),
            step: step("ocr"),
        }
    );
}

#[test]
fn a_task_with_results_round_trips_through_serde() {
    let mut task = classify_task();
    task.profile = RunProfile::Calibration;
    task.stopped_by = Some(step("nsfw"));
    task.threshold_version = Some(0);
    task.metadata.insert("k".into(), "v".into());
    let mut done = result_in("nsfw", StepState::Done);
    done.triggered = vec![1, 3];
    done.complete = true;
    done.basis = Some(Basis::Dataset);
    done.mr1 = Some("mr1:abc".into());
    task.results = vec![done, result_in("tox", gated_by("nsfw"))];
    task.field_names = vec!["title".parse().unwrap(), "body".parse().unwrap()];
    let json = serde_json::to_string(&task).unwrap();
    assert_eq!(serde_json::from_str::<Task>(&json).unwrap(), task);
}

#[test]
fn a_judge_task_round_trips_through_serde() {
    let task = judge_task();
    let json = serde_json::to_string(&task).unwrap();
    assert_eq!(serde_json::from_str::<Task>(&json).unwrap(), task);
}

#[test]
fn a_task_written_without_the_fields_of_a_judge_task_reads_as_interactive_without_them() {
    let task = classify_task();
    let mut json = serde_json::to_value(&task).unwrap();
    for field in ["field_names", "class", "judge", "deadline_at", "judgement"] {
        let removed = json.as_object_mut().unwrap().remove(field);
        assert!(removed.is_some(), "{field}");
    }
    assert_eq!(serde_json::from_value::<Task>(json).unwrap(), task);
}

fn read_text(text: &str) -> StepResult {
    let mut result = result_in("ocr", StepState::Done);
    result.value = Some(Value::Text(TextOutput::from_frames([(0.0, text)])));
    result
}

#[test]
fn debug_of_a_text_input_shows_its_size_not_the_text() {
    let input = Input::Text("s3cret".into());
    assert_eq!(format!("{input:?}"), "Text(6 bytes)");
    let pretty = format!("{input:#?}");
    assert!(!pretty.contains("s3cret"), "{pretty}");
    assert!(pretty.contains("6 bytes"), "{pretty}");
}

#[test]
fn debug_of_a_media_input_shows_its_variant_and_redacted_source() {
    let url = Url {
        main: "https://example.com/a?token=s3cret".into(),
        fallback: None,
    };
    let shown = r#"(Url { main: "https://example.com/a?…", fallback: None })"#;
    for (input, variant) in [
        (Input::Image(url.clone()), "Image"),
        (Input::Video(url.clone()), "Video"),
        (Input::Audio(url), "Audio"),
    ] {
        assert_eq!(format!("{input:?}"), format!("{variant}{shown}"));
    }
    let bytes = Input::Bytes {
        path: "/staged/x".into(),
        kind: MediaKind::Text,
    };
    assert_eq!(
        format!("{bytes:?}"),
        r#"Bytes { path: "/staged/x", kind: Text }"#
    );
}

#[test]
fn debug_of_a_url_leaves_out_query_fragment_user_name_and_password() {
    for (source, shown) in [
        (
            "https://example.com/a?token=s3cret",
            "https://example.com/a?…",
        ),
        ("https://example.com/a#s3cret", "https://example.com/a#…"),
        ("https://s3cret@example.com/a", "https://example.com/a"),
        ("https://bob:s3cret@example.com/a", "https://example.com/a"),
        ("/data/in/a.png", "/data/in/a.png"),
    ] {
        let url = Url {
            main: source.into(),
            fallback: Some(source.into()),
        };
        assert_eq!(
            format!("{url:?}"),
            format!("Url {{ main: {shown:?}, fallback: Some({shown:?}) }}")
        );
        let pretty = format!("{url:#?}");
        assert!(!pretty.contains("s3cret"), "{pretty}");
        assert!(!pretty.contains("bob"), "{pretty}");
    }
}

#[test]
fn debug_of_a_step_result_does_not_show_the_text_it_read() {
    let result = read_text("s3cret");
    for shown in [format!("{result:?}"), format!("{result:#?}")] {
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(shown.contains("text: 6 bytes"), "{shown}");
    }
}

#[test]
fn debug_of_a_task_shows_its_id_state_and_error_but_no_metadata_or_text() {
    let mut task = classify_task();
    task.state = TaskState::Failed;
    task.error = Some(TaskError::custom("the model failed"));
    task.metadata.insert("k3y".into(), "valu3".into());
    task.results = vec![read_text("s3cret")];
    task.field_names = vec!["title".parse().unwrap()];
    for shown in [format!("{task:?}"), format!("{task:#?}")] {
        for hidden in ["k3y", "valu3", "s3cret"] {
            assert!(!shown.contains(hidden), "`{hidden}` in {shown}");
        }
        for part in [
            r#"id: "t1""#, "state: Failed", "the model failed", "metadata: 1", "text: 6 bytes",
            "field_names", "title",
        ] {
            assert!(shown.contains(part), "no `{part}` in {shown}");
        }
    }
}

#[test]
fn debug_of_a_judge_task_shows_its_judge_class_and_deadline_but_no_score() {
    let task = judge_task();
    for shown in [format!("{task:?}"), format!("{task:#?}")] {
        for hidden in ["0.8125", "1.4375", "0.0625", "hate"] {
            assert!(!shown.contains(hidden), "`{hidden}` in {shown}");
        }
        for part in [
            "kind: Judge", "class: Bulk", "profiles", "deadline_at", "1700000600", "Judgement",
            "labels: 1", "urgent",
        ] {
            assert!(shown.contains(part), "no `{part}` in {shown}");
        }
    }
}

#[test]
fn a_deadline_error_names_the_seconds_and_the_judge() {
    let mut task = judge_task();
    task.created_at = 1_700_000_000;
    let error = task.deadline_error();
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert_eq!(
        error.message,
        "the deadline of 600 s for judge `profiles` passed"
    );
    task.judge = None;
    assert_eq!(
        task.deadline_error(),
        TaskError::new(ErrorKind::Timeout, "the deadline of 600 s passed")
    );
}

#[test]
fn a_deadline_error_names_at_least_one_second() {
    let mut task = judge_task();
    task.judge = None;
    task.created_at = 1_700_000_000;
    for deadline_at in [1_700_000_001, 1_700_000_000, 1_699_999_990] {
        task.deadline_at = Some(deadline_at);
        assert_eq!(task.deadline_error().message, "the deadline of 1 s passed");
    }
}

#[test]
fn a_judge_keeps_its_deadline_error_word_for_word() {
    let mut task = judge_task();
    task.created_at = 1_700_000_000;
    let expected = TaskError::new(
        ErrorKind::Timeout,
        "the deadline of 600 s for judge `profiles` passed",
    );
    for state in [TaskState::Queued, TaskState::Processing, TaskState::Failed] {
        for place in ["main", "only:gpu"] {
            task.state = state;
            task.place = place.parse().unwrap();
            for error in [
                task.deadline_error(),
                task.waited_out_error(),
                task.cut_off_error(),
            ] {
                assert_eq!(error, expected, "{state:?} at {place}");
            }
        }
    }
}

#[test]
fn an_expired_wait_is_stored_in_snake_case_and_read_back() {
    let error = TaskError::new(ErrorKind::WaitExpired, "waited 24 h");
    let json = serde_json::to_string(&error).unwrap();
    assert_eq!(json, r#"{"kind":"wait_expired","message":"waited 24 h"}"#);
    assert_eq!(serde_json::from_str::<TaskError>(&json).unwrap(), error);
}

#[test]
fn an_ended_classify_says_how_long_it_waited_or_that_it_was_cut_off() {
    let mut task = classify_task();
    task.created_at = 1_700_000_000;
    let expired = |message: String| TaskError::new(ErrorKind::WaitExpired, message);
    for (secs, length) in [
        (Some(26 * 3600), "26 h"),
        (Some(90 * 60), "90 min"),
        (Some(59), "59 s"),
        (Some(3600), "1 h"),
        (Some(60), "1 min"),
        (Some(95), "95 s"),
        // Rounded up by a second.
        (Some(24 * 3600 + 1), "24 h"),
        (Some(90 * 60 + 1), "90 min"),
        (Some(1), "1 s"),
        (Some(-10), "1 s"),
        (None, "until its end time"),
    ] {
        task.deadline_at = secs.map(|secs| task.created_at + secs);
        for (place, waited, cut_off) in [
            ("any", "", ""),
            ("main", "", ""),
            ("only:gpu", " for `gpu`", " at `gpu`"),
            ("prefer:gpu", " for `gpu`", " at `gpu`"),
        ] {
            task.place = place.parse().unwrap();
            let waited = expired(format!("waited {length}{waited}"));
            let cut_off = expired(format!("cut off at its end time{cut_off}"));
            assert_eq!(task.waited_out_error(), waited);
            assert_eq!(task.cut_off_error(), cut_off);
            task.state = TaskState::Queued;
            assert_eq!(task.deadline_error(), waited);
            task.state = TaskState::Processing;
            assert_eq!(task.deadline_error(), cut_off);
        }
    }
}

#[test]
fn an_upload_and_a_local_main_source_or_fallback_read_the_local_disk() {
    let url = |main: &str, fallback: Option<&str>| Url {
        main: main.into(),
        fallback: fallback.map(str::to_string),
    };
    let web = "https://example.com/a";
    for (input, local) in [
        (
            Input::Bytes {
                path: "/uploads/a".into(),
                kind: MediaKind::Text,
            },
            true,
        ),
        (Input::Image(url("/media/a.png", None)), true),
        (Input::Video(url("file:///media/a.mp4", Some(web))), true),
        (Input::Audio(url(web, Some("a.wav"))), true),
        (Input::Image(url(web, None)), false),
        (Input::Video(url(web, Some("ftp://example.com/a"))), false),
        (Input::Text("file:///media/a.png".into()), false),
    ] {
        assert_eq!(input.reads_local_disk(), local, "{input:?}");
    }
}
