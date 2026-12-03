use super::{Input, Item, ItemState, RedactedSource, Task, TaskError, TaskState, Url};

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
fn a_task_whose_only_item_failed_is_failed() {
    let mut item = Item::new(
        Input::Image(Url {
            main: "x".into(),
            fallback: None,
        }),
        vec!["m".into()],
        None,
    );
    item.state = ItemState::Failed;
    item.error = Some(TaskError::fetch("unreachable"));
    let mut task = Task::new("t", vec![item.clone()], None);
    assert_eq!(task.state_from_items(), TaskState::Failed);
    task.state = TaskState::Failed;
    assert_eq!(task.error().unwrap().message, "unreachable");

    item.state = ItemState::Completed;
    task.items.push(item);
    assert_eq!(task.state_from_items(), TaskState::Completed);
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

#[test]
fn finished_item_states_are_terminal() {
    for state in [
        ItemState::Completed,
        ItemState::Failed,
        ItemState::Cancelled,
    ] {
        assert!(state.is_terminal(), "{state:?}");
    }
    for state in [
        ItemState::Queued,
        ItemState::Processing,
        ItemState::Retrying,
    ] {
        assert!(!state.is_terminal(), "{state:?}");
    }
}
