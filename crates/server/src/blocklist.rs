//! gRPC `Blocklist` service: `CreateList`, `AddHashes`, `RemoveHashes`,
//! `RemoveByReference`, `AddTaskHashes`, `ListHashes`, `GetVersion` and
//! `GetHash`, on the PDQ blocklists kept in the database (`pdq` models with
//! `hash_source = "database"`).
//!
//! Only subjects listed in `[auth].blocklist_subjects` may call it, reads
//! included: everyone else gets `PERMISSION_DENIED`, and so does everyone with
//! authentication disabled, since a caller with no token could otherwise
//! empty a list one call at a time. Each call is for a list a model of this
//! instance matches against (else `FAILED_PRECONDITION`). `AddTaskHashes`
//! also needs the task to be one the caller may read, as `GetTask` does:
//! its own, or any as an admin (else `NOT_FOUND`).

use tonic::service::interceptor::InterceptedService;
use tonic::{Request, Response, Status};

use apollo_engine::Engine;
use apollo_proto::blocklist_server::{Blocklist, BlocklistServer};
use apollo_proto::{
    AddHashesRequest, AddTaskHashesRequest, BlockedHash, BlocklistInfo, CreateListRequest,
    GetHashRequest, GetVersionRequest, ListHashesRequest, ListHashesResponse,
    RemoveByReferenceRequest, RemoveHashesRequest, WriteHashesResponse,
};

use crate::auth::{AuthInterceptor, Caller};
use crate::convert;
use crate::service::{caller, engine_to_status, visible_task};

/// The `Blocklist` service implementation, wrapping the engine.
#[derive(Clone)]
pub struct BlocklistService {
    engine: Engine,
}

impl BlocklistService {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

/// The subject of a caller allowed to use the service: one listed in
/// `[auth].blocklist_subjects`. `PERMISSION_DENIED` for anyone else, and when
/// authentication is disabled (no caller).
fn require_blocklist_writer<T>(request: &Request<T>) -> Result<String, Status> {
    match request.extensions().get::<Caller>() {
        Some(c) if c.blocklist_writer => Ok(c.subject.clone()),
        Some(_) => Err(Status::permission_denied(
            "only the subjects in [auth].blocklist_subjects may use the Blocklist service",
        )),
        None => Err(Status::permission_denied(
            "the Blocklist service needs authentication, which is disabled on this server",
        )),
    }
}

#[tonic::async_trait]
impl Blocklist for BlocklistService {
    async fn create_list(
        &self,
        request: Request<CreateListRequest>,
    ) -> Result<Response<BlocklistInfo>, Status> {
        let subject = require_blocklist_writer(&request)?;
        let list =
            convert::list_name(request.into_inner().list).map_err(Status::invalid_argument)?;
        let header = self
            .engine
            .blocklist_create(&list, &subject)
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(convert::list_info_to_proto(header)))
    }

    async fn add_hashes(
        &self,
        request: Request<AddHashesRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = require_blocklist_writer(&request)?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(req.list).map_err(invalid)?;
        let adds = convert::hashes_from_proto(req.hashes).map_err(invalid)?;
        let written = self
            .engine
            .blocklist_add(&list, adds, &subject)
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(convert::list_version_to_proto(written)))
    }

    async fn remove_hashes(
        &self,
        request: Request<RemoveHashesRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = require_blocklist_writer(&request)?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(req.list).map_err(invalid)?;
        let removes = convert::removals_from_proto(req.hashes).map_err(invalid)?;
        let written = self
            .engine
            .blocklist_remove(&list, removes, &subject)
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(convert::list_version_to_proto(written)))
    }

    async fn remove_by_reference(
        &self,
        request: Request<RemoveByReferenceRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = require_blocklist_writer(&request)?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(req.list).map_err(invalid)?;
        let reference = convert::removal_reference(req.reference).map_err(invalid)?;
        let written = self
            .engine
            .blocklist_remove_reference(&list, &reference, &subject)
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(convert::list_version_to_proto(written)))
    }

    async fn add_task_hashes(
        &self,
        request: Request<AddTaskHashesRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = require_blocklist_writer(&request)?;
        let caller = caller(&request);
        let write = convert::task_hashes_from_proto(request.into_inner())
            .map_err(Status::invalid_argument)?;
        // Before anything is said about the task: one the caller may not
        // read is missing.
        let task = visible_task(&self.engine, &write.task_id, caller.as_ref()).await?;
        let written = self
            .engine
            .blocklist_add_task(
                &write.list,
                &task,
                &write.pick,
                write.category,
                write.reference,
                &subject,
            )
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(convert::list_version_to_proto(written)))
    }

    async fn list_hashes(
        &self,
        request: Request<ListHashesRequest>,
    ) -> Result<Response<ListHashesResponse>, Status> {
        require_blocklist_writer(&request)?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(req.list).map_err(invalid)?;
        let (after, limit) = convert::hash_page(&req.page_token, req.page_size).map_err(invalid)?;
        // One more than the page, to tell whether another follows.
        let (entries, header) = self
            .engine
            .blocklist_page(&list, after.as_deref(), limit + 1)
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(convert::hash_page_to_proto(
            entries,
            limit,
            header.version,
        )))
    }

    async fn get_version(
        &self,
        request: Request<GetVersionRequest>,
    ) -> Result<Response<BlocklistInfo>, Status> {
        require_blocklist_writer(&request)?;
        let list =
            convert::list_name(request.into_inner().list).map_err(Status::invalid_argument)?;
        let header = self
            .engine
            .blocklist_version(&list)
            .await
            .map_err(engine_to_status)?;
        Ok(Response::new(convert::list_info_to_proto(header)))
    }

    async fn get_hash(
        &self,
        request: Request<GetHashRequest>,
    ) -> Result<Response<BlockedHash>, Status> {
        require_blocklist_writer(&request)?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(req.list).map_err(invalid)?;
        let hash = convert::lookup_hash(&req.hash).map_err(invalid)?;
        let entry = self
            .engine
            .blocklist_get(&list, &hash)
            .await
            .map_err(engine_to_status)?
            .ok_or_else(|| {
                Status::not_found(format!("blocklist '{list}' doesn't have the hash"))
            })?;
        Ok(Response::new(convert::blocked_hash_to_proto(entry)))
    }
}

/// Wrap an [`Engine`] as the `Blocklist` tonic service with the PASETO auth
/// interceptor applied, ready to `add_service` to a `Server`.
pub fn blocklist_service(
    engine: Engine,
    auth: AuthInterceptor,
) -> InterceptedService<BlocklistServer<BlocklistService>, AuthInterceptor> {
    BlocklistServer::with_interceptor(BlocklistService::new(engine), auth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use tonic::Code;

    use crate::auth::AuthSettings;
    use crate::service::tests::{
        Fixture, as_caller_with as as_caller, ends_within, fixture_with, serve_stoppable,
        serve_stoppable_with,
    };

    /// A `pdq` model matching against the list `known` in the database.
    const CONFIG: &str = "[blocklist]\npoll_secs = 3600\n\
        [models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
        categories = { 1 = \"known\", 2 = \"other\" }\n";

    async fn service() -> (Fixture, BlocklistService) {
        let f = fixture_with(CONFIG).await;
        let svc = BlocklistService::new(f.engine.clone());
        (f, svc)
    }

    /// `msg` from a subject in `[auth].blocklist_subjects`.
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

    /// The code every RPC answers a caller (`subject`, `admin`, `writer`) with.
    async fn codes(
        svc: &BlocklistService,
        subject: Option<&str>,
        admin: bool,
        writer: bool,
    ) -> [Code; 6] {
        let caller = |msg| as_caller(msg, subject, admin, writer);
        [
            code(svc.create_list(caller(create("known"))).await),
            code(
                svc.add_hashes(as_caller(
                    add("known", vec![entry(&hash(1), 1)]),
                    subject,
                    admin,
                    writer,
                ))
                .await,
            ),
            code(
                svc.get_hash(as_caller(get("known", &hash(1)), subject, admin, writer))
                    .await,
            ),
            code(
                svc.remove_hashes(as_caller(
                    remove("known", vec![hash(1)]),
                    subject,
                    admin,
                    writer,
                ))
                .await,
            ),
            code(
                svc.list_hashes(as_caller(page("known", 0, ""), subject, admin, writer))
                    .await,
            ),
            code(
                svc.get_version(as_caller(version("known"), subject, admin, writer))
                    .await,
            ),
        ]
    }

    #[tokio::test]
    async fn only_blocklist_subjects_may_call_it() {
        let (_f, svc) = service().await;
        let denied = [Code::PermissionDenied; 6];
        // No caller (authentication disabled), another subject, and an admin
        // who isn't a blocklist subject: refused, reads included.
        assert_eq!(codes(&svc, None, false, false).await, denied);
        assert_eq!(codes(&svc, Some("alice"), false, false).await, denied);
        assert_eq!(codes(&svc, Some("ops"), true, false).await, denied);
        // Nothing was written: the list still doesn't exist.
        let err = svc.get_version(writer(version("known"))).await.unwrap_err();
        assert_eq!(err.code(), Code::NotFound, "{err:?}");

        assert_eq!(codes(&svc, Some("lists"), false, true).await, [Code::Ok; 6]);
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
        f: &Fixture,
        id: &str,
        owner: Option<&str>,
        state: apollo_domain::TaskState,
        hashes: &[String],
    ) {
        use apollo_domain::{
            Classification, Input, Item, ItemState, ModelOutput, ModelResult, PerceptualHash, Url,
        };
        let input = Input::Image(Url {
            main: "https://example.com/a.png".into(),
            fallback: None,
        });
        let mut task = apollo_domain::Task::new(
            id,
            vec![Item::new(input, vec!["hash".into()], None)],
            owner.map(str::to_string),
        );
        task.state = state;
        task.items[0].state = ItemState::Completed;
        let output = Classification {
            hashes: hashes
                .iter()
                .map(|h| PerceptualHash {
                    hash: h.clone(),
                    quality: 100,
                    at: 0.0,
                })
                .collect(),
            ..Classification::default()
        };
        task.items[0].results.insert(
            "hash".into(),
            ModelResult::done(ModelOutput::Classification(output)),
        );
        f.storage.create_task(&task, None, None).await.unwrap();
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
        use apollo_domain::TaskState;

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

        // Another's task, or none: missing, as GetTask says, whatever else
        // the request asks.
        for req in [
            from_task("alices", 1, ""),
            from_task("nope", 1, ""),
            AddTaskHashesRequest {
                hashes: vec![hash(9)],
                ..from_task("alices", 1, "")
            },
            from_task("alices", 9, ""),
        ] {
            let err = svc.add_task_hashes(writer(req)).await.unwrap_err();
            assert_eq!(err.code(), Code::NotFound, "{err:?}");
            assert!(err.message().ends_with("not found"), "{err:?}");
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
    }

    #[tokio::test]
    async fn an_add_past_max_entries_is_refused_for_good() {
        let f =
            fixture_with(&CONFIG.replace("poll_secs = 3600", "poll_secs = 3600\nmax_entries = 1"))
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
    async fn with_auth_only_a_blocklist_subjects_token_gets_in() {
        use pasetors::keys::{AsymmetricKeyPair, Generate};
        use pasetors::paserk::FormatAsPaserk;
        use pasetors::version4::V4;

        let pair = AsymmetricKeyPair::<V4>::generate().unwrap();
        let (mut public, mut secret) = (String::new(), String::new());
        pair.public.fmt(&mut public).unwrap();
        pair.secret.fmt(&mut secret).unwrap();
        let auth = AuthInterceptor::new(AuthSettings {
            public_key: public,
            admin_subjects: vec!["ops".into()],
            blocklist_subjects: vec!["lists".into()],
            revocation_file: None,
            shared_revocations: None,
        })
        .unwrap();
        let f = fixture_with(CONFIG).await;
        let (url, _addr, served) =
            serve_stoppable_with(&f.engine, Duration::from_secs(5), auth).await;
        let client = |subject: &str| {
            apollo_client::Client::builder(url.clone())
                .secret_key(secret.clone())
                .subject(subject)
                .build()
        };

        // An admin and a plain subject are refused, reads included.
        for subject in ["ops", "alice"] {
            let c = client(subject).await.unwrap();
            match c.create_blocklist("known").await {
                Err(apollo_client::ClientError::Status(s)) => {
                    assert_eq!(s.code(), Code::PermissionDenied, "{subject}: {s:?}")
                }
                other => panic!("{subject}: expected PERMISSION_DENIED, got {other:?}"),
            }
            match c.blocklist_version("known").await {
                Err(apollo_client::ClientError::Status(s)) => {
                    assert_eq!(s.code(), Code::PermissionDenied, "{subject}: {s:?}")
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
                assert_eq!(s.code(), Code::NotFound, "{s:?}")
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
                assert_eq!(s.code(), Code::NotFound, "{s:?}")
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

        let f = fixture_with(CONFIG).await;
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
        assert!(
            ["apollo.v1.Blocklist", "apollo.v1.Inference"]
                .iter()
                .all(|n| names.iter().any(|m| m == n)),
            "{names:?}"
        );
        drop(answers);

        // Served, with the auth this server has: none, so it is refused.
        let client = apollo_client::Client::connect(url).await.unwrap();
        match client.blocklist_version("known").await {
            Err(apollo_client::ClientError::Status(s)) => {
                assert_eq!(s.code(), Code::PermissionDenied, "{s:?}")
            }
            other => panic!("expected PERMISSION_DENIED, got {other:?}"),
        }

        f.engine.lifecycle().stopping();
        ends_within(served, Duration::from_secs(10)).await;
    }
}
