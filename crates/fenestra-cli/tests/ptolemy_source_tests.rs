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

const PARCELS: &str = "019b4a10-0000-7000-8000-000000000001";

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
