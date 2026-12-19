use std::time::Duration;

use apollo_proto::blocklist_server::Blocklist;
use apollo_proto::{
    AddHashesRequest, AddTaskHashesRequest, BlockedHash, CreateListRequest, GetHashRequest,
    GetVersionRequest, ListHashesRequest, RemoveByReferenceRequest, RemoveHashesRequest,
};
use tonic::{Code, Request, Response, Status};

use super::BlocklistService;
use crate::auth::{AuthInterceptor, AuthSettings, ScopeSubjects, Scopes};
use crate::testing::{
    TasksFixture, as_caller_with, ends_within, serve_stoppable, serve_stoppable_with, tasks_fixture,
};

/// A `pdq` model matching against the list `known` in the database.
const CONFIG: &str = "[blocklist]\npoll_secs = 3600\n\
    [models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
    categories = { 1 = \"known\", 2 = \"other\" }\n";

async fn service() -> (TasksFixture, BlocklistService) {
    let f = tasks_fixture(CONFIG).await;
    let svc = BlocklistService::new(f.engine.clone());
    (f, svc)
}

/// `msg` from `subject`, holding the `admin` and `blocklist` scopes as
/// given.
fn as_caller<T>(msg: T, subject: Option<&str>, admin: bool, blocklist: bool) -> Request<T> {
    let scopes = Scopes {
        admin,
        blocklist,
        calibrator: false,
    };
    as_caller_with(msg, subject, scopes)
}

/// `msg` from a subject in the `blocklist` scope.
fn writer<T>(msg: T) -> Request<T> {
    as_caller(msg, Some("lists"), false, true)
}

fn hash(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn entry(hash: &str, category: u32) -> BlockedHash {
    BlockedHash {
        hash: hash.into(),
        category,
        reference: "case 7".into(),
    }
}

fn create(list: &str) -> CreateListRequest {
    CreateListRequest { list: list.into() }
}

fn version(list: &str) -> GetVersionRequest {
    GetVersionRequest { list: list.into() }
}

fn get(list: &str, hash: &str) -> GetHashRequest {
    GetHashRequest {
        list: list.into(),
        hash: hash.into(),
    }
}

fn add(list: &str, hashes: Vec<BlockedHash>) -> AddHashesRequest {
    AddHashesRequest {
        list: list.into(),
        hashes,
    }
}

fn remove(list: &str, hashes: Vec<String>) -> RemoveHashesRequest {
    RemoveHashesRequest {
        list: list.into(),
        hashes,
    }
}

fn page(list: &str, page_size: u32, page_token: &str) -> ListHashesRequest {
    ListHashesRequest {
        list: list.into(),
        page_size,
        page_token: page_token.into(),
    }
}

/// The code of a call's answer.
fn code<T>(answer: Result<Response<T>, Status>) -> Code {
    answer.map_or_else(|s| s.code(), |_| Code::Ok)
}

/// The code every RPC answers a caller (`subject`, holding `scopes`) with.
async fn codes(svc: &BlocklistService, subject: Option<&str>, scopes: Scopes) -> [Code; 6] {
    [
        code(
            svc.create_list(as_caller_with(create("known"), subject, scopes))
                .await,
        ),
        code(
            svc.add_hashes(as_caller_with(
                add("known", vec![entry(&hash(1), 1)]),
                subject,
                scopes,
            ))
            .await,
        ),
        code(
            svc.get_hash(as_caller_with(get("known", &hash(1)), subject, scopes))
                .await,
        ),
        code(
            svc.remove_hashes(as_caller_with(
                remove("known", vec![hash(1)]),
                subject,
                scopes,
            ))
            .await,
        ),
        code(
            svc.list_hashes(as_caller_with(page("known", 0, ""), subject, scopes))
                .await,
        ),
        code(
            svc.get_version(as_caller_with(version("known"), subject, scopes))
                .await,
        ),
    ]
}

#[tokio::test]
async fn only_the_blocklist_scope_may_call_it() {
    let (_f, svc) = service().await;
    let denied = [Code::PermissionDenied; 6];
    let only = |admin, blocklist, calibrator| Scopes {
        admin,
        blocklist,
        calibrator,
    };
    // No caller (authentication disabled), another subject, an admin and
    // a calibrator without the blocklist scope: refused, reads included.
    assert_eq!(codes(&svc, None, Scopes::default()).await, denied);
    assert_eq!(codes(&svc, Some("alice"), Scopes::default()).await, denied);
    assert_eq!(
        codes(&svc, Some("ops"), only(true, false, false)).await,
        denied
    );
    assert_eq!(
        codes(&svc, Some("tuner"), only(false, false, true)).await,
        denied
    );
    // Nothing was written: the list still doesn't exist.
    let err = svc.get_version(writer(version("known"))).await.unwrap_err();
    assert_eq!(err.code(), Code::NotFound, "{err:?}");

    assert_eq!(
        codes(&svc, Some("lists"), only(false, true, false)).await,
        [Code::Ok; 6]
    );
}

#[tokio::test]
async fn writes_and_reads_go_through_the_engine() {
    let (f, svc) = service().await;
    let created = svc
        .create_list(writer(create("known")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((created.version, created.count), (0, 0));
    assert!(!created.epoch.is_empty());
    // Creating it again returns the same list.
    let again = svc
        .create_list(writer(create("known")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(again, created);

    // Upper-case hex is stored lower-case, so removing either spelling
    // removes the one entry.
    let written = svc
        .add_hashes(writer(add(
            "known",
            vec![entry(&hash(0xab).to_uppercase(), 1), entry(&hash(2), 2)],
        )))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((written.version, written.changed), (1, 2));
    let stored = f.engine.blocklist_page("known", None, 10).await.unwrap().0;
    assert_eq!(
        stored.iter().map(|e| e.hash.as_str()).collect::<Vec<_>>(),
        [hash(2), hash(0xab)]
    );
    assert_eq!(stored[0].reference.as_deref(), Some("case 7"));
    // One entry by its hash, in either case, with its category and
    // reference.
    for spelling in [hash(0xab), hash(0xab).to_uppercase()] {
        let found = svc
            .get_hash(writer(get("known", &spelling)))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(found, entry(&hash(0xab), 1));
    }
    let found = svc
        .get_hash(writer(get("known", &hash(2))))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(found, entry(&hash(2), 2));
    let err = svc
        .get_hash(writer(get("known", &hash(9))))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::NotFound, "never added: {err:?}");
    let removed = svc
        .remove_hashes(writer(remove("known", vec![hash(0xab).to_uppercase()])))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((removed.version, removed.changed), (2, 1));
    // Removing it again changes nothing.
    let none = svc
        .remove_hashes(writer(remove("known", vec![hash(0xab)])))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((none.version, none.changed), (2, 0));
    // A removed hash is no longer found.
    let err = svc
        .get_hash(writer(get("known", &hash(0xab))))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::NotFound, "removed: {err:?}");
    assert!(!err.message().contains(&hash(0xab)), "{err:?}");

    let info = svc
        .get_version(writer(version("known")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        (info.version, info.count, info.epoch),
        (2, 1, created.epoch)
    );

    // Paged in hash order, each page with the version it was read at.
    svc.add_hashes(writer(add(
        "known",
        (3..=6).map(|n| entry(&hash(n), 1)).collect(),
    )))
    .await
    .unwrap();
    let mut token = String::new();
    let mut pages = Vec::new();
    loop {
        let p = svc
            .list_hashes(writer(page("known", 2, &token)))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(p.version, 3);
        pages.push(p.hashes.iter().map(|h| h.hash.clone()).collect::<Vec<_>>());
        if p.next_page_token.is_empty() {
            break;
        }
        token = p.next_page_token;
    }
    assert_eq!(
        pages,
        [
            vec![hash(2), hash(3)],
            vec![hash(4), hash(5)],
            vec![hash(6)]
        ]
    );
    let first = svc
        .list_hashes(writer(page("known", 1, "")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(first.hashes, [entry(&hash(2), 2)]);
}

#[tokio::test]
async fn bad_requests_are_refused_with_their_codes() {
    let (_f, svc) = service().await;

    // A list no model here matches against, and one not created yet.
    assert_eq!(
        svc.create_list(writer(create("other")))
            .await
            .unwrap_err()
            .code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        code(
            svc.add_hashes(writer(add("other", vec![entry(&hash(1), 1)])))
                .await
        ),
        Code::FailedPrecondition
    );
    assert_eq!(
        svc.get_version(writer(version("other")))
            .await
            .unwrap_err()
            .code(),
        Code::FailedPrecondition
    );
    assert_eq!(
        code(
            svc.add_hashes(writer(add("known", vec![entry(&hash(1), 1)])))
                .await
        ),
        Code::NotFound
    );
    assert_eq!(
        svc.list_hashes(writer(page("known", 0, "")))
            .await
            .unwrap_err()
            .code(),
        Code::NotFound
    );
    assert_eq!(
        code(svc.get_hash(writer(get("other", &hash(1)))).await),
        Code::FailedPrecondition
    );
    let err = svc
        .get_hash(writer(get("known", &hash(1))))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::NotFound, "{err:?}");
    assert!(err.message().contains("known"), "no such list: {err:?}");

    svc.create_list(writer(create("known"))).await.unwrap();
    let too_many: Vec<BlockedHash> = (0..5_001u32)
        .map(|i| entry(&format!("{i:064x}"), 1))
        .collect();
    for (hashes, needle) in [
        (vec![entry("abc", 1)], "hashes[0] is not a PDQ hash"),
        (
            vec![entry(&hash(1), 1), entry(&hash(1).to_uppercase(), 2)],
            "hashes[1] repeats an earlier hash",
        ),
        (too_many, "5001 hashes in one call"),
        (vec![], "`hashes` is empty"),
        (
            vec![entry(&hash(2), 1), entry(&hash(1), 9)],
            "hashes[1]: category 9 is not one of the categories",
        ),
    ] {
        let err = svc
            .add_hashes(writer(add("known", hashes)))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
        assert!(err.message().contains(needle), "{err:?}");
    }
    let long = BlockedHash {
        reference: "r".repeat(257),
        ..entry(&hash(1), 1)
    };
    let err = svc
        .add_hashes(writer(add("known", vec![long])))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    assert!(
        err.message()
            .contains("hashes[0]: `reference` is over 256 bytes")
    );
    let err = svc
        .remove_hashes(writer(remove("known", vec!["xyz".into()])))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    let err = svc
        .list_hashes(writer(page("known", 0, "nope")))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    let err = svc.get_version(writer(version(""))).await.unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    for (req, needle) in [
        (get("known", "abc"), "`hash` is not a PDQ hash"),
        (get("", &hash(1)), "`list` is empty"),
    ] {
        let err = svc.get_hash(writer(req)).await.unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
        assert!(err.message().contains(needle), "{err:?}");
    }

    // Nothing above was written.
    let info = svc
        .get_version(writer(version("known")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((info.version, info.count), (0, 0));
}

fn by_reference(list: &str, reference: &str) -> RemoveByReferenceRequest {
    RemoveByReferenceRequest {
        list: list.into(),
        reference: reference.into(),
    }
}

fn from_task(task_id: &str, category: u32, reference: &str) -> AddTaskHashesRequest {
    AddTaskHashesRequest {
        list: "known".into(),
        task_id: task_id.into(),
        category,
        reference: reference.into(),
        ..Default::default()
    }
}

/// Store the task `id` of `owner`, in `state`, whose `hash` result
/// returned `hashes` (as a `pdq` model with `emit_hashes` does).
async fn plant_task(
    f: &TasksFixture, id: &str, owner: Option<&str>, state: apollo_domain::task::TaskState,
    hashes: &[String],
) {
    use apollo_domain::PerceptualHash;
    use apollo_domain::plan::ValueRef;
    use apollo_domain::slot::Unit;
    use apollo_domain::task::{StepResult, StepState};
    use apollo_domain::value::{Classification, Value};
    let mut result = StepResult::queued(
        Unit::Part(0),
        "hash".parse().unwrap(),
        "hash".parse().unwrap(),
        ValueRef::Input,
    );
    result.state = StepState::Done;
    result.value = Some(Value::Classification(Classification {
        hashes: hashes
            .iter()
            .map(|h| PerceptualHash {
                hash: h.clone(),
                quality: 100,
                at: 0.0,
            })
            .collect(),
        ..Classification::default()
    }));
    f.plant(id, owner, state, &["hash"], vec![result]).await;
}

#[tokio::test]
async fn removal_by_reference_removes_every_hash_with_it() {
    let (_f, svc) = service().await;
    // Not a blocklist subject: refused, admins too.
    for (subject, admin) in [(None, false), (Some("alice"), false), (Some("ops"), true)] {
        let err = svc
            .remove_by_reference(as_caller(
                by_reference("known", "case 7"),
                subject,
                admin,
                false,
            ))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::PermissionDenied, "{err:?}");
    }
    assert_eq!(
        code(
            svc.remove_by_reference(writer(by_reference("known", "case 7")))
                .await
        ),
        Code::NotFound
    );
    assert_eq!(
        code(
            svc.remove_by_reference(writer(by_reference("other", "case 7")))
                .await
        ),
        Code::FailedPrecondition
    );
    svc.create_list(writer(create("known"))).await.unwrap();
    for (reference, needle) in [
        (String::new(), "`reference` is empty"),
        ("r".repeat(257), "`reference` is over 256 bytes"),
    ] {
        let err = svc
            .remove_by_reference(writer(by_reference("known", &reference)))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
        assert!(err.message().contains(needle), "{err:?}");
    }

    let other = BlockedHash {
        reference: "case 8".into(),
        ..entry(&hash(3), 1)
    };
    svc.add_hashes(writer(add(
        "known",
        vec![entry(&hash(1), 1), entry(&hash(2), 2), other.clone()],
    )))
    .await
    .unwrap();
    let removed = svc
        .remove_by_reference(writer(by_reference("known", "case 7")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((removed.version, removed.changed), (2, 2));
    let left = svc
        .list_hashes(writer(page("known", 0, "")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((left.hashes, left.version), (vec![other], 2));
    // Nothing left with it: no version.
    let none = svc
        .remove_by_reference(writer(by_reference("known", "case 7")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((none.version, none.changed), (2, 0));
}

#[tokio::test]
async fn a_tasks_hashes_are_added_for_a_caller_who_may_read_it() {
    use apollo_domain::task::TaskState;

    let (f, svc) = service().await;
    let mine = [hash(1), hash(2)];
    plant_task(&f, "mine", Some("lists"), TaskState::Completed, &mine).await;
    plant_task(
        &f,
        "alices",
        Some("alice"),
        TaskState::Completed,
        &[hash(3)],
    )
    .await;
    plant_task(&f, "running", Some("lists"), TaskState::Processing, &mine).await;
    plant_task(&f, "unhashed", Some("lists"), TaskState::Completed, &[]).await;
    let many: Vec<String> = (0..5001u32).map(|i| format!("{i:064x}")).collect();
    plant_task(&f, "many", Some("lists"), TaskState::Completed, &many).await;

    // Not a blocklist subject: refused, even the task's owner or an admin.
    for (subject, admin) in [(None, false), (Some("lists"), false), (Some("ops"), true)] {
        let err = svc
            .add_task_hashes(as_caller(from_task("mine", 1, ""), subject, admin, false))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::PermissionDenied, "{err:?}");
    }
    svc.create_list(writer(create("known"))).await.unwrap();

    // Another's task, or none: missing, in GetTask's words, whatever else
    // the request asks.
    let tasks = crate::tasks::TasksService::new(f.engine.clone());
    for req in [
        from_task("alices", 1, ""),
        from_task("nope", 1, ""),
        AddTaskHashesRequest {
            hashes: vec![hash(9)],
            ..from_task("alices", 1, "")
        },
        from_task("alices", 9, ""),
    ] {
        let get = apollo_proto::GetTaskRequest {
            task_id: req.task_id.clone(),
            view: 0,
        };
        let err = svc.add_task_hashes(writer(req)).await.unwrap_err();
        assert_eq!(err.code(), Code::NotFound, "{err:?}");
        let got = apollo_proto::tasks_server::Tasks::get(&tasks, writer(get)).await;
        assert_eq!(err.message(), got.unwrap_err().message());
    }
    // Not finished, whatever else the request asks, or with no hashes.
    for category in [1, 9] {
        let err = svc
            .add_task_hashes(writer(from_task("running", category, "")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
        assert!(err.message().contains("completed"), "{err:?}");
    }
    let err = svc
        .add_task_hashes(writer(from_task("unhashed", 1, "")))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
    assert!(err.message().contains("emit_hashes"), "{err:?}");
    // A hash the task doesn't have, by its place; a category, model or
    // time range that can't be.
    for (req, needle) in [
        (
            AddTaskHashesRequest {
                hashes: vec![hash(1), hash(9)],
                ..from_task("mine", 1, "")
            },
            "hashes[1] is not among",
        ),
        (from_task("mine", 9, ""), "category 9"),
        (
            AddTaskHashesRequest {
                model: "nope".into(),
                ..from_task("mine", 1, "")
            },
            "no result of model 'nope'",
        ),
        (
            AddTaskHashesRequest {
                from: 2.0,
                to: 1.0,
                ..from_task("mine", 1, "")
            },
            "0 <= from <= to",
        ),
        (from_task("mine", 1, &"r".repeat(257)), "over 256 bytes"),
        (from_task("many", 1, ""), "at most 5000"),
    ] {
        let err = svc.add_task_hashes(writer(req)).await.unwrap_err();
        assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
        assert!(err.message().contains(needle), "{err:?}");
        assert!(!err.message().contains(&hash(9)), "{err:?}");
    }
    // A time range keeps only a video's frames: an image's hash isn't one.
    let err = svc
        .add_task_hashes(writer(AddTaskHashesRequest {
            to: 5.0,
            ..from_task("mine", 1, "")
        }))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
    let info = svc
        .get_version(writer(version("known")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((info.version, info.count), (0, 0), "nothing written");

    // One of them, then all: the one already there is left alone.
    let one = svc
        .add_task_hashes(writer(AddTaskHashesRequest {
            hashes: vec![hash(2).to_uppercase()],
            ..from_task("mine", 2, "case 3")
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((one.version, one.changed), (1, 1));
    let all = svc
        .add_task_hashes(writer(from_task("mine", 2, "case 3")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((all.version, all.changed), (2, 1));
    let found = svc
        .get_hash(writer(get("known", &hash(1))))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        found,
        BlockedHash {
            hash: hash(1),
            category: 2,
            reference: "case 3".into(),
        }
    );
    // An admin among the blocklist subjects may add from anyone's task.
    let theirs = svc
        .add_task_hashes(as_caller(
            from_task("alices", 1, ""),
            Some("lists"),
            true,
            true,
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((theirs.version, theirs.changed), (3, 1));
    // And all of the task's go together by their reference.
    let removed = svc
        .remove_by_reference(writer(by_reference("known", "case 3")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((removed.version, removed.changed), (4, 2));
    f.idle().await;
}

#[tokio::test]
async fn an_add_past_max_entries_is_refused_for_good() {
    let f = tasks_fixture(&CONFIG.replace("poll_secs = 3600", "poll_secs = 3600\nmax_entries = 1"))
        .await;
    let svc = BlocklistService::new(f.engine.clone());
    svc.create_list(writer(create("known"))).await.unwrap();
    let err = svc
        .add_hashes(writer(add(
            "known",
            vec![entry(&hash(1), 1), entry(&hash(2), 1)],
        )))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Code::ResourceExhausted, "{err:?}");
    assert!(err.message().contains("over the 1 of"), "{err:?}");
    // No other instance would take it either: don't retry.
    assert_eq!(err.metadata().get("grpc-retry-pushback-ms").unwrap(), "-1");
    let info = svc
        .get_version(writer(version("known")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((info.version, info.count), (0, 0));
    // One fits.
    let written = svc
        .add_hashes(writer(add("known", vec![entry(&hash(1), 1)])))
        .await
        .unwrap()
        .into_inner();
    assert_eq!((written.version, written.changed), (1, 1));
}

#[tokio::test]
async fn with_auth_only_a_blocklist_scope_token_gets_in() {
    use pasetors::keys::{AsymmetricKeyPair, Generate};
    use pasetors::paserk::FormatAsPaserk;
    use pasetors::version4::V4;

    let pair = AsymmetricKeyPair::<V4>::generate().unwrap();
    let (mut public, mut secret) = (String::new(), String::new());
    pair.public.fmt(&mut public).unwrap();
    pair.secret.fmt(&mut secret).unwrap();
    let auth = AuthInterceptor::new(AuthSettings {
        public_key: public,
        scopes: ScopeSubjects::new(1, &["ops".into()], &["lists".into()], &["tuner".into()]),
        revocation_file: None,
        shared_revocations: None,
    })
    .unwrap();
    let f = tasks_fixture(CONFIG).await;
    let (url, _addr, served) = serve_stoppable_with(&f.engine, Duration::from_secs(5), auth).await;
    let client = |subject: &str| {
        apollo_client::Client::builder(url.clone())
            .secret_key(secret.clone())
            .subject(subject)
            .build()
    };

    // An admin, a calibrator and a plain subject are refused, reads
    // included.
    for subject in ["ops", "tuner", "alice"] {
        let c = client(subject).await.unwrap();
        match c.create_blocklist("known").await {
            Err(apollo_client::ClientError::Status(s)) => {
                assert_eq!(s.code(), Code::PermissionDenied, "{subject}: {s:?}");
            }
            other => panic!("{subject}: expected PERMISSION_DENIED, got {other:?}"),
        }
        match c.blocklist_version("known").await {
            Err(apollo_client::ClientError::Status(s)) => {
                assert_eq!(s.code(), Code::PermissionDenied, "{subject}: {s:?}");
            }
            other => panic!("{subject}: expected PERMISSION_DENIED, got {other:?}"),
        }
    }
    // A blocklist subject gets in.
    let lists = client("lists").await.unwrap();
    let created = lists.create_blocklist("known").await.unwrap();
    let info = lists.blocklist_version("known").await.unwrap();
    assert_eq!(info, created);
    lists
        .add_blocked_hashes("known", vec![entry(&hash(1), 1)])
        .await
        .unwrap();
    let found = lists.get_blocked_hash("known", hash(1)).await.unwrap();
    assert_eq!(found, entry(&hash(1), 1));
    match lists
        .add_task_hashes(AddTaskHashesRequest {
            list: "known".into(),
            task_id: "nope".into(),
            category: 1,
            ..Default::default()
        })
        .await
    {
        Err(apollo_client::ClientError::Status(s)) => {
            assert_eq!(s.code(), Code::NotFound, "{s:?}");
        }
        other => panic!("expected NOT_FOUND, got {other:?}"),
    }
    let removed = lists
        .remove_blocked_reference("known", "case 7")
        .await
        .unwrap();
    assert_eq!((removed.version, removed.changed), (2, 1));
    match lists.get_blocked_hash("known", hash(2)).await {
        Err(apollo_client::ClientError::Status(s)) => {
            assert_eq!(s.code(), Code::NotFound, "{s:?}");
        }
        other => panic!("expected NOT_FOUND, got {other:?}"),
    }

    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(10)).await;
}

#[tokio::test]
async fn the_server_serves_it_and_reflection_lists_it() {
    use tonic_reflection::pb::v1::ServerReflectionRequest;
    use tonic_reflection::pb::v1::server_reflection_client::ServerReflectionClient;
    use tonic_reflection::pb::v1::server_reflection_request::MessageRequest;
    use tonic_reflection::pb::v1::server_reflection_response::MessageResponse;

    let f = tasks_fixture(CONFIG).await;
    let (url, _addr, served) = serve_stoppable(&f.engine, Duration::from_secs(5)).await;

    let channel = tonic::transport::Channel::from_shared(url.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut reflection = ServerReflectionClient::new(channel);
    let request = ServerReflectionRequest {
        host: String::new(),
        message_request: Some(MessageRequest::ListServices(String::new())),
    };
    let mut answers = reflection
        .server_reflection_info(futures::stream::iter([request]))
        .await
        .unwrap()
        .into_inner();
    let answer = answers.message().await.unwrap().unwrap();
    let Some(MessageResponse::ListServicesResponse(list)) = answer.message_response else {
        panic!("expected a service list: {answer:?}");
    };
    let mut names: Vec<String> = list.service.into_iter().map(|s| s.name).collect();
    names.sort();
    for name in [
        "apollo.v1.Tasks",
        "apollo.v1.Catalog",
        "apollo.v1.Blocklist",
    ] {
        assert!(names.iter().any(|m| m == name), "{name}: {names:?}");
    }
    assert!(!names.iter().any(|m| m.contains("Inference")), "{names:?}");
    drop(answers);

    // Served, with the auth this server has: none, so it is refused.
    let client = apollo_client::Client::connect(url).await.unwrap();
    match client.blocklist_version("known").await {
        Err(apollo_client::ClientError::Status(s)) => {
            assert_eq!(s.code(), Code::PermissionDenied, "{s:?}");
        }
        other => panic!("expected PERMISSION_DENIED, got {other:?}"),
    }

    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(10)).await;
}
