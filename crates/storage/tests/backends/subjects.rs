//! The judge tasks of one subject: fencing them, listing what is left of
//! them, and counting the ones an earlier secret hides.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use apollo_domain::judgement::Judgement;
use apollo_domain::privacy::{KeyedHash, SecretId, SubjectSecret};
use apollo_domain::subject::{AttributeValue, CopiedText, JudgeName, PartContent};
use apollo_domain::task::Task;
use apollo_domain::value::{Classification, TextOutput, Value};
use apollo_domain::{TaskError, TaskState};
use apollo_storage::dto::{DeletedTask, Held, NewJudge, Renewal, TaskInput};
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Fence, Finish, Finished, OwnerScope};

use super::deletes::rows_of;
use super::judge_deletes::{cache_text, hash_of, screened};
use super::judges::{
    create_source, finish, judge_task, judged, new_judge, plant, race, source_ref, stored_hashes,
    subject,
};
use super::results::{TOKEN, field_slot, lease, slot};
use super::samples::sample;
use super::{Backend, on_every_backend};

const EVERY_OWNER: OwnerScope = OwnerScope::All;

fn key(subject: &str) -> KeyedHash {
    SubjectSecret::for_try().subject_key_hash(subject)
}

fn judge(name: &str) -> JudgeName {
    name.parse().unwrap()
}

fn owner(name: &str) -> OwnerScope {
    OwnerScope::Owner(name.into())
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

/// Stores `task` as a judge of the subject `about`, claimed as [`TOKEN`].
async fn create(backend: &Backend, task: &Task, about: &str) {
    let new = NewJudge {
        subject_key_hash: key(about),
        ..new_judge(vec![source_ref(1, "s1")])
    };
    create_with(backend, task, &new).await;
}

async fn create_with(backend: &Backend, task: &Task, new: &NewJudge) {
    let input = TaskInput {
        input: subject(&["s1"]).into(),
        passthrough: BTreeMap::from([("trace".into(), "t".into())]),
    };
    backend
        .store
        .create_task(task, &input, Some(new), Some(&lease(TOKEN)), Some("node-a"))
        .await
        .unwrap_or_else(|e| panic!("{}: creating `{}`: {e}", backend.name, task.id));
    let claim = Fence::Claim(TOKEN);
    backend.store.hold_plain(&task.id, claim).await;
}

/// A judge task of `judge`, with everything a caller can set.
fn full_task(id: &str, of: &str, owner: Option<&str>) -> Task {
    Task {
        judge: Some(judge(of)),
        owner: owner.map(str::to_string),
        request_id: Some(format!("request-{id}")),
        request_hash: Some("keyed".into()),
        metadata: BTreeMap::from([("note".into(), "n".into())]),
        ..judge_task(id)
    }
}

async fn fence(
    backend: &Backend, about: &str, of: Option<&str>, scope: &OwnerScope,
) -> Vec<String> {
    let of = of.map(judge);
    let hash = key(about);
    let fenced = backend.store.fence_subject(&hash, of.as_ref(), scope);
    sorted(fenced.await.unwrap())
}

async fn left(backend: &Backend, about: &str, of: Option<&str>, scope: &OwnerScope) -> Vec<String> {
    let of = of.map(judge);
    let hash = key(about);
    let tasks = backend.store.subject_tasks(&hash, of.as_ref(), scope);
    sorted(tasks.await.unwrap())
}

#[tokio::test]
async fn a_fence_leaves_the_tombstone_of_a_delete_and_stops_the_runner() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        for id in ["deleted", "finished", "queued", "running"] {
            create(&backend, &full_task(id, "spam", Some("alice")), "user-1").await;
        }
        let claim = Fence::Claim(TOKEN);
        let running = store.set_task_state("running", TaskState::Processing, claim);
        assert!(running.await.unwrap());
        let failed = Finish {
            error: Some(TaskError::fetch("unreachable")),
            threshold_version: Some(7),
            ..judged("high")
        };
        assert_eq!(
            finish(
                &backend,
                "finished",
                &Finish {
                    state: TaskState::Failed,
                    ..failed
                }
            )
            .await,
            Finished::Written
        );
        store.delete_task("deleted").await.unwrap();
        plant(&backend, "deleted", "updated_at", 5).await;
        let deleted = store.get_task("deleted").await.unwrap();
        let columns = backend.dump().await.task_columns("deleted");

        for id in ["finished", "queued", "running"] {
            plant(&backend, id, "updated_at", 5).await;
        }
        let mut before = BTreeMap::new();
        for id in ["finished", "queued", "running"] {
            let task = store.get_task(id).await.unwrap().unwrap();
            before.insert(id, (task, rows_of(&backend, id).await));
        }
        assert_eq!(
            fence(&backend, "user-1", None, &EVERY_OWNER).await,
            ["finished", "queued", "running"],
            "{name}"
        );

        let dump = backend.dump().await;
        for (id, (task, rows)) in before {
            let tomb = store.get_task(id).await.unwrap().unwrap();
            assert!(tomb.updated_at > 5, "{name}: {id}");
            let expected = Task {
                state: TaskState::Deleted,
                metadata: BTreeMap::new(),
                error: None,
                threshold_version: None,
                deadline_at: None,
                finished_at: None,
                updated_at: tomb.updated_at,
                ..task
            };
            assert_eq!(tomb, expected, "{name}: {id}");
            assert_eq!(dump.task_columns(id), columns, "{name}: {id}");
            assert_eq!(rows_of(&backend, id).await, rows, "{name}: {id}");
        }
        assert_eq!(store.get_task("deleted").await.unwrap(), deleted, "{name}");

        let held = [Held {
            task_id: "running".into(),
            token: TOKEN.into(),
        }];
        let renewed = store.renew_claims(&held, Duration::from_secs(60)).await;
        assert_eq!(renewed.unwrap(), [Renewal::Lost], "{name}");
        let dump = backend.dump().await;
        assert_eq!(
            finish(&backend, "running", &judged("high")).await,
            Finished::NotHeld,
            "{name}"
        );
        let screens = [(slot(0, "nsfw"), screened("a post"))];
        assert!(!store.write_batch("running", claim, &screens).await.unwrap());
        let output = Value::Classification(Classification::default());
        let hash = hash_of("a post");
        let cached = store.cache_store("running", &hash, "nsfw", "main", &output, claim);
        assert!(!cached.await.unwrap(), "{name}");
        assert_eq!(backend.dump().await, dump, "{name}: a late write landed");

        // Nothing is left to fence.
        assert_eq!(
            fence(&backend, "user-1", None, &EVERY_OWNER).await,
            [""; 0],
            "{name}"
        );
        assert_eq!(backend.dump().await, dump, "{name}");
    })
    .await;
}

#[tokio::test]
async fn only_the_named_judge_and_the_callers_own_tasks_are_reached() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        for (id, about, of, by) in [
            ("alice-spam", "user-1", "spam", Some("alice")),
            ("alice-harm", "user-1", "harm", Some("alice")),
            ("alice-other", "user-2", "spam", Some("alice")),
            ("bob-spam", "user-1", "spam", Some("bob")),
            ("nobody-spam", "user-1", "spam", None),
        ] {
            create(&backend, &full_task(id, of, by), about).await;
        }
        // Even one that somehow has the subject's hash.
        create_source(store, "classify").await;
        backend
            .execute(
                &format!(
                    "UPDATE tasks SET subject_key_hash = '{}', judge = 'spam', owner = 'alice'
                     WHERE id = 'classify'",
                    key("user-1").as_str()
                ),
                &format!(
                    "UPDATE tasks:classify SET subject_key_hash = '{}', judge = 'spam',
                         owner = 'alice'",
                    key("user-1").as_str()
                ),
            )
            .await;

        let everyones = ["alice-harm", "alice-spam", "bob-spam", "nobody-spam"];
        let alice = owner("alice");
        for (about, of, scope, expected) in [
            ("user-1", None, &EVERY_OWNER, &everyones[..]),
            ("user-1", Some("spam"), &EVERY_OWNER, &everyones[1..]),
            ("user-1", None, &alice, &everyones[..2]),
            ("user-1", Some("spam"), &alice, &everyones[1..2]),
            ("user-1", Some("gone"), &EVERY_OWNER, &[]),
            ("user-1", None, &owner("carol"), &[]),
            ("user-1", None, &owner(""), &[]),
            ("user-3", None, &EVERY_OWNER, &[]),
        ] {
            assert_eq!(
                left(&backend, about, of, scope).await,
                expected,
                "{name}: {about} {of:?} {scope:?}"
            );
        }

        for (of, scope, expected) in [
            (Some("gone"), &EVERY_OWNER, &[][..]),
            (None, &owner("carol"), &[]),
            (Some("spam"), &alice, &["alice-spam"]),
            (None, &alice, &["alice-harm"]),
            (None, &EVERY_OWNER, &["bob-spam", "nobody-spam"]),
        ] {
            assert_eq!(
                fence(&backend, "user-1", of, scope).await,
                expected,
                "{name}: {of:?} {scope:?}"
            );
        }
        for id in ["alice-other", "classify"] {
            let task = store.get_task(id).await.unwrap().unwrap();
            assert!(!task.state.is_terminal(), "{name}: {id}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_subjects_tasks_are_listed_until_their_deletes_are_complete() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let listed = async || left(&backend, "user-1", None, &EVERY_OWNER).await;
        for id in ["j1", "j2"] {
            create(&backend, &full_task(id, "spam", None), "user-1").await;
        }
        assert_eq!(
            finish(&backend, "j2", &judged("high")).await,
            Finished::Written
        );
        assert_eq!(listed().await, ["j1", "j2"], "{name}");
        fence(&backend, "user-1", None, &EVERY_OWNER).await;
        assert_eq!(listed().await, ["j1", "j2"], "{name}: fenced");
        store.delete_task("j1").await.unwrap();
        assert_eq!(listed().await, ["j2"], "{name}");
        store.delete_task("j2").await.unwrap();
        assert_eq!(listed().await, [""; 0], "{name}");

        // A delete that ran only half may leave any one of them.
        for (table, sqlite, surreal) in [
            (
                "task_inputs",
                "(task_id, spec_json) VALUES ('j1', '{}')",
                "task_inputs:j1 SET spec_json = '{}'",
            ),
            (
                "results",
                "(task_id, unit, step, model, from_model, state, basis)
                 VALUES ('j1', 'part:0', 'nsfw', 'nsfw', '', 'queued', 'calibrated')",
                "results:['j1', 'part:0', 'nsfw'] SET unit = 'part:0', step = 'nsfw'",
            ),
            (
                "samples",
                "(task_id, unit, step, idx, start_secs, end_secs, output_json, mr1)
                 VALUES ('j1', 'part:0', 'nsfw', 0, 0, 0, '{}', 'm')",
                "samples:['j1', 'part:0', 'nsfw', 0] SET idx = 0",
            ),
            (
                "outbox",
                "(task_id, state, delivered, created_at) VALUES ('j1', 'completed', 0, 0)",
                "outbox:j1 SET state = 'completed', delivered = false, created_at = 0",
            ),
            (
                "judgements",
                "(task_id, judgement_json, created_at) VALUES ('j1', '{}', 0)",
                "judgements:j1 SET judgement_json = '{}', created_at = 0",
            ),
            (
                "task_refs",
                "(task_id, part, source_id) VALUES ('j1', 0, 's1')",
                "task_refs:['j1', 0] SET part = 0, source_id = 's1'",
            ),
        ] {
            backend
                .execute(
                    &format!("INSERT INTO {table} {sqlite}"),
                    &format!("CREATE {surreal}, task_id = 'j1'"),
                )
                .await;
            assert_eq!(listed().await, ["j1"], "{name}: {table}");
            store.delete_task("j1").await.unwrap();
            assert_eq!(listed().await, [""; 0], "{name}: {table}");
        }
        assert_eq!(
            store.delete_task("j1").await.unwrap(),
            Some(DeletedTask::default())
        );
    })
    .await;
}

#[tokio::test]
async fn after_a_fence_and_a_delete_nothing_of_the_subject_is_left() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let texts = ["s3cret bio", "s3cret post", "s3cret copied text"];
        let mut about = subject(&["s1"]);
        about.fields[0].text = texts[0].into();
        about.parts[0].content = PartContent::Text(texts[1].into());
        about
            .attributes
            .insert("town".into(), AttributeValue::Text("s3cret town".into()));
        let mut source = source_ref(1, "s1");
        source.copy.as_mut().unwrap().text = Some(CopiedText {
            text: texts[2].into(),
            injection: None,
        });
        let new = NewJudge {
            subject_key_hash: key("s3cret user"),
            ..new_judge(vec![source])
        };
        let task = Task {
            metadata: BTreeMap::from([("note".into(), "s3cret note".into())]),
            ..full_task("j1", "spam", None)
        };
        let input = TaskInput {
            input: about.into(),
            passthrough: BTreeMap::from([("trace".into(), "s3cret trace".into())]),
        };
        store
            .create_task(&task, &input, Some(&new), Some(&lease(TOKEN)), None)
            .await
            .unwrap();
        let claim = Fence::Claim(TOKEN);
        store.hold_plain(&task.id, claim).await;
        let scan = slot(1, "ocr");
        let mut read = screened(texts[2]);
        read.value = Some(Value::Text(TextOutput::still(texts[2])));
        let screens = [
            (field_slot(0, "nsfw"), screened(texts[0])),
            (slot(0, "nsfw"), screened(texts[1])),
            (scan.clone(), read),
        ];
        assert!(store.write_batch("j1", claim, &screens).await.unwrap());
        let samples = [sample(0, 0.0, 0.0, 0.5)];
        let appended = store.append_samples("j1", &scan, "mr1-a", &samples, claim);
        assert!(appended.await.unwrap());
        for text in texts {
            cache_text(&backend, "j1", text).await;
        }
        let finished = finish(&backend, "j1", &judged("s3cret tier")).await;
        assert_eq!(finished, Finished::Written, "{name}");
        let hashes = texts.map(hash_of);
        let dump = backend.dump().await;
        for sent in texts
            .into_iter()
            .chain(["s3cret town", "s3cret note", "s3cret trace", "s3cret tier"])
            .chain(hashes.iter().map(String::as_str))
        {
            assert!(dump.holds(sent), "{name}: `{sent}` was never stored");
        }

        assert_eq!(
            fence(&backend, "s3cret user", None, &EVERY_OWNER).await,
            ["j1"]
        );
        let deleted = store.delete_task("j1").await.unwrap().unwrap();
        assert!(deleted.deleted_now, "{name}");
        assert_eq!(deleted.cache_entries, 6, "{name}");
        assert_eq!(rows_of(&backend, "j1").await, [0; 6], "{name}");
        let dump = backend.dump().await;
        for sent in hashes.iter().map(String::as_str).chain(["s3cret"]) {
            assert!(!dump.holds(sent), "{name}: `{sent}` is left in {dump:?}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_racing_a_finish_always_ends_with_a_tombstone() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        for round in 0u64..100 {
            let id = format!("j{round}");
            let about = format!("user-{round}");
            create(&backend, &full_task(&id, "spam", None), &about).await;
            let result = judged("high");
            let (finished, fenced) = race(
                round,
                finish(&backend, &id, &result),
                fence(&backend, &about, None, &EVERY_OWNER),
            )
            .await;
            assert_eq!(fenced, [id.as_str()], "{name} round {round}");
            let task = store.get_task(&id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Deleted, "{name} round {round}");
            assert_eq!(task.finished_at, None, "{name} round {round}");
            let judgement: Option<Judgement> = store.judgement(&id).await.unwrap();
            assert!(
                matches!(finished, Finished::Written | Finished::NotHeld),
                "{name} round {round}: {finished:?}"
            );
            assert_eq!(
                judgement.is_some(),
                finished == Finished::Written,
                "{name} round {round}"
            );
            assert_eq!(
                left(&backend, &about, None, &EVERY_OWNER).await,
                [id.as_str()]
            );
            store.delete_task(&id).await.unwrap();
            assert_eq!(rows_of(&backend, &id).await, [0; 6], "{name} round {round}");
            assert_eq!(left(&backend, &about, None, &EVERY_OWNER).await, [""; 0]);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fences_and_deletes_of_one_subject_at_once_report_each_task_at_most_once() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        for round in 0u64..15 {
            let about = format!("user-{round}");
            let ids: Vec<String> = (0..4).map(|n| format!("j{round:02}-{n}")).collect();
            for id in &ids {
                create(&backend, &full_task(id, "spam", None), &about).await;
            }
            let fences = async {
                tokio::join!(
                    fence(&backend, &about, None, &EVERY_OWNER),
                    fence(&backend, &about, None, &EVERY_OWNER),
                )
            };
            let ((one, two), deleted) = race(round, fences, store.delete_task(&ids[0])).await;
            assert!(deleted.unwrap().unwrap().deleted_now, "{name}");
            let both: Vec<&String> = one.iter().chain(&two).collect();
            let distinct: BTreeSet<&String> = both.iter().copied().collect();
            assert_eq!(both.len(), distinct.len(), "{name}: {one:?} {two:?}");
            assert!(ids[1..].iter().all(|id| distinct.contains(id)), "{name}");
            assert_eq!(left(&backend, &about, None, &EVERY_OWNER).await, ids[1..]);
        }
    })
    .await;
}

#[tokio::test]
async fn a_task_created_after_the_fence_is_found_by_the_next_one() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        create(&backend, &full_task("j1", "spam", None), "user-1").await;
        assert_eq!(
            fence(&backend, "user-1", None, &EVERY_OWNER).await,
            ["j1"],
            "{name}"
        );
        create(&backend, &full_task("j2", "spam", None), "user-1").await;
        assert_eq!(
            left(&backend, "user-1", None, &EVERY_OWNER).await,
            ["j1", "j2"]
        );
        assert_eq!(
            fence(&backend, "user-1", None, &EVERY_OWNER).await,
            ["j2"],
            "{name}"
        );
    })
    .await;
}

#[tokio::test]
async fn tasks_under_other_secrets_are_counted_per_owner_without_the_deleted_ones() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let secrets: [SecretId; 3] = [1, 5, 9].map(|n: u64| format!("{n:016x}").parse().unwrap());
        create_source(store, "classify").await;
        for (id, secret, by) in [
            ("a1", &secrets[0], Some("alice")),
            ("a5", &secrets[1], Some("alice")),
            ("a9", &secrets[2], Some("alice")),
            ("b1", &secrets[0], Some("bob")),
            ("n9", &secrets[2], None),
            ("gone", &secrets[0], Some("alice")),
        ] {
            let new = NewJudge {
                secret_id: secret.clone(),
                ..new_judge(Vec::new())
            };
            create_with(&backend, &full_task(id, "spam", by), &new).await;
        }
        store.delete_task("gone").await.unwrap();
        for (secret, scope, expected) in [
            (&secrets[1], &EVERY_OWNER, 4),
            (&secrets[0], &EVERY_OWNER, 3),
            (&secrets[2], &EVERY_OWNER, 3),
            (&secrets[1], &owner("alice"), 2),
            (&secrets[1], &owner("bob"), 1),
            (&secrets[0], &owner("bob"), 0),
            (&secrets[1], &owner("carol"), 0),
            (SubjectSecret::for_try().id(), &EVERY_OWNER, 5),
        ] {
            let counted = store.tasks_under_other_secrets(secret, scope).await;
            assert_eq!(counted.unwrap(), expected, "{name}: {secret:?} {scope:?}");
        }

        // Rows keep the secret their hashes were made with.
        store.publish_secret_id(&secrets[0], "a").await.unwrap();
        store.replace_secret_id(&secrets[1], "a").await.unwrap();
        let kept = stored_hashes(&backend, "a1").await.1;
        assert_eq!(kept.as_deref(), Some(secrets[0].as_str()), "{name}");
    })
    .await;
}
