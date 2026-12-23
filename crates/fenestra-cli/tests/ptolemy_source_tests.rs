use axum::body::{Body, to_bytes};
use axum::extract::{Query, State};
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use fenestra_cli::coverage::CoverageCatalog;
use fenestra_cli::source::PtolemyFeatureSource;
use fenestra_cli::{AppState, build_router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const PARCELS: &str = "019b4a10-0000-7000-8000-000000000001";

#[derive(Clone)]
struct StubPtolemy {
    features: Arc<Vec<Value>>,
    item_queries: Arc<Mutex<Vec<HashMap<String, String>>>>,
    filtered: Arc<Vec<Value>>,
    filter_requests: Arc<Mutex<Vec<Value>>>,
    schema: Value,
}

async fn stub_filter(State(stub): State<StubPtolemy>, Json(request): Json<Value>) -> Json<Value> {
    stub.filter_requests.lock().unwrap().push(request);
    Json(json!({"type": "FeatureCollection", "features": *stub.filtered}))
}

async fn stub_items(
    State(stub): State<StubPtolemy>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    let limit: usize = query["limit"].parse().unwrap();
    let offset: usize = query["offset"].parse().unwrap();
    stub.item_queries.lock().unwrap().push(query);
    let page: Vec<Value> = stub
        .features
        .iter()
        .skip(offset)
        .take(limit.min(10_000))
        .cloned()
        .collect();
    // ptolemy sends the length of the page as numberMatched
    Json(json!({"type": "FeatureCollection", "numberMatched": page.len(), "features": page}))
}

impl StubPtolemy {
    fn new(features: Vec<Value>) -> Self {
        Self {
            features: Arc::new(features),
            item_queries: Arc::default(),
            filtered: Arc::default(),
            filter_requests: Arc::default(),
            schema: Value::Null,
        }
    }

    async fn fenestra(&self) -> Router {
        let ptolemy = Router::new()
            .route(
                "/api/v1/datasets",
                get(|| async {
                    Json(json!([{"id": PARCELS, "name": "parcels", "geometry_type": "geometry"}]))
                }),
            )
            .route(
                &format!("/api/v1/datasets/{PARCELS}/branches"),
                get(|| async {
                    Json(json!([{"id": "b1", "name": "draft"}, {"id": "b2", "name": "main"}]))
                }),
            )
            .route(
                &format!("/api/v1/ogc/collections/{PARCELS}/items"),
                get(stub_items),
            )
            .route("/api/v1/branches/b2/features/filter", post(stub_filter))
            .route(
                &format!("/api/v1/datasets/{PARCELS}/schema"),
                get(|State(stub): State<StubPtolemy>| async move { Json(stub.schema) }),
            )
            .with_state(self.clone());
        fenestra_over(ptolemy).await
    }

    fn requested_bbox(&self) -> Vec<f64> {
        let queries = self.item_queries.lock().unwrap();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0]["branch"], "b2");
        queries[0]["bbox"]
            .split(',')
            .map(|value| value.parse().unwrap())
            .collect()
    }
}

async fn fenestra_over(ptolemy: Router) -> Router {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, ptolemy).await.unwrap() });
    build_router(AppState {
        source: Arc::new(PtolemyFeatureSource::new(format!("http://{address}"))),
        coverages: Arc::new(CoverageCatalog::new("nonexistent-coverage-dir")),
        base_url: "http://localhost:8080".into(),
    })
}

async fn status_and_body(app: &Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, body.to_vec())
}

async fn fetch(app: &Router, uri: &str) -> Vec<u8> {
    let (status, body) = status_and_body(app, uri).await;
    assert!(
        status.is_success(),
        "{uri} {}",
        String::from_utf8_lossy(&body)
    );
    body
}

const FEATURE_COUNT: usize = 20_001;

fn points_with_the_last_one_far_away() -> Vec<Value> {
    (1..=FEATURE_COUNT)
        .map(|id| {
            let coordinates = if id == FEATURE_COUNT {
                [120.0, 60.0]
            } else {
                [1.0, 2.0]
            };
            json!({
                "type": "Feature",
                "id": id.to_string(),
                "geometry": {"type": "Point", "coordinates": coordinates},
                "properties": {}
            })
        })
        .collect()
}

#[tokio::test]
async fn every_feature_past_the_ptolemy_page_is_served() {
    let app = StubPtolemy::new(points_with_the_last_one_far_away())
        .fenestra()
        .await;

    let hits = fetch(
        &app,
        &format!("/wfs?request=GetFeature&typenames={PARCELS}&resulttype=hits"),
    )
    .await;
    let hits = String::from_utf8(hits).unwrap();
    assert!(hits.contains(r#"numberMatched="20001""#), "{hits}");

    let page = fetch(
        &app,
        &format!("/ogc/collections/{PARCELS}/items?limit=5&offset=20000"),
    )
    .await;
    let page: Value = serde_json::from_slice(&page).unwrap();
    assert_eq!(page["numberMatched"], 20_001);
    assert_eq!(page["features"].as_array().unwrap().len(), 1);
    assert_eq!(page["features"][0]["id"], "20001");

    let capabilities = fetch(&app, "/wfs?request=GetCapabilities").await;
    let capabilities = String::from_utf8(capabilities).unwrap();
    assert!(
        capabilities.contains("<ows:UpperCorner>120 60</ows:UpperCorner>"),
        "{capabilities}"
    );
}

#[tokio::test]
async fn describe_feature_type_asks_ptolemy_for_one_feature() {
    let stub = StubPtolemy::new(points_with_the_last_one_far_away());
    let app = stub.fenestra().await;
    fetch(
        &app,
        &format!("/wfs?request=DescribeFeatureType&typenames={PARCELS}"),
    )
    .await;
    let queries = stub.item_queries.lock().unwrap();
    assert_eq!(queries.len(), 1);
    assert_eq!(queries[0]["limit"], "1");
}

fn parcel_around_every_view() -> StubPtolemy {
    StubPtolemy::new(vec![json!({
        "type": "Feature",
        "id": "1",
        "geometry": {
            "type": "Polygon",
            "coordinates": [[[7.0, 43.0], [8.0, 43.0], [8.0, 44.0], [7.0, 44.0], [7.0, 43.0]]]
        },
        "properties": {}
    })])
}

#[tokio::test]
async fn a_polygon_with_no_vertex_in_the_view_is_drawn() {
    // both views are inside the parcel, WMTS tile 12/1493/2132 covers Monaco
    for view in &[
        format!(
            "/wms?request=GetMap&version=1.3.0&layers={PARCELS}&crs=EPSG:4326\
         &bbox=43.72,7.40,43.75,7.44&width=256&height=256"
        ),
        format!("/wmts?request=GetTile&layer={PARCELS}&tilematrix=12&tilerow=1493&tilecol=2132"),
    ] {
        let image = fetch(&parcel_around_every_view().fenestra().await, view).await;
        let mut reader = png::Decoder::new(&image[..]).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut pixels).unwrap();
        let centre = &pixels[(128 * 256 + 128) * 4..][..4];
        assert_ne!(centre, [255, 255, 255, 255], "{view}");
        assert_ne!(centre, [0, 0, 0, 0], "{view}");
    }
}

#[tokio::test]
async fn a_bbox_is_matched_by_ptolemy_in_longitude_latitude_order() {
    for request in &[
        format!(
            "/wfs?request=GetFeature&typenames={PARCELS}\
         &bbox=43.72,7.40,43.75,7.44,urn:ogc:def:crs:EPSG::4326"
        ),
        format!("/ogc/collections/{PARCELS}/items?bbox=7.40,43.72,7.44,43.75"),
    ] {
        let stub = parcel_around_every_view();
        let answer = fetch(&stub.fenestra().await, request).await;
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["numberMatched"], 1, "{request}");
        assert_eq!(answer["features"][0]["id"], "1", "{request}");
        assert_eq!(stub.requested_bbox(), [7.40, 43.72, 7.44, 43.75]);
    }
}

#[tokio::test]
async fn a_vector_tile_keeps_a_polygon_with_no_vertex_in_it() {
    let stub = parcel_around_every_view();
    let app = stub.fenestra().await;
    let with_parcel = fetch(
        &app,
        &format!("/ogc/collections/{PARCELS}/tiles/WebMercatorQuad/12/1493/2132"),
    )
    .await;
    let without_features = fetch(
        &StubPtolemy::new(Vec::new()).fenestra().await,
        &format!("/ogc/collections/{PARCELS}/tiles/WebMercatorQuad/12/1493/2132"),
    )
    .await;
    assert!(with_parcel.len() > without_features.len());

    let expected = [7.3828125, 43.7075936, 7.4707031, 43.7710938];
    for (requested, expected) in stub.requested_bbox().iter().zip(expected) {
        assert!((requested - expected).abs() < 1e-6, "{requested}");
    }
}

#[tokio::test]
async fn elevations_collections_and_empty_points_do_not_fail_the_layer() {
    let feature = |id: &str, geometry: Value| json!({"type": "Feature", "id": id, "geometry": geometry, "properties": {"id": id}});
    let app = StubPtolemy::new(vec![
        feature(
            "1",
            json!({"type": "LineString", "coordinates": [[7.0, 43.0, 12.5], [8.0, 44.0, 13.0]]}),
        ),
        feature(
            "2",
            json!({"type": "GeometryCollection", "geometries": [
                {"type": "Point", "coordinates": [7.5, 43.5, 4.0]},
                {"type": "Polygon", "coordinates": [[[7.0, 43.0], [8.0, 43.0], [8.0, 44.0], [7.0, 43.0]]]},
            ]}),
        ),
        feature("3", json!({"type": "Point", "coordinates": []})),
        feature("4", json!({"type": "Point", "coordinates": [7.0, 43.0]})),
    ])
    .fenestra()
    .await;

    let page = fetch(&app, &format!("/ogc/collections/{PARCELS}/items")).await;
    let page: Value = serde_json::from_slice(&page).unwrap();
    let geometries: Vec<&Value> = page["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| &feature["geometry"])
        .collect();
    assert_eq!(
        geometries,
        [
            &json!({"type": "LineString", "coordinates": [[7.0, 43.0], [8.0, 44.0]]}),
            &json!({"type": "GeometryCollection", "geometries": [
                {"type": "Point", "coordinates": [7.5, 43.5]},
                {"type": "Polygon", "coordinates": [[[7.0, 43.0], [8.0, 43.0], [8.0, 44.0], [7.0, 43.0]]]},
            ]}),
            &Value::Null,
            &json!({"type": "Point", "coordinates": [7.0, 43.0]}),
        ]
    );

    for uri in &[
        format!(
            "/wms?request=GetMap&layers={PARCELS}&srs=EPSG:3857&bbox=700000,5300000,900000,5500000"
        ),
        format!("/ogc/collections/{PARCELS}/tiles/WebMercatorQuad/12/1493/2132"),
        "/wfs?request=GetCapabilities".to_string(),
    ] {
        fetch(&app, uri).await;
    }
}

fn percent_encoded(text: &str) -> String {
    text.bytes().map(|byte| format!("%{byte:02X}")).collect()
}

fn features_with_ids(ids: &[&str]) -> Vec<Value> {
    ids.iter()
        .map(|id| json!({"type": "Feature", "id": id, "geometry": null, "properties": {}}))
        .collect()
}

fn ids(page: &[u8]) -> Vec<String> {
    let page: Value = serde_json::from_slice(page).unwrap();
    let features = page["features"].as_array().unwrap();
    assert_eq!(page["numberMatched"], features.len());
    features
        .iter()
        .map(|feature| feature["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn a_filter_in_either_encoding_is_evaluated_by_ptolemy() {
    let rent = json!({"op": ">=", "args": [{"property": "rent"}, 5000]});
    let text = percent_encoded("rent >= 5000");
    let json_encoded = percent_encoded(&rent.to_string());
    for filter in [
        format!("filter={text}"),
        format!("filter={text}&filter-lang=cql2-text"),
        format!("filter={json_encoded}&filter-lang=cql2-json"),
        format!("filter={text}&filter-crs=http://www.opengis.net/def/crs/OGC/1.3/CRS84"),
    ] {
        let mut stub = StubPtolemy::new(features_with_ids(&["1", "2", "3"]));
        stub.filtered = Arc::new(features_with_ids(&["2", "3"]));
        let app = stub.fenestra().await;
        let page = fetch(&app, &format!("/ogc/collections/{PARCELS}/items?{filter}")).await;
        assert_eq!(ids(&page), ["2", "3"], "{filter}");
        assert_eq!(
            *stub.filter_requests.lock().unwrap(),
            [json!({"filter": rent, "limit": 10_000, "offset": 0})],
            "{filter}"
        );
        assert!(stub.item_queries.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_bbox_and_a_filter_must_both_match() {
    let stub = StubPtolemy::new(Vec::new());
    let app = stub.fenestra().await;
    fetch(
        &app,
        &format!("/ogc/collections/{PARCELS}/items?bbox=1,2,3,4&filter=a%3D1%20OR%20b%3D2"),
    )
    .await;
    let requests = stub.filter_requests.lock().unwrap();
    assert_eq!(
        requests[0]["filter"],
        json!({"op": "and", "args": [
            {"op": "s_intersects", "args": [{"property": "geometry"}, {
                "type": "Polygon",
                "coordinates": [[[1.0, 2.0], [3.0, 2.0], [3.0, 4.0], [1.0, 4.0], [1.0, 2.0]]],
            }]},
            {"op": "or", "args": [
                {"op": "=", "args": [{"property": "a"}, 1]},
                {"op": "=", "args": [{"property": "b"}, 2]},
            ]},
        ]})
    );
}

#[tokio::test]
async fn a_datetime_is_matched_by_ptolemy_and_joined_with_a_filter() {
    let mut stub = StubPtolemy::new(features_with_ids(&["1", "2"]));
    stub.filtered = Arc::new(features_with_ids(&["2", "3"]));
    let app = stub.fenestra().await;
    let items = format!("/ogc/collections/{PARCELS}/items?bbox=1,2,3,4");
    let interval = "2026-01-01T00:00:00+02:00/..";
    let datetime = percent_encoded(interval);

    let page = fetch(&app, &format!("{items}&datetime={datetime}")).await;
    assert_eq!(ids(&page), ["1", "2"]);
    let page = fetch(&app, &format!("{items}&datetime={datetime}&filter=a%3D1")).await;
    assert_eq!(ids(&page), ["2"]);

    let queries = stub.item_queries.lock().unwrap();
    assert_eq!(queries.len(), 2);
    for query in queries.iter() {
        assert_eq!(query["datetime"], interval);
        assert_eq!(query["bbox"], "1,2,3,4");
    }
}

#[tokio::test]
async fn a_filter_that_cannot_be_evaluated_never_reaches_ptolemy() {
    let bad_json = percent_encoded(r#"{"op": "t_after", "args": [{"property": "a"}, "b"]}"#);
    for query in [
        "filter=".to_string(),
        "filter=a".to_string(),
        format!("filter={}", percent_encoded("CASEI(a) = 'b'")),
        format!("filter={}", percent_encoded("geometry IS NULL")),
        "filter=a%3D1&filter-lang=cql2-json".to_string(),
        format!("filter={bad_json}&filter-lang=cql2-json"),
        format!("filter={bad_json}"),
        "filter=a%3D1&filter-lang=ecql".to_string(),
        "filter-lang=".to_string(),
        "filter=a%3D1&filter-crs=http://www.opengis.net/def/crs/EPSG/0/3857".to_string(),
    ] {
        let stub = StubPtolemy::new(features_with_ids(&["1"]));
        let app = stub.fenestra().await;
        let uri = format!("/ogc/collections/{PARCELS}/items?{query}");
        let (status, _) = status_and_body(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert!(stub.filter_requests.lock().unwrap().is_empty(), "{query}");
        assert!(stub.item_queries.lock().unwrap().is_empty(), "{query}");
    }
}

#[tokio::test]
async fn a_query_ptolemy_refuses_is_the_mistake_of_the_client() {
    let branches = || async { Json(json!([{"id": "b2", "name": "main"}])) };
    let refusal = || async {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid datetime: soon"})),
        )
    };
    let ptolemy = Router::new()
        .route("/api/v1/datasets/{id}/branches", get(branches))
        .route("/api/v1/ogc/collections/{id}/items", get(refusal));
    let app = fenestra_over(ptolemy).await;
    let uri = format!("/ogc/collections/{PARCELS}/items?datetime=soon");
    let (status, body) = status_and_body(&app, &uri).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, b"invalid datetime: soon");
}

#[tokio::test]
async fn paging_links_keep_the_filter() {
    let mut stub = StubPtolemy::new(Vec::new());
    stub.filtered = Arc::new(features_with_ids(&["1", "2"]));
    let app = stub.fenestra().await;
    let filter = percent_encoded("name = 'a&b'");
    let mut uri = format!("/ogc/collections/{PARCELS}/items?limit=1&filter={filter}");
    for expected in ["1", "2"] {
        let page: Value = serde_json::from_slice(&fetch(&app, &uri).await).unwrap();
        assert_eq!(page["features"][0]["id"], expected);
        let next = page["links"]
            .as_array()
            .unwrap()
            .iter()
            .find(|link| link["rel"] == "next");
        if let Some(next) = next {
            uri = next["href"].as_str().unwrap()["http://localhost:8080".len()..].to_string();
        }
    }
    let requests = stub.filter_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(request["filter"]["args"][1], "a&b");
    }
}

#[tokio::test]
async fn queryables_are_the_schema_of_the_dataset_or_of_its_first_feature() {
    let feature = json!({
        "type": "Feature", "id": "1", "geometry": null,
        "properties": {"rent": 5.5, "name": "a", "tags": ["x"], "unknown": null},
    });
    let mut stub = StubPtolemy::new(vec![feature]);
    let uri = format!("/ogc/collections/{PARCELS}/queryables");
    let sampled: Value =
        serde_json::from_slice(&fetch(&stub.fenestra().await, &uri).await).unwrap();
    let geometry = json!({"format": "geometry-any", "x-ogc-role": "primary-geometry"});
    assert_eq!(
        sampled,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": format!("http://localhost:8080{uri}"),
            "type": "object",
            "title": "parcels",
            "properties": {
                "rent": {"type": "number"},
                "name": {"type": "string"},
                "geometry": geometry,
            },
            "additionalProperties": true,
        })
    );

    stub.schema = json!({"dataset_id": PARCELS, "geometry_rules": {}, "fields": [
        {"name": "rent", "field_type": "float", "required": true, "alias": "Rent per month"},
        {"name": "signed", "field_type": "date", "required": false},
        {"name": "tags", "field_type": "array", "required": false},
    ]});
    let declared: Value =
        serde_json::from_slice(&fetch(&stub.fenestra().await, &uri).await).unwrap();
    assert_eq!(
        declared["properties"],
        json!({
            "rent": {"type": "number", "title": "Rent per month"},
            "signed": {"type": "string", "format": "date-time"},
            "geometry": geometry,
        })
    );
}
