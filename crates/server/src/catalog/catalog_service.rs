//! gRPC `Catalog` service: `Get`, the models and judges of this instance.
//! Any authenticated caller may read it; it needs no scope.

use tonic::service::interceptor::InterceptedService;
use tonic::{Request, Response, Status};

use apollo_engine::lifecycle::Engine;
use apollo_proto::catalog_server::{Catalog, CatalogServer};
use apollo_proto::{CatalogReply, CatalogRequest};

use crate::auth::AuthInterceptor;
use crate::convert::catalog_reply_to_proto;

/// The `Catalog` service, on the new engine handle.
#[derive(Clone)]
pub struct CatalogService {
    engine: Engine,
}

impl CatalogService {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

#[tonic::async_trait]
impl Catalog for CatalogService {
    async fn get(
        &self, _request: Request<CatalogRequest>,
    ) -> Result<Response<CatalogReply>, Status> {
        Ok(Response::new(catalog_reply_to_proto(
            self.engine.catalog(),
            self.engine.catalog_judges(),
        )))
    }
}

/// Wrap an [`Engine`] as the `Catalog` tonic service with the PASETO auth
/// interceptor applied, ready to `add_service` to a `Server`.
pub fn catalog_service(
    engine: Engine, auth: AuthInterceptor,
) -> InterceptedService<CatalogServer<CatalogService>, AuthInterceptor> {
    CatalogServer::with_interceptor(CatalogService::new(engine), auth)
}
