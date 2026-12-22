use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fenestra_cli::caller::Caller;
use fenestra_cli::source::{Collection, FeatureQuery, FeatureSource, SourceError};
use fenestra_cli::{AppState, build_router};
use fenestra_core::Feature;
use std::sync::Arc;
use tower::ServiceExt;

struct EmptySource;

#[async_trait]
impl FeatureSource for EmptySource {
    async fn accepts_token_of(&self, _caller: &Caller) -> Result<bool, SourceError> {
        Ok(true)
    }

    async fn collections(&self, _caller: &Caller) -> Result<Vec<Collection>, SourceError> {
        Ok(Vec::new())
    }

    async fn features(
        &self,
        _caller: &Caller,
        layer: &str,
        _query: &FeatureQuery,
    ) -> Result<Vec<Feature>, SourceError> {
        Err(SourceError::NotFound(layer.to_string()))
    }
}

async fn status(uri: &str, method: &str, authorization: Option<&str>) -> StatusCode {
    let state = AppState {
        source: Arc::new(EmptySource),
        coverages: Arc::new(fenestra_cli::coverage::CoverageCatalog::new(
            "nonexistent-coverage-dir",
        )),
        base_url: "http://localhost:8080".into(),
    };
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    build_router(state)
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

// signed with the test secret: {"sub":"ada","exp":4102444800,"role":"viewer"}
const VIEWER_TOKEN: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJhZGEiLCJleHAiOjQxMDI0NDQ4MDAsInJvbGUiOiJ2aWV3ZXIifQ.o43-kPjNeOWU5_03fET_50t_c5vY9kuorUfzJ1lxrB0";

#[tokio::test]
async fn every_service_needs_a_platform_token_when_auth_is_on() {
    // cargo runs every test in this file in one process, so this env var reaches all of them
    unsafe {
        std::env::set_var(
            "FENESTRA_JWT_SECRET",
            "test-secret-0123456789abcdef0123456789abcdef",
        )
    };

    assert_eq!(
        status("/sld/symbology", "POST", None).await,
        StatusCode::UNAUTHORIZED,
        "the conversion endpoint is behind the same middleware as the OGC services"
    );
    assert_eq!(
        status("/health", "GET", None).await,
        StatusCode::OK,
        "health stays public"
    );

    let basic = |password: &str| format!("Basic {}", STANDARD.encode(format!("qgis:{password}")));
    for accepted in [format!("Bearer {VIEWER_TOKEN}"), basic(VIEWER_TOKEN)] {
        assert_eq!(
            status("/ogc/collections", "GET", Some(&accepted)).await,
            StatusCode::OK
        );
    }
    // EmptySource accepts every token, so these are refused by the signature check
    for refused in ["Bearer ptk_key".to_string(), basic("ptk_key"), basic("")] {
        assert_eq!(
            status("/ogc/collections", "GET", Some(&refused)).await,
            StatusCode::UNAUTHORIZED,
            "{refused}"
        );
    }

    unsafe { std::env::remove_var("FENESTRA_JWT_SECRET") };
}
