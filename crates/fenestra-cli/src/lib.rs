//! Fenestra HTTP server: router assembly and shared state.

pub mod caller;
pub mod coverage;
mod coverage_crs;
pub mod handlers;
pub mod metrics;
pub mod openapi;
mod ptolemy_filter;
pub mod render;
pub mod source;

use axum::routing::{get, post};
use axum::{Router, middleware};
use coverage::CoverageCatalog;
use source::FeatureSource;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

/// Shared application state passed to every handler.
#[derive(Clone)]
pub struct AppState {
    pub source: Arc<dyn FeatureSource>,
    pub coverages: Arc<CoverageCatalog>,
    pub base_url: String,
}

/// Increment a named request counter.
pub fn metrics_counter(name: &'static str) {
    ::metrics::counter!(name).increment(1);
}

async fn health() -> &'static str {
    "OK"
}

async fn liveness() -> &'static str {
    "ok"
}

async fn readiness() -> &'static str {
    "ready"
}

/// Build the full OGC services router.
pub fn build_router(state: AppState) -> Router {
    let probes = Router::new()
        .route("/health", get(health))
        .route("/healthz", get(liveness))
        .route("/readyz", get(readiness))
        .route("/metrics", get(metrics::metrics_handler));
    Router::new()
        .route("/wms", get(handlers::wms))
        .route("/wcs", get(handlers::wcs))
        .route("/wfs", get(handlers::wfs))
        .route("/wmts", get(handlers::wmts))
        .route(
            "/wmts/{layer}/{tms}/{matrix}/{row}/{col}",
            get(handlers::wmts_rest),
        )
        .route("/ogc/", get(handlers::landing))
        .route("/ogc/api", get(handlers::openapi))
        .route("/ogc/conformance", get(handlers::conformance))
        .route("/ogc/collections", get(handlers::collections))
        .route("/ogc/collections/{id}", get(handlers::collection))
        .route("/ogc/collections/{id}/items", get(handlers::items))
        .route(
            "/ogc/collections/{id}/queryables",
            get(handlers::queryables),
        )
        .route(
            "/ogc/collections/{id}/items/{featureId}",
            get(handlers::item),
        )
        .route(
            "/ogc/collections/{id}/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}",
            get(handlers::collection_tile),
        )
        .route("/sld/symbology", post(handlers::sld_symbology))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state,
            caller::refuse_bad_token,
        ))
        .layer(middleware::from_fn_with_state(
            platform_auth::TokenGate::new(std::env::var_os("FENESTRA_JWT_SECRET").map(|secret| {
                let secret = secret
                    .into_string()
                    .unwrap_or_else(|_| panic!("FENESTRA_JWT_SECRET is set but not UTF-8"));
                platform_auth::check_signing_secret("FENESTRA_JWT_SECRET", &secret)
                    .unwrap_or_else(|error| panic!("{error}"));
                secret
            })),
            platform_auth::auth_middleware,
        ))
        .layer(middleware::from_fn(caller::read_caller))
        .merge(probes)
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
}
