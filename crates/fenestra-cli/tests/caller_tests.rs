use axum::body::{Body, to_bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fenestra_cli::coverage::CoverageCatalog;
use fenestra_cli::source::PtolemyFeatureSource;
use fenestra_cli::{AppState, build_router};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const READER_KEY: &str = "ptk_reader";
const OTHER_KEY: &str = "ptk_other";
const TOOL_TOKEN: &str = "tool.jwt";

const ROADS: &str = "019b4a10-0000-7000-8000-000000000001";
const PRIVATE_SITES: &str = "019b4a10-0000-7000-8000-000000000002";
const PUBLIC_SITES: &str = "019b4a10-0000-7000-8000-000000000003";
const ABSENT: &str = "019b4a10-0000-7000-8000-000000000004";

#[derive(Clone, Default)]
struct StubPtolemy {
    received: Arc<Mutex<Vec<HeaderMap>>>,
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .map(|value| value.to_str().unwrap().strip_prefix("Bearer ").unwrap())
}

fn reads_private(headers: &HeaderMap) -> bool {
    matches!(bearer(headers), Some(READER_KEY | TOOL_TOKEN))
}

async fn projects(State(stub): State<StubPtolemy>, headers: HeaderMap) -> StatusCode {
    stub.received.lock().unwrap().push(headers.clone());
    match bearer(&headers) {
        Some(READER_KEY | OTHER_KEY) => StatusCode::OK,
        Some(TOOL_TOKEN) => StatusCode::FORBIDDEN,
        _ => StatusCode::UNAUTHORIZED,
    }
}

async fn datasets(State(stub): State<StubPtolemy>, headers: HeaderMap) -> Json<Value> {
    stub.received.lock().unwrap().push(headers.clone());
    let mut listed = vec![
        json!({"id": ROADS, "name": "roads", "geometry_type": "point"}),
        json!({"id": PUBLIC_SITES, "name": "sites", "geometry_type": "point"}),
    ];
    if reads_private(&headers) {
        listed.push(json!({"id": PRIVATE_SITES, "name": "sites", "geometry_type": "point"}));
    }
    Json(json!(listed))
}

async fn dataset_content(
    State(stub): State<StubPtolemy>,
    Path(dataset): Path<String>,
    headers: HeaderMap,
    body: Value,
) -> Response {
    stub.received.lock().unwrap().push(headers.clone());
    let is_listed = [ROADS, PUBLIC_SITES].contains(&dataset.as_str())
        || dataset == PRIVATE_SITES && reads_private(&headers);
    if !is_listed {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(body).into_response()
}

impl StubPtolemy {
    fn router(&self) -> Router {
        let branches = |stub, Path(dataset): Path<String>, headers| {
            let main = json!([{"id": dataset, "name": "main"}]);
            dataset_content(stub, Path(dataset), headers, main)
        };
        let schema = |stub, path, headers| dataset_content(stub, path, headers, Value::Null);
        let items = |stub, Path(dataset): Path<String>, headers| {
            let feature = json!({
                "type": "Feature", "id": format!("feature of {dataset}"), "properties": {"rent": 5200},
                "geometry": {"type": "Point", "coordinates": [7.42, 43.73]}
            });
            dataset_content(stub, Path(dataset), headers, json!({"features": [feature]}))
        };
        Router::new()
            .route("/api/v1/projects", get(projects))
            .route("/api/v1/datasets", get(datasets))
            .route("/api/v1/datasets/{id}/branches", get(branches))
            .route("/api/v1/datasets/{id}/schema", get(schema))
            .route("/api/v1/ogc/collections/{id}/items", get(items))
            .route("/api/v1/branches/{id}/features/filter", post(items))
            .with_state(self.clone())
    }

    async fn fenestra(&self) -> Router {
        fenestra_over(self.router()).await
    }
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

async fn fenestra_over(ptolemy: Router) -> Router {
    build_router(AppState {
        source: Arc::new(PtolemyFeatureSource::new(serve(ptolemy).await)),
        coverages: Arc::new(CoverageCatalog::new("nonexistent-coverage-dir")),
        base_url: "http://localhost:8080".into(),
    })
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn fetch(app: &Router, uri: &str, headers: &[(&str, &str)]) -> Answer {
    let mut request = Request::builder().uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    Answer {
        status: response.status(),
        headers: response.headers().clone(),
        body: to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    }
}

fn basic(password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("qgis:{password}")))
}

const LISTINGS: [&str; 5] = [
    "/wms?request=GetCapabilities",
    "/wfs?request=GetCapabilities",
    "/wfs?request=DescribeFeatureType",
    "/wmts?request=GetCapabilities",
    "/ogc/collections",
];

fn feature_info_request(layer: &str, format: &str) -> String {
    // the site at 7.42, 43.73 is in the centre of the map
    format!(
        "/wms?request=GetFeatureInfo&version=1.3.0&layers={layer}&query_layers={layer}\
         &crs=EPSG:4326&bbox=43.72,7.41,43.74,7.43&width=101&height=101&i=50&j=50\
         &info_format={format}"
    )
}

fn data_requests(layer: &str) -> [String; 13] {
    [
        format!("/wms?request=GetMap&layers={layer}&crs=EPSG:4326&bbox=7,43,8,44"),
        feature_info_request(layer, "application/json"),
        feature_info_request(layer, "text/plain"),
        format!("/wfs?request=GetFeature&typenames={layer}"),
        format!("/wfs?request=GetFeature&typenames={layer}&resulttype=hits"),
        format!("/wmts?request=GetTile&layer={layer}&tilematrix=0&tilerow=0&tilecol=0"),
        format!("/wmts/{layer}/WebMercatorQuad/0/0/0.png"),
        format!("/ogc/collections/{layer}"),
        format!("/ogc/collections/{layer}/queryables"),
        format!("/ogc/collections/{layer}/items"),
        format!("/ogc/collections/{layer}/items?filter=rent%3E5000"),
        format!("/ogc/collections/{layer}/items?filter=rent%3E5000&datetime=2026-01-01T00:00:00Z"),
        format!("/ogc/collections/{layer}/tiles/WebMercatorQuad/0/0/0"),
    ]
}

#[tokio::test]
async fn a_private_dataset_is_served_to_its_reader_only() {
    let app = StubPtolemy::default().fenestra().await;
    let reader_credentials = [
        format!("Bearer {READER_KEY}"),
        format!("bearer {READER_KEY}"),
        format!("Bearer {TOOL_TOKEN}"),
        basic(READER_KEY),
    ];
    for reader in &reader_credentials {
        let reader = [("authorization", reader.as_str())];
        for listing in LISTINGS {
            let answer = fetch(&app, listing, &reader).await;
            assert_eq!(answer.status, StatusCode::OK, "{listing}");
            assert!(answer.text().contains(PRIVATE_SITES), "{listing}");
        }
        for request in data_requests(PRIVATE_SITES) {
            let answer = fetch(&app, &request, &reader).await;
            assert_eq!(answer.status, StatusCode::OK, "{request}");
        }
    }

    let other = format!("Bearer {OTHER_KEY}");
    for headers in [&[][..], &[("authorization", other.as_str())][..]] {
        for listing in LISTINGS {
            let answer = fetch(&app, listing, headers).await;
            assert_eq!(answer.status, StatusCode::OK, "{listing}");
            assert!(answer.text().contains(ROADS), "{listing}");
            assert!(!answer.text().contains(PRIVATE_SITES), "{listing}");
        }
        for (private, missing) in data_requests(PRIVATE_SITES)
            .iter()
            .zip(data_requests(ABSENT))
        {
            let private_answer = fetch(&app, private, headers).await;
            let missing_answer = fetch(&app, &missing, headers).await;
            assert!(!private_answer.status.is_success(), "{private}");
            assert_eq!(private_answer.status, missing_answer.status, "{private}");
            assert_eq!(
                private_answer.text().replace(PRIVATE_SITES, ABSENT),
                missing_answer.text(),
                "{private}"
            );
        }
    }
}

#[tokio::test]
async fn feature_info_gives_the_attributes_of_a_private_dataset_to_its_reader_only() {
    let app = StubPtolemy::default().fenestra().await;
    let reader = format!("Bearer {READER_KEY}");
    let other = format!("Bearer {OTHER_KEY}");
    for format in ["application/json", "text/plain"] {
        let request = feature_info_request(PRIVATE_SITES, format);
        let answer = fetch(&app, &request, &[("authorization", &reader)]).await;
        assert!(answer.text().contains("5200"), "{}", answer.text());

        let with_public = feature_info_request(&format!("{ROADS},{PRIVATE_SITES}"), format);
        for headers in [&[][..], &[("authorization", other.as_str())][..]] {
            for request in [&request, &with_public] {
                let answer = fetch(&app, request, headers).await;
                assert_eq!(answer.status, StatusCode::NOT_FOUND, "{request}");
                assert!(answer.text().contains("LayerNotDefined"), "{request}");
                assert!(!answer.text().contains("5200"), "{request}");
            }
        }
    }
}

#[tokio::test]
async fn two_datasets_with_one_name_are_both_listed_and_served() {
    let app = StubPtolemy::default().fenestra().await;
    let reader = format!("Bearer {READER_KEY}");
    let reader = [("authorization", reader.as_str())];
    for listing in LISTINGS {
        let answer = fetch(&app, listing, &reader).await.text();
        assert!(answer.contains(PUBLIC_SITES), "{listing}");
        assert!(answer.contains(PRIVATE_SITES), "{listing}");
    }
    for dataset in [PUBLIC_SITES, PRIVATE_SITES] {
        for request in [
            format!("/wfs?request=GetFeature&typenames=dataset-{dataset}"),
            format!("/wfs?request=GetFeature&typenames={dataset}"),
            format!("/ogc/collections/{dataset}/items"),
        ] {
            let page: Value =
                serde_json::from_slice(&fetch(&app, &request, &reader).await.body).unwrap();
            assert_eq!(page["numberMatched"], 1, "{request}");
            assert_eq!(
                page["features"][0]["id"],
                format!("feature of {dataset}"),
                "{request}"
            );
        }
    }
    for request in data_requests("sites") {
        let answer = fetch(&app, &request, &reader).await;
        assert!(!answer.status.is_success(), "{request}");
    }
}

#[tokio::test]
async fn a_bad_credential_is_refused_on_public_data_too() {
    let app = StubPtolemy::default().fenestra().await;
    let refused = [
        "Bearer expired.jwt".to_string(),
        "Bearer ptk_revoked".to_string(),
        "Bearer ".to_string(),
        "Bearer".to_string(),
        "Digest username=ada".to_string(),
        "Basic not-base64!".to_string(),
        format!("Basic {}", STANDARD.encode("no colon")),
        basic("ptk_revoked"),
        basic(""),
        basic("line\nbreak"),
    ];
    for credential in &refused {
        for request in LISTINGS
            .map(String::from)
            .iter()
            .chain(&data_requests(ROADS))
        {
            let answer = fetch(&app, request, &[("authorization", credential)]).await;
            assert_eq!(
                answer.status,
                StatusCode::UNAUTHORIZED,
                "{credential} {request}"
            );
            let is_basic = credential.starts_with("Basic");
            let challenge = answer.headers[header::WWW_AUTHENTICATE].to_str().unwrap();
            assert_eq!(challenge.starts_with("Basic "), is_basic, "{credential}");
            assert!(!answer.text().contains("ptk_revoked"));
        }
    }

    let reader = format!("Bearer {READER_KEY}");
    let two_credentials = [
        ("authorization", reader.as_str()),
        ("authorization", "Bearer expired.jwt"),
    ];
    let answer = fetch(&app, "/ogc/collections", &two_credentials).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);

    let probe = fetch(&app, "/health", &[("authorization", "Bearer expired.jwt")]).await;
    assert_eq!(probe.status, StatusCode::OK);
}

#[tokio::test]
async fn only_the_authorization_header_reaches_ptolemy() {
    let stub = StubPtolemy::default();
    let app = stub.fenestra().await;
    let reader = format!("Bearer {READER_KEY}");
    let sent = [
        ("authorization", reader.as_str()),
        ("cookie", "session=1"),
        ("x-esri-authorization", reader.as_str()),
        ("x-api-key", READER_KEY),
    ];
    fetch(
        &app,
        &format!("/ogc/collections/{PRIVATE_SITES}/items"),
        &sent,
    )
    .await;
    {
        let received = stub.received.lock().unwrap();
        assert_eq!(received.len(), 3);
        for headers in received.iter() {
            assert_eq!(headers[header::AUTHORIZATION], reader.as_str());
            for (dropped, _) in &sent[1..] {
                assert!(!headers.contains_key(*dropped), "{dropped}");
            }
        }
    }

    stub.received.lock().unwrap().clear();
    let answer = fetch(
        &app,
        &format!("/ogc/collections/{PRIVATE_SITES}/items?token={READER_KEY}"),
        &sent[1..],
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let received = stub.received.lock().unwrap();
    assert!(!received.is_empty());
    assert!(
        received
            .iter()
            .all(|headers| !headers.contains_key(header::AUTHORIZATION))
    );
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let elsewhere = StubPtolemy::default();
    let elsewhere_url = serve(elsewhere.router()).await;
    let ptolemy =
        Router::new()
            .route("/api/v1/projects", get(|| async {}))
            .route(
                "/api/v1/datasets",
                get(move || async move {
                    Redirect::temporary(&format!("{elsewhere_url}/api/v1/datasets"))
                }),
            );
    let app = fenestra_over(ptolemy).await;
    let reader = format!("Bearer {READER_KEY}");
    let answer = fetch(&app, "/ogc/collections", &[("authorization", &reader)]).await;
    assert_eq!(answer.status, StatusCode::BAD_GATEWAY);
    assert!(!answer.text().contains(READER_KEY));
    assert!(elsewhere.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_answer_to_a_credential_is_not_cacheable() {
    let app = StubPtolemy::default().fenestra().await;
    let reader = format!("Bearer {READER_KEY}");
    for request in data_requests(ROADS) {
        let varies = |answer: &Answer| {
            answer
                .headers
                .get_all(header::VARY)
                .iter()
                .any(|value| value.to_str().unwrap().contains("authorization"))
        };
        let anonymous = fetch(&app, &request, &[]).await;
        assert!(varies(&anonymous), "{request}");
        let answer = fetch(&app, &request, &[("authorization", &reader)]).await;
        assert!(varies(&answer), "{request}");
        assert_eq!(
            answer.headers[header::CACHE_CONTROL],
            "private, no-store",
            "{request}"
        );
    }
}

#[tokio::test]
async fn an_unreachable_ptolemy_is_not_a_bad_token() {
    let app = build_router(AppState {
        source: Arc::new(PtolemyFeatureSource::new("http://127.0.0.1:1")),
        coverages: Arc::new(CoverageCatalog::new("nonexistent-coverage-dir")),
        base_url: "http://localhost:8080".into(),
    });
    let reader = format!("Bearer {READER_KEY}");
    let answer = fetch(&app, "/ogc/conformance", &[("authorization", &reader)]).await;
    assert_eq!(answer.status, StatusCode::BAD_GATEWAY);
    assert!(!answer.text().contains(READER_KEY));
}
