use axum::body::{Body, to_bytes};
use axum::extract::{Query, State};
use axum::http::Request;
use axum::routing::get;
use axum::{Json, Router};
use fenestra_cli::coverage::CoverageCatalog;
use fenestra_cli::source::PtolemyFeatureSource;
use fenestra_cli::{AppState, build_router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[derive(Clone)]
struct StubPtolemy {
    features: Arc<Vec<Value>>,
    item_queries: Arc<Mutex<Vec<HashMap<String, String>>>>,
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
        }
    }

    async fn fenestra(&self) -> Router {
        let ptolemy = Router::new()
            .route(
                "/api/v1/datasets",
                get(|| async {
                    Json(json!([{"id": "d1", "name": "parcels", "geometry_type": "geometry"}]))
                }),
            )
            .route(
                "/api/v1/datasets/d1/branches",
                get(|| async {
                    Json(json!([{"id": "b1", "name": "draft"}, {"id": "b2", "name": "main"}]))
                }),
            )
            .route("/api/v1/ogc/collections/d1/items", get(stub_items))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, ptolemy).await.unwrap() });
        build_router(AppState {
            source: Arc::new(PtolemyFeatureSource::new(format!("http://{address}"))),
            coverages: Arc::new(CoverageCatalog::new("nonexistent-coverage-dir")),
            base_url: "http://localhost:8080".into(),
        })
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

async fn fetch(app: &Router, uri: &str) -> Vec<u8> {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(response.status().is_success(), "{uri}");
    to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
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
        "/wfs?request=GetFeature&typenames=parcels&resulttype=hits",
    )
    .await;
    let hits = String::from_utf8(hits).unwrap();
    assert!(hits.contains(r#"numberMatched="20001""#), "{hits}");

    let page = fetch(&app, "/ogc/collections/parcels/items?limit=5&offset=20000").await;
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
    fetch(&app, "/wfs?request=DescribeFeatureType&typenames=parcels").await;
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
    for view in [
        "/wms?request=GetMap&version=1.3.0&layers=parcels&crs=EPSG:4326\
         &bbox=43.72,7.40,43.75,7.44&width=256&height=256",
        "/wmts?request=GetTile&layer=parcels&tilematrix=12&tilerow=1493&tilecol=2132",
    ] {
        let image = fetch(&parcel_around_every_view().fenestra().await, view).await;
        let mut reader = png::Decoder::new(&image[..]).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        reader.next_frame(&mut pixels).unwrap();
        let centre = (128 * 256 + 128) * 4;
        assert_ne!(pixels[centre..centre + 4], [255, 255, 255, 255], "{view}");
    }
}

#[tokio::test]
async fn a_bbox_is_matched_by_ptolemy_in_longitude_latitude_order() {
    for request in [
        "/wfs?request=GetFeature&typenames=parcels\
         &bbox=43.72,7.40,43.75,7.44,urn:ogc:def:crs:EPSG::4326",
        "/ogc/collections/parcels/items?bbox=7.40,43.72,7.44,43.75",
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
        "/ogc/collections/parcels/tiles/WebMercatorQuad/12/1493/2132",
    )
    .await;
    let without_features = fetch(
        &StubPtolemy::new(Vec::new()).fenestra().await,
        "/ogc/collections/parcels/tiles/WebMercatorQuad/12/1493/2132",
    )
    .await;
    assert!(with_parcel.len() > without_features.len());

    let expected = [7.3828125, 43.7075936, 7.4707031, 43.7710938];
    for (requested, expected) in stub.requested_bbox().iter().zip(expected) {
        assert!((requested - expected).abs() < 1e-6, "{requested}");
    }
}
