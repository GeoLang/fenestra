//! Integration tests driving the axum router with an in-memory feature source.

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use fenestra_cli::caller::Caller;
use fenestra_cli::source::{Collection, FeatureQuery, FeatureSource, SourceError};
use fenestra_cli::{AppState, build_router};
use fenestra_core::{Feature, Geometry};
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;

struct MemSource {
    collections: Vec<Collection>,
    features: HashMap<String, Vec<Feature>>,
}

impl MemSource {
    fn monaco() -> Self {
        let features = vec![
            Feature::new(
                Some("1".into()),
                Geometry::Point {
                    coordinates: [7.4278, 43.7392],
                },
                serde_json::json!({"name": "Casino de Monte-Carlo"}),
            ),
            Feature::new(
                Some("2".into()),
                Geometry::Point {
                    coordinates: [7.4206, 43.7314],
                },
                serde_json::json!({"name": "Palais Princier"}),
            ),
            Feature::new(
                Some("3".into()),
                Geometry::Point {
                    coordinates: [7.4262, 43.7351],
                },
                serde_json::json!({"name": "Port Hercule"}),
            ),
        ];
        let mut map = HashMap::new();
        map.insert("monaco_pois".to_string(), features);
        Self {
            collections: vec![Collection {
                id: "monaco_pois".into(),
                title: "monaco_pois".into(),
                geometry_type: "point".into(),
            }],
            features: map,
        }
    }
}

#[async_trait]
impl FeatureSource for MemSource {
    async fn accepts_token_of(&self, _caller: &Caller) -> Result<bool, SourceError> {
        Ok(true)
    }

    async fn collections(&self, _caller: &Caller) -> Result<Vec<Collection>, SourceError> {
        Ok(self.collections.clone())
    }

    async fn features(
        &self,
        _caller: &Caller,
        layer: &str,
        query: &FeatureQuery,
    ) -> Result<Vec<Feature>, SourceError> {
        let mut features = self
            .features
            .get(layer)
            .cloned()
            .ok_or_else(|| SourceError::NotFound(layer.to_string()))?;
        if let Some(bbox) = &query.bbox {
            features.retain(|feature| {
                let Some(Geometry::Point {
                    coordinates: [longitude, latitude],
                }) = feature.geometry
                else {
                    panic!("MemSource has only points");
                };
                (bbox.min_x..=bbox.max_x).contains(&longitude)
                    && (bbox.min_y..=bbox.max_y).contains(&latitude)
            });
        }
        if let Some(limit) = query.limit {
            features.truncate(limit);
        }
        Ok(features)
    }
}

struct UnreachableSource {
    collections: Vec<Collection>,
}

#[async_trait]
impl FeatureSource for UnreachableSource {
    async fn accepts_token_of(&self, _caller: &Caller) -> Result<bool, SourceError> {
        Ok(true)
    }

    async fn collections(&self, _caller: &Caller) -> Result<Vec<Collection>, SourceError> {
        if self.collections.is_empty() {
            return Err(SourceError::Upstream("connection refused".into()));
        }
        Ok(self.collections.clone())
    }

    async fn features(
        &self,
        _caller: &Caller,
        _layer: &str,
        _query: &FeatureQuery,
    ) -> Result<Vec<Feature>, SourceError> {
        Err(SourceError::Upstream("connection refused".into()))
    }
}

fn app() -> axum::Router {
    app_with(Arc::new(MemSource::monaco()))
}

fn app_with(source: Arc<dyn FeatureSource>) -> axum::Router {
    let state = AppState {
        source,
        coverages: Arc::new(fenestra_cli::coverage::CoverageCatalog::new(
            "nonexistent-coverage-dir",
        )),
        base_url: "http://localhost:8080".into(),
    };
    build_router(state)
}

async fn get(uri: &str) -> (StatusCode, Vec<u8>) {
    get_from(app(), uri).await
}

async fn get_from(app: axum::Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, bytes.to_vec())
}

fn decode_png(bytes: &[u8]) -> Vec<u8> {
    let decoder = png::Decoder::new(bytes);
    let mut reader = decoder.read_info().expect("valid png");
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("png frame");
    buf.truncate(info.buffer_size());
    buf
}

#[tokio::test]
async fn wms_getmap_returns_png_with_visible_points() {
    let (status, body) = get("/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326\
         &bbox=7.40,43.72,7.44,43.75&width=256&height=256&format=image/png")
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[0..4], &[137, 80, 78, 71], "PNG magic bytes");

    let pixels = decode_png(&body);
    // white background plus drawn points means pixels are not uniform
    assert!(
        pixels.iter().any(|&b| b != pixels[0]),
        "expected non-uniform pixels when features are present"
    );
}

#[tokio::test]
async fn wms_getmap_empty_bbox_is_blank() {
    let (status, body) = get("/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326\
         &bbox=0,0,1,1&width=64&height=64&format=image/png")
    .await;
    assert_eq!(status, StatusCode::OK);
    let pixels = decode_png(&body);
    // no features in this bbox: every pixel is the white background
    assert!(pixels.iter().all(|&b| b == pixels[0]));
}

fn is_drawn(png: &[u8], width: usize, column: usize, row: usize) -> bool {
    let pixels = decode_png(png);
    let pixel = (row * width + column) * 4;
    pixels[pixel..pixel + 4] != [255, 255, 255, 255]
}

#[tokio::test]
async fn wms_getmap_reads_the_bbox_in_the_axis_order_of_the_version_and_crs() {
    let latitude_first = "bbox=43.72,7.40,43.75,7.44";
    let longitude_first = "bbox=7.40,43.72,7.44,43.75";
    for request in [
        format!("version=1.3.0&crs=EPSG:4326&{latitude_first}"),
        format!("version=1.3.0&crs=urn:ogc:def:crs:EPSG::4326&{latitude_first}"),
        format!("version=1.3.0&crs=CRS:84&{longitude_first}"),
        format!("version=1.1.1&srs=EPSG:4326&{longitude_first}"),
    ] {
        let (status, body) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&{request}&width=256&height=256"
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{request}");
        // longitude 7.4278 is 69.5% of the way across, latitude 43.7392 is 36% of the way down
        assert!(is_drawn(&body, 256, 177, 92), "{request}");
        assert!(!is_drawn(&body, 256, 92, 177), "{request}");
    }
}

#[tokio::test]
async fn wms_getmap_without_a_bbox_shows_the_world_in_either_axis_order() {
    for request in ["version=1.3.0&crs=EPSG:4326", "version=1.1.1&srs=EPSG:4326"] {
        let (_, body) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&{request}&width=360&height=180"
        ))
        .await;
        assert!(is_drawn(&body, 360, 187, 46), "{request}");
    }
}

#[tokio::test]
async fn wms_getmap_refuses_a_crs_it_cannot_serve() {
    let (status, _) = get("/wms?request=GetMap&layers=monaco_pois&version=1.3.0\
         &crs=EPSG:32632&bbox=0,0,1,1&width=64&height=64")
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn wms_getmap_draws_the_part_of_a_symbol_that_reaches_into_the_image() {
    // the point at 7.4278 is one pixel past the right edge, and its circle has a radius of three
    let (status, body) = get("/wms?request=GetMap&layers=monaco_pois&version=1.1.1\
         &srs=EPSG:4326&bbox=7.40,43.738,7.4277,43.741&width=256&height=256")
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(is_drawn(&body, 256, 255, 153));
}

#[tokio::test]
async fn wms_getmap_refuses_an_image_outside_the_size_limits() {
    for size in [
        "width=4097&height=64",
        "width=64&height=30000",
        "width=0&height=64",
    ] {
        let (status, _) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326&bbox=0,0,1,1&{size}"
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{size}");
    }
}

async fn feature_info(parameters: &str) -> (StatusCode, String) {
    let (status, body) = get(&format!(
        "/wms?request=GetFeatureInfo&layers=monaco_pois&query_layers=monaco_pois\
         &width=256&height=256&{parameters}"
    ))
    .await;
    (status, String::from_utf8(body).unwrap())
}

fn feature_names(answer: &str) -> Vec<String> {
    let collection: serde_json::Value = serde_json::from_str(answer).unwrap();
    assert_eq!(collection["type"], "FeatureCollection");
    collection["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| feature["properties"]["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn wms_getfeatureinfo_finds_the_feature_getmap_draws_at_the_pixel() {
    let latitude_first = "bbox=43.72,7.40,43.75,7.44";
    let longitude_first = "bbox=7.40,43.72,7.44,43.75";
    // the casino is drawn at 177, 92 in every one of these maps but the mercator one
    for (map, column, row) in [
        (
            format!("version=1.3.0&crs=EPSG:4326&{latitude_first}"),
            177,
            92,
        ),
        (
            format!("version=1.3.0&crs=CRS:84&{longitude_first}"),
            177,
            92,
        ),
        (
            format!("version=1.1.1&srs=EPSG:4326&{longitude_first}"),
            177,
            92,
        ),
        (
            "version=1.3.0&crs=EPSG:3857&bbox=826000,5422000,828000,5426000".to_string(),
            109,
            53,
        ),
    ] {
        let (_, image) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&{map}&width=256&height=256"
        ))
        .await;
        assert!(is_drawn(&image, 256, column, row), "{map}");
        let [column_name, row_name] = if map.contains("1.3.0") {
            ["i", "j"]
        } else {
            ["x", "y"]
        };
        let (status, answer) = feature_info(&format!(
            "{map}&{column_name}={column}&{row_name}={row}&info_format=application/json"
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{map} {answer}");
        assert_eq!(feature_names(&answer), ["Casino de Monte-Carlo"], "{map}");
        let (_, answer) =
            feature_info(&format!("{map}&{column_name}={row}&{row_name}={column}")).await;
        assert!(feature_names(&answer).is_empty(), "{map}");
    }
}

#[tokio::test]
async fn wms_getfeatureinfo_answers_in_longitude_latitude_with_the_layer_name() {
    let map = "version=1.3.0&crs=EPSG:4326&bbox=43.72,7.40,43.75,7.44&i=177&j=92";
    let (_, answer) = feature_info(map).await;
    let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(
        answer["features"],
        serde_json::json!([{
            "type": "Feature",
            "id": "1",
            "layer": "monaco_pois",
            "geometry": {"type": "Point", "coordinates": [7.4278, 43.7392]},
            "properties": {"name": "Casino de Monte-Carlo"},
        }])
    );

    let (status, answer) = feature_info(&format!("{map}&info_format=text/plain")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        answer,
        "layer: monaco_pois\nfeature: 1\n  name = Casino de Monte-Carlo\n"
    );
}

#[tokio::test]
async fn wms_getfeatureinfo_returns_as_many_features_as_feature_count() {
    // the three places are within a pixel of each other on a map of the world
    let world = "version=1.1.1&srs=EPSG:4326&bbox=-180,-90,180,90&x=133&y=65";
    for (count, expected) in [
        ("", 1),
        ("&feature_count=0", 1),
        ("&feature_count=many", 1),
        ("&feature_count=2", 2),
        ("&feature_count=50", 3),
        ("&feature_count=100000", 3),
    ] {
        let (status, answer) = feature_info(&format!("{world}{count}")).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(feature_names(&answer).len(), expected, "{count}");
    }
}

#[tokio::test]
async fn wms_getfeatureinfo_caps_the_features_of_a_layer() {
    let mut source = MemSource::monaco();
    let place = source.features["monaco_pois"][0].clone();
    source
        .features
        .insert("monaco_pois".to_string(), vec![place; 101]);
    let (_, body) = get_from(
        app_with(Arc::new(source)),
        "/wms?request=GetFeatureInfo&version=1.1.1&srs=EPSG:4326&query_layers=monaco_pois\
         &bbox=-180,-90,180,90&width=256&height=256&x=133&y=65&feature_count=101",
    )
    .await;
    let answer = String::from_utf8(body).unwrap();
    assert_eq!(feature_names(&answer).len(), 100);
}

#[tokio::test]
async fn wms_getfeatureinfo_reports_a_bad_request_as_a_service_exception() {
    let map = "&bbox=0,0,1,1";
    let cases = [
        (format!("crs=CRS:84{map}&i=256&j=0"), Some("InvalidPoint")),
        (format!("crs=CRS:84{map}&i=0&j=-1"), Some("InvalidPoint")),
        (format!("crs=CRS:84{map}&i=0"), Some("InvalidPoint")),
        (format!("crs=EPSG:32632{map}&i=0&j=0"), Some("InvalidCRS")),
        (
            format!("crs=CRS:84{map}&i=0&j=0&info_format=text/html"),
            Some("InvalidFormat"),
        ),
        ("crs=CRS:84&bbox=0,0,0,1&i=0&j=0".to_string(), None),
        ("crs=CRS:84&bbox=1,1,0,0&i=0&j=0".to_string(), None),
    ];
    for (parameters, code) in cases {
        let (status, answer) = feature_info(&format!("version=1.3.0&{parameters}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{parameters}");
        let document = roxmltree::Document::parse(&answer).unwrap();
        let report = document.root_element();
        assert_eq!(
            report.tag_name().namespace(),
            Some("http://www.opengis.net/ogc")
        );
        let exception = report.first_element_child().unwrap();
        assert_eq!(exception.tag_name().name(), "ServiceException");
        assert_eq!(exception.attribute("code"), code, "{parameters}");
    }

    let (status, body) = get("/wms?request=GetFeatureInfo&version=1.1.1&srs=EPSG:4326\
         &query_layers=monaco_pois,absent&bbox=0,0,1,1&width=9&height=9&x=1&y=1")
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let answer = String::from_utf8(body).unwrap();
    assert!(answer.contains(r#"version="1.1.1""#), "{answer}");
    assert!(answer.contains(r#"code="LayerNotDefined""#), "{answer}");
}

fn percent_encoded(text: &str) -> String {
    text.bytes().map(|byte| format!("%{byte:02X}")).collect()
}

fn assert_ows_exception(body: Vec<u8>, code: &str) {
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).expect("well formed exception report");
    let exception = descendant(document.root_element(), OWS_1_1_NAMESPACE, "Exception");
    assert_eq!(exception.attribute("exceptionCode"), Some(code), "{xml}");
}

#[tokio::test]
async fn wms_getmap_refuses_a_style_it_cannot_read() {
    for sld in [
        "<StyledLayerDescriptor><NamedLayer>",
        "<StyledLayerDescriptor/>",
        "<StyledLayerDescriptor><NamedLayer><UserStyle/></NamedLayer></StyledLayerDescriptor>",
        "<StyledLayerDescriptor><NamedLayer><UserStyle><Rule><PointSymbolizer><Graphic>\
         <Size>big</Size></Graphic></PointSymbolizer></Rule></UserStyle></NamedLayer>\
         </StyledLayerDescriptor>",
        "<StyledLayerDescriptor><NamedLayer><UserStyle><Rule><TextSymbolizer><Font>\
         <CssParameter name=\"font-size\">501</CssParameter></Font></TextSymbolizer></Rule>\
         </UserStyle></NamedLayer></StyledLayerDescriptor>",
        "<StyledLayerDescriptor><NamedLayer><UserStyle><Rule><PointSymbolizer><Graphic>\
         <Mark><WellKnownName>hexagon</WellKnownName></Mark></Graphic></PointSymbolizer></Rule>\
         </UserStyle></NamedLayer></StyledLayerDescriptor>",
    ] {
        let (status, body) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326&bbox=0,0,1,1&sld_body={}",
            percent_encoded(sld)
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{sld}");
        assert_ows_exception(body, "InvalidParameterValue");
    }
}

#[tokio::test]
async fn wms_refuses_a_color_with_characters_outside_ascii() {
    let mark = |parameter: &str| {
        percent_encoded(&format!(
            "<StyledLayerDescriptor><NamedLayer><UserStyle><Rule><PointSymbolizer><Graphic><Mark>\
             {parameter}</Mark></Graphic></PointSymbolizer></Rule></UserStyle></NamedLayer>\
             </StyledLayerDescriptor>"
        ))
    };
    for sld in [
        mark("<Fill><CssParameter name=\"fill\">#a€€</CssParameter></Fill>"),
        mark("<Stroke><CssParameter name=\"stroke\">#a€€</CssParameter></Stroke>"),
    ] {
        let (status, body) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326&bbox=7.40,43.72,7.44,43.75\
             &sld_body={sld}"
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_ows_exception(body, "InvalidParameterValue");
    }
}

#[tokio::test]
async fn wms_getmap_compares_the_scale_limits_of_a_rule_in_meters() {
    // 0.04 degrees over 256 pixels of 0.28 mm is a scale of 1 to 62,120
    for (limit, drawn) in [
        ("<MinScaleDenominator>62000</MinScaleDenominator>", true),
        ("<MinScaleDenominator>62200</MinScaleDenominator>", false),
        ("<MaxScaleDenominator>62200</MaxScaleDenominator>", true),
        ("<MaxScaleDenominator>62000</MaxScaleDenominator>", false),
    ] {
        let sld = percent_encoded(&format!(
            "<StyledLayerDescriptor><NamedLayer><UserStyle><Rule>{limit}<PointSymbolizer/>\
             </Rule></UserStyle></NamedLayer></StyledLayerDescriptor>"
        ));
        for request in [
            "version=1.3.0&crs=CRS:84&bbox=7.40,43.72,7.44,43.75",
            "version=1.3.0&crs=EPSG:4326&bbox=43.72,7.40,43.75,7.44",
            "version=1.3.0&crs=urn:ogc:def:crs:EPSG::4326&bbox=43.72,7.40,43.75,7.44",
        ] {
            let (status, body) = get(&format!(
                "/wms?request=GetMap&layers=monaco_pois&{request}&width=256&height=256&sld_body={sld}"
            ))
            .await;
            assert_eq!(status, StatusCode::OK, "{request}");
            assert_eq!(is_drawn(&body, 256, 177, 92), drawn, "{limit} {request}");
        }
    }
}

#[tokio::test]
async fn wms_getmap_background_follows_transparent_and_bgcolor() {
    for (parameters, background) in [
        ("", [255, 255, 255, 255]),
        ("&transparent=false", [255, 255, 255, 255]),
        ("&transparent=TRUE", [0, 0, 0, 0]),
        ("&TRANSPARENT=true&BGCOLOR=0x102030", [0, 0, 0, 0]),
        ("&BGCOLOR=0x102030", [16, 32, 48, 255]),
    ] {
        let (status, body) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326&bbox=0,0,1,1\
             &width=8&height=8{parameters}"
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{parameters}");
        assert_eq!(decode_png(&body)[..4], background, "{parameters}");
    }
    for parameters in ["transparent=yes", "bgcolor=red", "bgcolor=0xFFF"] {
        let (status, body) = get(&format!(
            "/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326&bbox=0,0,1,1&{parameters}"
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{parameters}");
        assert_ows_exception(body, "InvalidParameterValue");
    }
}

#[tokio::test]
async fn capabilities_of_an_unreachable_source_are_an_upstream_error() {
    for collections in [Vec::new(), MemSource::monaco().collections] {
        for uri in [
            "/wms?request=GetCapabilities",
            "/wfs?request=GetCapabilities",
            "/wmts?request=GetCapabilities",
        ] {
            let source = UnreachableSource {
                collections: collections.clone(),
            };
            let (status, body) = get_from(app_with(Arc::new(source)), uri).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{uri}");
            assert_ows_exception(body, "NoApplicableCode");
        }
    }
}

#[tokio::test]
async fn wms_getmap_does_not_fetch_an_sld_url() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();

    let (status, _) = get(&format!(
        "/wms?request=GetMap&layers=monaco_pois&crs=EPSG:4326&bbox=0,0,1,1\
         &width=64&height=64&SLD=http://{address}/style.sld"
    ))
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    let connection =
        tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept()).await;
    assert!(connection.is_err(), "the SLD address was connected to");
}

#[tokio::test]
async fn wfs_getfeature_returns_seeded_features() {
    let (status, body) = get("/wfs?request=GetFeature&typenames=monaco_pois").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["type"], "FeatureCollection");
    assert_eq!(json["features"].as_array().unwrap().len(), 3);
    assert_eq!(
        json["features"][0]["properties"]["name"],
        "Casino de Monte-Carlo"
    );
}

#[tokio::test]
async fn wfs_getfeature_respects_bbox_and_count() {
    let (_, body) =
        get("/wfs?request=GetFeature&typenames=monaco_pois&bbox=7.425,43.73,7.43,43.74").await;
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let feats = json["features"].as_array().unwrap();
    assert!(
        feats.len() < 3 && !feats.is_empty(),
        "bbox should filter some out"
    );

    let (_, body) = get("/wfs?request=GetFeature&typenames=monaco_pois&count=1").await;
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["features"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn wfs_getfeature_reads_the_bbox_in_the_axis_order_of_its_crs() {
    for bbox in [
        "43.73,7.425,43.74,7.43,urn:ogc:def:crs:EPSG::4326",
        "43.73,7.425,43.74,7.43,http://www.opengis.net/def/crs/EPSG/0/4326",
        "7.425,43.73,7.43,43.74,urn:ogc:def:crs:OGC:1.3:CRS84",
        "7.425,43.73,7.43,43.74,EPSG:4326",
        "7.425,43.73,7.43,43.74",
        "826547.2,5423753.7,827103.8,5425294.3,urn:ogc:def:crs:EPSG::3857",
    ] {
        let (status, body) = get(&format!(
            "/wfs?request=GetFeature&typenames=monaco_pois&bbox={bbox}"
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{bbox}");
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let ids: Vec<&str> = json["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|feature| feature["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["1", "3"], "{bbox}");
    }
}

#[tokio::test]
async fn wfs_getfeature_refuses_a_bbox_it_cannot_read() {
    for bbox in ["7.4,43.7,7.5", "7.4,43.7,7.5,43.8,EPSG:32632"] {
        let (status, body) = get(&format!(
            "/wfs?request=GetFeature&typenames=monaco_pois&bbox={bbox}"
        ))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bbox}");
        let xml = String::from_utf8(body).unwrap();
        let document = roxmltree::Document::parse(&xml).unwrap();
        let exception = descendant(document.root_element(), OWS_1_1_NAMESPACE, "Exception");
        assert_eq!(exception.attribute("locator"), Some("bbox"), "{bbox}");
    }
}

#[tokio::test]
async fn wmts_tile_returns_png() {
    let (status, body) =
        get("/wmts?request=GetTile&layer=monaco_pois&tilematrix=0&tilerow=0&tilecol=0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[0..4], &[137, 80, 78, 71]);
    // zoom 0 covers the whole world, so the points render
    let pixels = decode_png(&body);
    assert!(pixels.iter().any(|&b| b != pixels[0]));
}

#[tokio::test]
async fn wmts_tile_is_transparent_where_nothing_is_drawn() {
    let (_, body) =
        get("/wmts?request=GetTile&layer=monaco_pois&tilematrix=0&tilerow=0&tilecol=0").await;
    assert_eq!(decode_png(&body)[..4], [0, 0, 0, 0]);
}

#[tokio::test]
async fn wmts_refuses_a_tile_outside_the_tile_matrix_set() {
    for (tile, code) in [
        ("tilerow=0&tilecol=0", "MissingParameterValue"),
        (
            "tilematrix=EPSG:3857:5&tilerow=0&tilecol=0",
            "InvalidParameterValue",
        ),
        ("tilematrix=25&tilerow=0&tilecol=0", "InvalidParameterValue"),
        ("tilematrix=1&tilerow=2&tilecol=0", "InvalidParameterValue"),
        ("tilematrix=1&tilerow=0&tilecol=2", "InvalidParameterValue"),
    ] {
        let (status, body) = get(&format!("/wmts?request=GetTile&layer=monaco_pois&{tile}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{tile}");
        assert_ows_exception(body, code);
    }
    let (status, _) = get("/wmts/monaco_pois/WebMercatorQuad/1/2/0.png").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn wmts_rest_tile_returns_png() {
    let (status, body) = get("/wmts/monaco_pois/WebMercatorQuad/0/0/0.png").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[0..4], &[137, 80, 78, 71]);
}

#[tokio::test]
async fn ogc_collections_lists_datasets() {
    let (status, body) = get("/ogc/collections").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let cols = json["collections"].as_array().unwrap();
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0]["id"], "monaco_pois");
    assert_eq!(
        cols[0]["crs"],
        serde_json::json!(["http://www.opengis.net/def/crs/OGC/1.3/CRS84"])
    );
}

#[tokio::test]
async fn ogc_items_refuse_a_bbox_that_is_not_four_numbers() {
    for bbox in ["7.4,43.7,7.5", "a,b,c,d", "7.4,43.7,x,7.5,43.8"] {
        let (status, _) = get(&format!("/ogc/collections/monaco_pois/items?bbox={bbox}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bbox}");
    }
}

#[tokio::test]
async fn ogc_items_returns_features() {
    let (status, body) = get("/ogc/collections/monaco_pois/items?limit=2").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["type"], "FeatureCollection");
    assert_eq!(json["features"].as_array().unwrap().len(), 2);
    assert_eq!(json["numberMatched"], 3);
}

/// Status, content type and body, for the routes whose media type matters.
async fn get_typed(uri: &str) -> (StatusCode, String, Vec<u8>) {
    let response = app()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, content_type, bytes.to_vec())
}

fn links_by_rel(json: &serde_json::Value) -> HashMap<String, String> {
    json["links"]
        .as_array()
        .expect("links")
        .iter()
        .map(|l| {
            (
                l["rel"].as_str().unwrap().to_string(),
                l["href"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[tokio::test]
async fn ogc_item_returns_one_feature_with_links() {
    let (status, content_type, body) = get_typed("/ogc/collections/monaco_pois/items/2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/geo+json");
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["type"], "Feature");
    assert_eq!(json["id"], "2");
    assert_eq!(json["properties"]["name"], "Palais Princier");

    let links = links_by_rel(&json);
    assert_eq!(
        links["self"],
        "http://localhost:8080/ogc/collections/monaco_pois/items/2"
    );
    assert_eq!(
        links["collection"],
        "http://localhost:8080/ogc/collections/monaco_pois"
    );
}

#[tokio::test]
async fn ogc_item_404s_for_an_id_the_collection_does_not_have() {
    let (status, _) = get("/ogc/collections/monaco_pois/items/does-not-exist").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ogc_items_of_an_unknown_collection_are_not_found() {
    let (status, _) = get("/ogc/collections/nope/items").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = get("/ogc/collections/nope/items/1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ogc_items_links_page_forward_and_back() {
    let bbox = "7.4,43.7,7.5,43.8";
    let (status, body) = get(&format!(
        "/ogc/collections/monaco_pois/items?limit=1&offset=1&bbox={bbox}"
    ))
    .await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["numberMatched"], 3);
    assert_eq!(json["numberReturned"], 1);

    let links = links_by_rel(&json);
    let items = "http://localhost:8080/ogc/collections/monaco_pois/items";
    assert_eq!(
        links["self"],
        format!("{items}?limit=1&offset=1&bbox={bbox}")
    );
    assert_eq!(
        links["next"],
        format!("{items}?limit=1&offset=2&bbox={bbox}")
    );
    assert_eq!(
        links["prev"],
        format!("{items}?limit=1&offset=0&bbox={bbox}")
    );
    assert_eq!(
        links["collection"],
        "http://localhost:8080/ogc/collections/monaco_pois"
    );

    // the first page has nothing before it and the last nothing after it
    let (_, body) = get(&format!("{}?limit=2", "/ogc/collections/monaco_pois/items")).await;
    let first = links_by_rel(&serde_json::from_slice(&body).unwrap());
    assert!(!first.contains_key("prev"));
    assert!(first.contains_key("next"));

    let (_, body) = get("/ogc/collections/monaco_pois/items?limit=2&offset=2").await;
    let last = links_by_rel(&serde_json::from_slice(&body).unwrap());
    assert!(!last.contains_key("next"));
    assert_eq!(last["prev"], format!("{items}?limit=2&offset=0"));
}

/// Every route `build_router` registers, as axum spells it.
const REGISTERED_ROUTES: [&str; 19] = [
    "/health",
    "/healthz",
    "/readyz",
    "/metrics",
    "/wms",
    "/wcs",
    "/wfs",
    "/wmts",
    "/wmts/{layer}/{tms}/{matrix}/{row}/{col}",
    "/ogc/",
    "/ogc/api",
    "/ogc/conformance",
    "/ogc/collections",
    "/ogc/collections/{id}",
    "/ogc/collections/{id}/queryables",
    "/ogc/collections/{id}/items",
    "/ogc/collections/{id}/items/{featureId}",
    "/ogc/collections/{id}/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}",
    "/sld/symbology",
];

#[tokio::test]
async fn ogc_api_describes_every_registered_route() {
    let (status, content_type, body) = get_typed("/ogc/api").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/vnd.oai.openapi+json;version=3.0");
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["openapi"], "3.0.3");
    assert_eq!(json["servers"][0]["url"], "http://localhost:8080");

    let paths = json["paths"].as_object().expect("paths");
    for route in REGISTERED_ROUTES {
        assert!(paths.contains_key(route), "{route} is not described");
    }
    assert_eq!(paths.len(), REGISTERED_ROUTES.len(), "described: {paths:?}");
    assert!(paths["/ogc/collections/{id}/items"]["get"]["responses"]["200"].is_object());
    let items_parameters = paths["/ogc/collections/{id}/items"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let filter_lang = items_parameters
        .iter()
        .find(|parameter| parameter["name"] == "filter-lang")
        .unwrap();
    assert_eq!(
        filter_lang["schema"],
        serde_json::json!({
            "type": "string", "enum": ["cql2-text", "cql2-json"], "default": "cql2-text",
        })
    );
    assert!(paths["/sld/symbology"]["post"]["requestBody"].is_object());
    for scheme in ["bearer", "basic"] {
        assert_eq!(
            json["components"]["securitySchemes"][scheme]["scheme"],
            scheme
        );
    }
}

/// The document links the landing page calls `service-desc`.
#[tokio::test]
async fn ogc_landing_page_points_at_the_openapi_document() {
    let (_, body) = get("/ogc/").await;
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let links = links_by_rel(&json);
    let (status, _, _) =
        get_typed(links["service-desc"].trim_start_matches("http://localhost:8080")).await;
    assert_eq!(status, StatusCode::OK);
}

fn read_varint(bytes: &[u8], position: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = bytes[*position];
        *position += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

struct VectorTileLayer {
    name: String,
    version: u64,
    extent: u64,
    features: usize,
}

/// Walk the protobuf fields of an MVT tile the spec gives numbers to: layers
/// (3) holding name (1), features (2), extent (5) and version (15).
fn decode_vector_tile(bytes: &[u8]) -> Vec<VectorTileLayer> {
    let mut layers = Vec::new();
    let mut position = 0;
    while position < bytes.len() {
        let key = read_varint(bytes, &mut position);
        assert_eq!(key >> 3, 3, "only the layers field is expected");
        assert_eq!(key & 7, 2, "layers are length delimited");
        let length = read_varint(bytes, &mut position) as usize;
        layers.push(decode_vector_tile_layer(
            &bytes[position..position + length],
        ));
        position += length;
    }
    layers
}

fn decode_vector_tile_layer(bytes: &[u8]) -> VectorTileLayer {
    let mut layer = VectorTileLayer {
        name: String::new(),
        version: 0,
        extent: 0,
        features: 0,
    };
    let mut position = 0;
    while position < bytes.len() {
        let key = read_varint(bytes, &mut position);
        let field = key >> 3;
        match key & 7 {
            0 => {
                let value = read_varint(bytes, &mut position);
                match field {
                    5 => layer.extent = value,
                    15 => layer.version = value,
                    _ => {}
                }
            }
            2 => {
                let length = read_varint(bytes, &mut position) as usize;
                let body = &bytes[position..position + length];
                position += length;
                match field {
                    1 => layer.name = String::from_utf8(body.to_vec()).unwrap(),
                    2 => layer.features += 1,
                    _ => {}
                }
            }
            other => panic!("unexpected wire type {other} on field {field}"),
        }
    }
    layer
}

/// WebMercatorQuad tile holding all three seeded points, as tileMatrix, tileRow, tileCol.
const MONACO_TILE: (u32, u32, u32) = (12, 1493, 2132);

#[tokio::test]
async fn ogc_tile_returns_a_vector_tile_of_the_collection() {
    let (matrix, row, col) = MONACO_TILE;
    let (status, content_type, body) = get_typed(&format!(
        "/ogc/collections/monaco_pois/tiles/WebMercatorQuad/{matrix}/{row}/{col}"
    ))
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/vnd.mapbox-vector-tile");

    let layers = decode_vector_tile(&body);
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].name, "monaco_pois");
    assert_eq!(layers[0].version, 2);
    assert_eq!(layers[0].extent, 4096);
    assert_eq!(layers[0].features, 3);
}

#[tokio::test]
async fn ogc_tile_outside_the_seeded_area_carries_no_features() {
    let (status, _, body) =
        get_typed("/ogc/collections/monaco_pois/tiles/WebMercatorQuad/12/1493/2000").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(decode_vector_tile(&body)[0].features, 0);
}

#[tokio::test]
async fn ogc_tile_rejects_coordinates_outside_the_matrix() {
    let (status, _) = get("/ogc/collections/monaco_pois/tiles/WebMercatorQuad/1/2/0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = get("/ogc/collections/monaco_pois/tiles/WebMercatorQuad/25/0/0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn ogc_tile_404s_for_an_unknown_collection() {
    let (status, _) = get("/ogc/collections/nope/tiles/WebMercatorQuad/0/0/0").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ogc_collection_links_to_itself_its_items_and_its_tiles() {
    let (status, body) = get("/ogc/collections/monaco_pois").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let links = links_by_rel(&json);
    assert_eq!(
        links["self"],
        "http://localhost:8080/ogc/collections/monaco_pois"
    );
    assert_eq!(
        links["items"],
        "http://localhost:8080/ogc/collections/monaco_pois/items"
    );
    assert_eq!(
        links["http://www.opengis.net/def/rel/ogc/1.0/queryables"],
        "http://localhost:8080/ogc/collections/monaco_pois/queryables"
    );
    assert_eq!(
        links["tiles"],
        "http://localhost:8080/ogc/collections/monaco_pois/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}"
    );
}

const WMS_NAMESPACE: &str = "http://www.opengis.net/wms";
const WFS_NAMESPACE: &str = "http://www.opengis.net/wfs/2.0";
const OWS_1_1_NAMESPACE: &str = "http://www.opengis.net/ows/1.1";
const XSD_NAMESPACE: &str = "http://www.w3.org/2001/XMLSchema";

/// Extent of the three seeded Monaco points.
const MONACO_EXTENT: [f64; 4] = [7.4206, 43.7314, 7.4278, 43.7392];

fn descendants<'a>(
    node: roxmltree::Node<'a, 'a>,
    namespace: &str,
    name: &str,
) -> Vec<roxmltree::Node<'a, 'a>> {
    node.descendants()
        .filter(|n| n.tag_name().name() == name && n.tag_name().namespace() == Some(namespace))
        .collect()
}

fn descendant<'a>(
    node: roxmltree::Node<'a, 'a>,
    namespace: &str,
    name: &str,
) -> roxmltree::Node<'a, 'a> {
    descendants(node, namespace, name)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("{name} in {namespace}"))
}

fn text(node: roxmltree::Node<'_, '_>) -> String {
    node.text().unwrap_or_default().trim().to_string()
}

#[tokio::test]
async fn wms_getcapabilities_gives_each_layer_the_extent_of_its_features() {
    let (status, body) = get("/wms?request=GetCapabilities").await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).expect("well formed capabilities");
    let root = document.root_element();
    assert_eq!(root.tag_name().namespace(), Some(WMS_NAMESPACE));

    let named = descendants(root, WMS_NAMESPACE, "Layer")
        .into_iter()
        .find(|layer| {
            descendants(*layer, WMS_NAMESPACE, "Name")
                .first()
                .is_some_and(|name| text(*name) == "monaco_pois")
        })
        .expect("monaco_pois layer");
    let geographic = descendant(named, WMS_NAMESPACE, "EX_GeographicBoundingBox");
    let bound = |name: &str| {
        text(descendant(geographic, WMS_NAMESPACE, name))
            .parse::<f64>()
            .unwrap()
    };
    assert_eq!(bound("westBoundLongitude"), MONACO_EXTENT[0]);
    assert_eq!(bound("southBoundLatitude"), MONACO_EXTENT[1]);
    assert_eq!(bound("eastBoundLongitude"), MONACO_EXTENT[2]);
    assert_eq!(bound("northBoundLatitude"), MONACO_EXTENT[3]);
}

#[tokio::test]
async fn wfs_getcapabilities_gives_each_feature_type_the_extent_of_its_features() {
    let (status, body) = get("/wfs?request=GetCapabilities").await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).expect("well formed capabilities");
    let feature_type = descendant(document.root_element(), WFS_NAMESPACE, "FeatureType");
    assert_eq!(
        text(descendant(feature_type, WFS_NAMESPACE, "Name")),
        "dataset-monaco_pois"
    );
    let bounding_box = descendant(feature_type, OWS_1_1_NAMESPACE, "WGS84BoundingBox");
    assert_eq!(
        text(descendant(bounding_box, OWS_1_1_NAMESPACE, "LowerCorner")),
        "7.4206 43.7314"
    );
    assert_eq!(
        text(descendant(bounding_box, OWS_1_1_NAMESPACE, "UpperCorner")),
        "7.4278 43.7392"
    );
}

#[tokio::test]
async fn wfs_describefeaturetype_types_the_geometry_and_properties() {
    let (status, body) =
        get("/wfs?request=DescribeFeatureType&typenames=dataset-monaco_pois").await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).expect("well formed schema");
    let root = document.root_element();
    assert_eq!(root.tag_name().name(), "schema");

    let element = descendants(root, XSD_NAMESPACE, "element")
        .into_iter()
        .find(|node| node.attribute("name") == Some("dataset-monaco_pois"))
        .expect("top level element");
    assert_eq!(
        element.attribute("substitutionGroup"),
        Some("gml:AbstractFeature")
    );
    let properties: HashMap<&str, &str> = descendants(
        descendant(root, XSD_NAMESPACE, "sequence"),
        XSD_NAMESPACE,
        "element",
    )
    .into_iter()
    .map(|node| {
        (
            node.attribute("name").unwrap(),
            node.attribute("type").unwrap(),
        )
    })
    .collect();
    assert_eq!(properties["geometry"], "gml:PointPropertyType");
    assert_eq!(properties["name"], "xsd:string");
}

#[tokio::test]
async fn wfs_describefeaturetype_without_a_typename_describes_every_type() {
    let (status, body) = get("/wfs?request=DescribeFeatureType").await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).unwrap();
    let types = descendants(document.root_element(), XSD_NAMESPACE, "complexType");
    assert_eq!(types.len(), 1);
    assert_eq!(types[0].attribute("name"), Some("dataset-monaco_poisType"));
}

#[tokio::test]
async fn wfs_describefeaturetype_rejects_an_unknown_type() {
    let (status, body) = get("/wfs?request=DescribeFeatureType&typenames=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).expect("well formed exception report");
    let root = document.root_element();
    assert_eq!(root.tag_name().name(), "ExceptionReport");
    assert_eq!(root.tag_name().namespace(), Some(OWS_1_1_NAMESPACE));
    let exception = descendant(root, OWS_1_1_NAMESPACE, "Exception");
    assert_eq!(exception.attribute("locator"), Some("typeNames"));
}

#[tokio::test]
async fn wfs_getfeature_hits_counts_without_returning_features() {
    let (status, body) = get("/wfs?request=GetFeature&typenames=monaco_pois&resulttype=hits").await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).expect("well formed hits answer");
    let root = document.root_element();
    assert_eq!(root.tag_name().name(), "FeatureCollection");
    assert_eq!(root.tag_name().namespace(), Some(WFS_NAMESPACE));
    assert_eq!(root.attribute("numberMatched"), Some("3"));
    assert_eq!(root.attribute("numberReturned"), Some("0"));
    assert!(root.attribute("timeStamp").is_some());
}

#[tokio::test]
async fn wfs_getfeature_pages_with_startindex() {
    let (_, body) = get("/wfs?request=GetFeature&typenames=monaco_pois&startindex=1&count=1").await;
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["numberMatched"], 3);
    assert_eq!(json["numberReturned"], 1);
    assert_eq!(json["features"][0]["properties"]["name"], "Palais Princier");
}

#[tokio::test]
async fn wfs_getfeature_accepts_the_advertised_output_format() {
    let (status, _) =
        get("/wfs?request=GetFeature&typenames=monaco_pois&outputformat=application/json").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn wfs_getfeature_rejects_an_output_format_it_cannot_produce() {
    let (status, body) =
        get("/wfs?request=GetFeature&typenames=monaco_pois&outputformat=text/xml").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let xml = String::from_utf8(body).unwrap();
    let document = roxmltree::Document::parse(&xml).unwrap();
    let exception = descendant(document.root_element(), OWS_1_1_NAMESPACE, "Exception");
    assert_eq!(exception.attribute("locator"), Some("outputFormat"));
}

async fn post_sld(uri: &str, sld: &str) -> (StatusCode, serde_json::Value) {
    let response = app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/xml")
                .body(Body::from(sld.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

const CATEGORIZED_SLD: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<StyledLayerDescriptor version="1.0.0" xmlns:ogc="http://www.opengis.net/ogc">
  <NamedLayer>
    <Name>landuse</Name>
    <UserStyle>
      <Name>by-type</Name>
      <Rule>
        <ogc:Filter>
          <ogc:PropertyIsEqualTo>
            <ogc:PropertyName>type</ogc:PropertyName>
            <ogc:Literal>forest</ogc:Literal>
          </ogc:PropertyIsEqualTo>
        </ogc:Filter>
        <PolygonSymbolizer>
          <Fill><CssParameter name="fill">#1B7837</CssParameter></Fill>
        </PolygonSymbolizer>
      </Rule>
      <Rule>
        <ogc:Filter>
          <ogc:PropertyIsEqualTo>
            <ogc:PropertyName>type</ogc:PropertyName>
            <ogc:Literal>water</ogc:Literal>
          </ogc:PropertyIsEqualTo>
        </ogc:Filter>
        <PolygonSymbolizer>
          <Fill><CssParameter name="fill">#2166AC</CssParameter></Fill>
          <Stroke><CssParameter name="stroke-width">2</CssParameter></Stroke>
        </PolygonSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

#[tokio::test]
async fn sld_symbology_converts_a_categorized_style() {
    let (status, json) = post_sld("/sld/symbology", CATEGORIZED_SLD).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["layer"], "landuse");
    assert_eq!(json["style"], "by-type");
    assert_eq!(json["symbology"]["kind"], "categorized");
    assert_eq!(json["symbology"]["field"], "type");
    assert_eq!(
        json["symbology"]["categories"],
        serde_json::json!([
            {"value": "forest", "color": "#1B7837"},
            {"value": "water", "color": "#2166AC"},
        ])
    );

    let lost = json["unsupported"].as_array().unwrap();
    assert_eq!(
        lost.len(),
        1,
        "only the stroke width is left behind: {lost:?}"
    );
    assert_eq!(lost[0]["construct"], "Stroke");
}

#[tokio::test]
async fn sld_symbology_reports_what_it_cannot_carry() {
    let sld = r#"<StyledLayerDescriptor version="1.0.0" xmlns:ogc="http://www.opengis.net/ogc">
  <NamedLayer>
    <Name>places</Name>
    <UserStyle>
      <Name>labelled</Name>
      <Rule>
        <Name>capitals</Name>
        <MaxScaleDenominator>250000</MaxScaleDenominator>
        <ogc:Filter>
          <ogc:Or>
            <ogc:PropertyIsEqualTo>
              <ogc:PropertyName>kind</ogc:PropertyName>
              <ogc:Literal>capital</ogc:Literal>
            </ogc:PropertyIsEqualTo>
            <ogc:PropertyIsEqualTo>
              <ogc:PropertyName>kind</ogc:PropertyName>
              <ogc:Literal>city</ogc:Literal>
            </ogc:PropertyIsEqualTo>
          </ogc:Or>
        </ogc:Filter>
        <PointSymbolizer>
          <Graphic>
            <Mark>
              <WellKnownName>star</WellKnownName>
              <Fill><CssParameter name="fill">#333333</CssParameter></Fill>
            </Mark>
            <Size>14</Size>
          </Graphic>
        </PointSymbolizer>
        <TextSymbolizer>
          <Label><ogc:PropertyName>name</ogc:PropertyName></Label>
        </TextSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;

    let (status, json) = post_sld("/sld/symbology", sld).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        json["symbology"].is_null(),
        "an Or filter leaves no rule to apply: {json}"
    );

    let lost = json["unsupported"].as_array().unwrap();
    let constructs: Vec<&str> = lost
        .iter()
        .map(|entry| entry["construct"].as_str().unwrap())
        .collect();
    assert!(constructs.contains(&"Or"), "{constructs:?}");
    assert!(constructs.contains(&"TextSymbolizer"), "{constructs:?}");
    assert!(constructs.contains(&"Graphic"), "{constructs:?}");
    assert!(constructs.contains(&"ScaleDenominator"), "{constructs:?}");

    let or = lost.iter().find(|e| e["construct"] == "Or").unwrap();
    assert_eq!(or["rule_name"], "capitals");
    assert_eq!(or["rule_index"], 0);
}

#[tokio::test]
async fn sld_symbology_rejects_a_document_with_no_style() {
    let (status, _) = post_sld("/sld/symbology", "not an sld").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sld_symbology_selects_a_layer_and_style_by_name() {
    let (status, json) = post_sld(
        "/sld/symbology?layer=landuse&style=by-type",
        CATEGORIZED_SLD,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["symbology"]["kind"], "categorized");

    let (status, _) = post_sld("/sld/symbology?layer=missing", CATEGORIZED_SLD).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_served_map_is_counted_in_the_metrics() {
    fenestra_cli::metrics::install();
    get("/wms?SERVICE=WMS&REQUEST=GetCapabilities").await;

    let (status, body) = get("/metrics").await;

    assert_eq!(status, StatusCode::OK);
    let metrics = String::from_utf8(body.to_vec()).unwrap();
    assert!(metrics.contains("fenestra_wms_requests"), "{metrics}");
}
