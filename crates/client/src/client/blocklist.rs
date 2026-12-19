//! The PDQ blocklists in the server's database, which its `pdq` models
//! with `hash_source = "database"` match against. Only subjects in the
//! `blocklist` scope of the server's `[auth.scopes]` may call these, reads
//! included.

use apollo_proto::{
    AddHashesRequest, AddTaskHashesRequest, BlockedHash, BlocklistInfo, CreateListRequest,
    GetHashRequest, GetVersionRequest, ListHashesRequest, ListHashesResponse,
    RemoveByReferenceRequest, RemoveHashesRequest, WriteHashesResponse,
};

use super::client::Client;
use crate::error::ClientError;

impl Client {
    /// Create the blocklist `list` (version 0, no hashes) unless it exists.
    /// Returns it.
    pub async fn create_blocklist(
        &self, list: impl Into<String>,
    ) -> Result<BlocklistInfo, ClientError> {
        let req = self.request(CreateListRequest { list: list.into() })?;
        Ok(self.blocklist.clone().create_list(req).await?.into_inner())
    }

    /// Add `hashes` to the blocklist `list` (or change their category or
    /// reference), at most 5000 per call, under one new version. The server
    /// that answers matches against them once this returns; the others
    /// follow within their `[blocklist].poll_secs`.
    pub async fn add_blocked_hashes(
        &self, list: impl Into<String>, hashes: Vec<BlockedHash>,
    ) -> Result<WriteHashesResponse, ClientError> {
        let req = self.request(AddHashesRequest {
            list: list.into(),
            hashes,
        })?;
        Ok(self.blocklist.clone().add_hashes(req).await?.into_inner())
    }

    /// Remove `hashes` from the blocklist `list`, at most 5000 per call,
    /// under one new version.
    pub async fn remove_blocked_hashes(
        &self, list: impl Into<String>, hashes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<WriteHashesResponse, ClientError> {
        let req = self.request(RemoveHashesRequest {
            list: list.into(),
            hashes: hashes.into_iter().map(Into::into).collect(),
        })?;
        Ok(self
            .blocklist
            .clone()
            .remove_hashes(req)
            .await?
            .into_inner())
    }

    /// Remove every hash of the blocklist `list` whose reference is
    /// `reference` (1 to 256 bytes, compared exactly), however many, under
    /// one new version; `changed` says how many. A reference no hash has
    /// changes nothing.
    pub async fn remove_blocked_reference(
        &self, list: impl Into<String>, reference: impl Into<String>,
    ) -> Result<WriteHashesResponse, ClientError> {
        let req = self.request(RemoveByReferenceRequest {
            list: list.into(),
            reference: reference.into(),
        })?;
        Ok(self
            .blocklist
            .clone()
            .remove_by_reference(req)
            .await?
            .into_inner())
    }

    /// Add the PDQ hashes a finished task's `pdq` models returned (with
    /// `emit_hashes`) to a blocklist: those `request` selects (its `model`,
    /// `hashes`, `from` and `to`; all of them when left empty), with its
    /// `category` and `reference`. The task must be one this client may
    /// read with [`Client::get_task`].
    pub async fn add_task_hashes(
        &self, request: AddTaskHashesRequest,
    ) -> Result<WriteHashesResponse, ClientError> {
        let req = self.request(request)?;
        Ok(self
            .blocklist
            .clone()
            .add_task_hashes(req)
            .await?
            .into_inner())
    }

    /// A blocklist's hashes in hash order, a page at a time (pass the
    /// response's `next_page_token` as the next request's `page_token`).
    pub async fn list_blocked_hashes(
        &self, request: ListHashesRequest,
    ) -> Result<ListHashesResponse, ClientError> {
        let req = self.request(request)?;
        Ok(self.blocklist.clone().list_hashes(req).await?.into_inner())
    }

    /// The blocklist `list`'s version and size.
    pub async fn blocklist_version(
        &self, list: impl Into<String>,
    ) -> Result<BlocklistInfo, ClientError> {
        let req = self.request(GetVersionRequest { list: list.into() })?;
        Ok(self.blocklist.clone().get_version(req).await?.into_inner())
    }

    /// The entry for `hash` on the blocklist `list`, with its category and
    /// reference: say, one a result's `matches` names. `NOT_FOUND` when the
    /// list doesn't have it (never added, or removed).
    pub async fn get_blocked_hash(
        &self, list: impl Into<String>, hash: impl Into<String>,
    ) -> Result<BlockedHash, ClientError> {
        let req = self.request(GetHashRequest {
            list: list.into(),
            hash: hash.into(),
        })?;
        Ok(self.blocklist.clone().get_hash(req).await?.into_inner())
    }
}
