//! gRPC `Blocklist` service: `CreateList`, `AddHashes`, `RemoveHashes`,
//! `RemoveByReference`, `AddTaskHashes`, `ListHashes`, `GetVersion` and
//! `GetHash`, on the PDQ blocklists kept in the database (`pdq` models with
//! `hash_source = "database"`).
//!
//! Only subjects in the `[auth.scopes]` `blocklist` scope may call it, reads
//! included: everyone else gets `PERMISSION_DENIED`, and so does everyone with
//! authentication disabled, since a caller with no token could otherwise
//! empty a list one call at a time. Each call is for a list a model of this
//! instance matches against (else `FAILED_PRECONDITION`). `AddTaskHashes`
//! also needs the task to be one the caller may read, as `GetTask` does:
//! its own, or any as an admin (else `NOT_FOUND`).

use tonic::service::interceptor::InterceptedService;
use tonic::{Request, Response, Status};

use apollo_domain::PdqHex;
use apollo_engine::EngineError;
use apollo_engine::lifecycle::Engine;
use apollo_engine::tasks::TaskView;
use apollo_proto::blocklist_server::{Blocklist, BlocklistServer};
use apollo_proto::{
    AddHashesRequest, AddTaskHashesRequest, BlockedHash, BlocklistInfo, CreateListRequest,
    GetHashRequest, GetVersionRequest, ListHashesRequest, ListHashesResponse,
    RemoveByReferenceRequest, RemoveHashesRequest, WriteHashesResponse,
};

use crate::auth::AuthInterceptor;
use crate::convert::{self, TaskHashesWrite};
use crate::ext::{EngineErrorExt, EngineExt, RequestExt};

/// The `Blocklist` service, on the new engine handle.
#[derive(Clone)]
pub struct BlocklistService {
    engine: Engine,
}

impl BlocklistService {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

#[tonic::async_trait]
impl Blocklist for BlocklistService {
    async fn create_list(
        &self, request: Request<CreateListRequest>,
    ) -> Result<Response<BlocklistInfo>, Status> {
        let subject = request.blocklist_writer()?;
        let list =
            convert::list_name(&request.into_inner().list).map_err(Status::invalid_argument)?;
        let header = self
            .engine
            .blocklist_create(list.as_str(), &subject)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::list_info_to_proto(header)))
    }

    async fn add_hashes(
        &self, request: Request<AddHashesRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = request.blocklist_writer()?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(&req.list).map_err(invalid)?;
        let adds = convert::hashes_from_proto(req.hashes).map_err(invalid)?;
        let written = self
            .engine
            .blocklist_add(list.as_str(), adds, &subject)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::list_version_to_proto(&written)))
    }

    async fn remove_hashes(
        &self, request: Request<RemoveHashesRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = request.blocklist_writer()?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(&req.list).map_err(invalid)?;
        let removes = convert::removals_from_proto(&req.hashes).map_err(invalid)?;
        let written = self
            .engine
            .blocklist_remove(list.as_str(), removes, &subject)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::list_version_to_proto(&written)))
    }

    async fn remove_by_reference(
        &self, request: Request<RemoveByReferenceRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = request.blocklist_writer()?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(&req.list).map_err(invalid)?;
        let reference = convert::removal_reference(req.reference).map_err(invalid)?;
        let written = self
            .engine
            .blocklist_remove_reference(list.as_str(), &reference, &subject)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::list_version_to_proto(&written)))
    }

    async fn add_task_hashes(
        &self, request: Request<AddTaskHashesRequest>,
    ) -> Result<Response<WriteHashesResponse>, Status> {
        let subject = request.blocklist_writer()?;
        let caller = request.caller();
        let write =
            TaskHashesWrite::try_from(request.into_inner()).map_err(Status::invalid_argument)?;
        // Before anything is said about the task: one the caller may not
        // read is missing. Its hashes come from its results.
        let task = self
            .engine
            .visible(&write.task_id, caller.as_ref(), TaskView::Default)
            .await?
            .task;
        let written = self
            .engine
            .blocklist_add_task(
                write.list.as_str(),
                &task,
                &write.pick,
                write.category,
                write.reference,
                &subject,
            )
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::list_version_to_proto(&written)))
    }

    async fn list_hashes(
        &self, request: Request<ListHashesRequest>,
    ) -> Result<Response<ListHashesResponse>, Status> {
        request.blocklist_writer()?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(&req.list).map_err(invalid)?;
        let (after, limit) = convert::hash_page(&req.page_token, req.page_size).map_err(invalid)?;
        // One more than the page, to tell whether another follows.
        let (entries, header) = self
            .engine
            .blocklist_page(list.as_str(), after.as_ref().map(PdqHex::as_str), limit + 1)
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::hash_page_to_proto(
            entries, limit, header.version,
        )))
    }

    async fn get_version(
        &self, request: Request<GetVersionRequest>,
    ) -> Result<Response<BlocklistInfo>, Status> {
        request.blocklist_writer()?;
        let list =
            convert::list_name(&request.into_inner().list).map_err(Status::invalid_argument)?;
        let header = self
            .engine
            .blocklist_version(list.as_str())
            .await
            .map_err(EngineError::into_status)?;
        Ok(Response::new(convert::list_info_to_proto(header)))
    }

    async fn get_hash(
        &self, request: Request<GetHashRequest>,
    ) -> Result<Response<BlockedHash>, Status> {
        request.blocklist_writer()?;
        let req = request.into_inner();
        let invalid = Status::invalid_argument;
        let list = convert::list_name(&req.list).map_err(invalid)?;
        let hash = convert::lookup_hash(&req.hash).map_err(invalid)?;
        let entry = self
            .engine
            .blocklist_get(list.as_str(), hash.as_str())
            .await
            .map_err(EngineError::into_status)?
            .ok_or_else(|| {
                Status::not_found(format!("blocklist '{list}' doesn't have the hash"))
            })?;
        Ok(Response::new(convert::blocked_hash_to_proto(entry)))
    }
}

/// Wrap an [`Engine`] as the `Blocklist` tonic service with the PASETO auth
/// interceptor applied, ready to `add_service` to a `Server`.
pub fn blocklist_service(
    engine: Engine, auth: AuthInterceptor,
) -> InterceptedService<BlocklistServer<BlocklistService>, AuthInterceptor> {
    BlocklistServer::with_interceptor(BlocklistService::new(engine), auth)
}
