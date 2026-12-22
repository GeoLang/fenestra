use fenestra_cli::coverage::CoverageCatalog;
use fenestra_cli::source::PtolemyFeatureSource;
use fenestra_cli::{AppState, build_router};
use std::sync::Arc;

fn refusal(secret: &str) -> Option<String> {
    // FENESTRA_JWT_SECRET is process-wide and this binary has one test
    unsafe { std::env::set_var("FENESTRA_JWT_SECRET", secret) };
    std::panic::catch_unwind(|| {
        build_router(AppState {
            source: Arc::new(PtolemyFeatureSource::new("http://localhost:1")),
            coverages: Arc::new(CoverageCatalog::new("nonexistent-coverage-dir")),
            base_url: "http://localhost:8080".into(),
        })
    })
    .err()
    .map(|panic| *panic.downcast::<String>().unwrap())
}

#[tokio::test]
async fn a_blank_or_short_secret_refuses_to_build_the_router() {
    for blank in ["", " ".repeat(32).as_str()] {
        assert_eq!(
            refusal(blank).as_deref(),
            Some("FENESTRA_JWT_SECRET is empty or only whitespace")
        );
    }
    assert_eq!(
        refusal(&"s".repeat(31)).as_deref(),
        Some("FENESTRA_JWT_SECRET is 31 bytes, need at least 32")
    );
    assert_eq!(refusal(&"s".repeat(32)), None);
}
