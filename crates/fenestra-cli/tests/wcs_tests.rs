//! Integration tests driving the WCS routes against a generated GeoTIFF fixture.

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use fenestra_cli::caller::Caller;
use fenestra_cli::coverage::CoverageCatalog;
use fenestra_cli::source::{Collection, FeatureQuery, FeatureSource, SourceError};
use fenestra_cli::{AppState, build_router};
use fenestra_core::Feature;
use fenestra_core::crs::lonlat_to_web_mercator;
use std::sync::Arc;
use terrano_core::{
    CogParams, CogReader, GeoKeyDirectory, Nodata, Raster, read_geotiff, write_cog,
};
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

/// 4x3 grid over [10, 48.5, 12, 50] in EPSG:4326, 0.5 degree pixels,
/// value = row * 10 + col, with no data in row 1, column 1.
fn write_fixture(dir: &std::path::Path) {
    write_grid(dir, Some(-9999.0));
}

fn write_grid(dir: &std::path::Path, nodata: Option<f64>) {
    let mut raster = Raster::new(4, 3, 0.5, f64::NAN);
    for row in 0..3 {
        for col in 0..4 {
            raster.set(row, col, (row * 10 + col) as f64);
        }
    }
    if nodata.is_some() {
        raster.set(1, 1, f64::NAN);
    }
    let params = CogParams {
        tile_width: 4,
        tile_height: 3,
        overview_levels: 0,
        geo_keys: GeoKeyDirectory::geographic(4326),
        origin_x: 10.0,
        origin_y: 50.0,
        pixel_width: 0.5,
        pixel_height: 0.5,
        striped: true,
        nodata: nodata.map(Nodata::F64),
        ..CogParams::default()
    };
    let mut file = std::fs::File::create(dir.join("dem.tif")).unwrap();
    write_cog(&raster, &params, &mut file).unwrap();
}

fn app(coverage_dir: &std::path::Path) -> axum::Router {
    let state = AppState {
        source: Arc::new(EmptySource),
        coverages: Arc::new(CoverageCatalog::new(coverage_dir)),
        base_url: "http://localhost:8080".into(),
    };
    build_router(state)
}

async fn get(dir: &std::path::Path, uri: &str) -> (StatusCode, Vec<u8>) {
    let response = app(dir)
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn wcs_getcapabilities_lists_coverages() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(dir.path(), "/wcs?service=WCS&request=GetCapabilities").await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("<wcs:CoverageId>dem</wcs:CoverageId>"));
    assert!(xml.contains("version=\"2.0.1\""));
}

#[tokio::test]
async fn wcs_getcapabilities_empty_dir_is_valid() {
    let dir = tempfile::tempdir().unwrap();
    let (status, body) = get(dir.path(), "/wcs?service=WCS&request=GetCapabilities").await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("<wcs:Contents>"));
    assert!(!xml.contains("CoverageSummary"));
}

#[tokio::test]
async fn wcs_describecoverage_reports_envelope_and_grid() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=DescribeCoverage&coverageId=dem",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("axisLabels=\"Lat Long\""));
    assert!(xml.contains("<gml:lowerCorner>48.5 10</gml:lowerCorner>"));
    assert!(xml.contains("<gml:upperCorner>50 12</gml:upperCorner>"));
    assert!(xml.contains("<gml:high>3 2</gml:high>"));
    assert!(xml.contains("http://www.opengis.net/def/crs/EPSG/0/4326"));
    assert!(xml.contains("<swe:field name=\"band1\">"));
}

#[tokio::test]
async fn wcs_getcoverage_full_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=GetCoverage&coverageId=dem",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (raster, meta) = read_geotiff(&body).unwrap();
    assert_eq!(raster.width(), 4);
    assert_eq!(raster.height(), 3);
    assert_eq!(meta.geo_keys.epsg(), Some(4326));
    assert!((meta.origin_x - 10.0).abs() < 1e-9);
    assert!((meta.origin_y - 50.0).abs() < 1e-9);
    assert_eq!(raster.get(2, 3), Some(23.0));
    assert_eq!(raster.get(1, 1), Some(-9999.0));
    assert_eq!(declared_nodata(&body), Some(Nodata::F64(-9999.0)));
}

#[tokio::test]
async fn wcs_getcoverage_bbox_subset_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=GetCoverage&coverageId=dem\
         &subset=x(10.5,11.5)&subset=y(49.0,50.0)",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (raster, meta) = read_geotiff(&body).unwrap();
    // cols 1..3, rows 0..2 of the fixture
    assert_eq!(raster.width(), 2);
    assert_eq!(raster.height(), 2);
    assert!((meta.origin_x - 10.5).abs() < 1e-9);
    assert!((meta.origin_y - 50.0).abs() < 1e-9);
    assert_eq!(raster.get(0, 0), Some(1.0));
    assert_eq!(raster.get(1, 1), Some(12.0));
}

#[tokio::test]
async fn wcs_getcoverage_unknown_coverage_is_exception() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=GetCoverage&coverageId=nope",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("exceptionCode=\"NoSuchCoverage\""));
}

#[tokio::test]
async fn wcs_getcoverage_disjoint_bbox_is_exception() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=GetCoverage&coverageId=dem&subset=x(100,110)",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("exceptionCode=\"InvalidSubsetting\""));
}

#[tokio::test]
async fn wcs_getcoverage_reversed_bbox_is_exception() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=GetCoverage&coverageId=dem&subset=x(11.5,10.5)",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("exceptionCode=\"InvalidSubsetting\""));
}

#[tokio::test]
async fn wcs_getcoverage_bad_axis_is_exception() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=GetCoverage&coverageId=dem&subset=time(1,2)",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("exceptionCode=\"InvalidAxisLabel\""));
}

#[tokio::test]
async fn wcs_getcoverage_unsupported_format_is_an_exception() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(
        dir.path(),
        "/wcs?service=WCS&request=GetCoverage&coverageId=dem&format=image/png",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("exceptionCode=\"InvalidParameterValue\""));
}

#[tokio::test]
async fn wcs_describecoverage_missing_param_is_exception() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let (status, body) = get(dir.path(), "/wcs?service=WCS&request=DescribeCoverage").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let xml = String::from_utf8(body).unwrap();
    assert!(xml.contains("exceptionCode=\"MissingParameterValue\""));
}

fn declared_nodata(tiff: &[u8]) -> Option<Nodata> {
    CogReader::open(tiff).unwrap().levels()[0].nodata()
}

async fn get_dem(dir: &std::path::Path, parameters: &str) -> (StatusCode, Vec<u8>) {
    let uri = format!("/wcs?service=WCS&request=GetCoverage&coverageId=dem&{parameters}");
    get(dir, &uri).await
}

struct Answer {
    raster: Raster,
    epsg: Option<u16>,
    bounds: [f64; 4],
}

async fn dem(dir: &std::path::Path, parameters: &str) -> Answer {
    let (status, body) = get_dem(dir, parameters).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (raster, meta) = read_geotiff(&body).unwrap();
    Answer {
        epsg: meta.geo_keys.epsg(),
        bounds: [
            meta.origin_x,
            meta.origin_y - meta.pixel_height * raster.height() as f64,
            meta.origin_x + meta.pixel_width * raster.width() as f64,
            meta.origin_y,
        ],
        raster,
    }
}

impl Answer {
    fn size(&self) -> [usize; 2] {
        [self.raster.width(), self.raster.height()]
    }

    fn value_at(&self, [x, y]: [f64; 2]) -> f64 {
        let [min_x, min_y, max_x, max_y] = self.bounds;
        let column = (x - min_x) / (max_x - min_x) * self.raster.width() as f64;
        let row = (max_y - y) / (max_y - min_y) * self.raster.height() as f64;
        self.raster.get(row as usize, column as usize).unwrap()
    }
}

fn assert_close(actual: [f64; 4], expected: [f64; 4], tolerance: f64) {
    for (actual_side, expected_side) in actual.iter().zip(expected) {
        assert!(
            (actual_side - expected_side).abs() <= tolerance,
            "{actual:?} is not {expected:?}"
        );
    }
}

#[tokio::test]
async fn wcs_scaling_changes_the_size_and_keeps_the_extent() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    for (parameters, size) in [
        ("scaleFactor=2.0", [8, 6]),
        ("scaleFactor=0.5", [2, 2]),
        ("scaleAxes=i(3)", [12, 3]),
        ("scaleSize=x(9),y(6)", [9, 6]),
        ("scaleSize=Long(8)", [8, 3]),
        ("scaleExtent=i(0:7),j(0:5)", [8, 6]),
    ] {
        let answer = dem(dir.path(), parameters).await;
        assert_eq!(answer.size(), size, "{parameters}");
        assert_eq!(answer.epsg, Some(4326));
        assert_close(answer.bounds, [10.0, 48.5, 12.0, 50.0], 1e-9);
    }

    let doubled = dem(dir.path(), "scaleFactor=2.0").await;
    for row in 0..6 {
        for column in 0..8 {
            let expected = match (row / 2, column / 2) {
                (1, 1) => -9999.0,
                (source_row, source_column) => (source_row * 10 + source_column) as f64,
            };
            assert_eq!(doubled.raster.get(row, column), Some(expected));
        }
    }
}

#[tokio::test]
async fn wcs_scaling_follows_the_subset() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let answer = dem(
        dir.path(),
        "subset=x(10.5,11.5)&subset=y(49.0,50.0)&scaleSize=i(4),j(4)",
    )
    .await;
    assert_eq!(answer.size(), [4, 4]);
    assert_close(answer.bounds, [10.5, 49.0, 11.5, 50.0], 1e-9);
    assert_eq!(answer.raster.get(0, 0), Some(1.0));
    assert_eq!(answer.raster.get(3, 0), Some(-9999.0));
}

#[tokio::test]
async fn wcs_outputcrs_places_every_cell_where_it_was() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    for crs in [
        "http://www.opengis.net/def/crs/EPSG/0/3857",
        "EPSG:3857",
        "urn:ogc:def:crs:EPSG::3857",
    ] {
        let answer = dem(
            dir.path(),
            &format!("outputCrs={crs}&scaleSize=i(80),j(90)"),
        )
        .await;
        assert_eq!(answer.epsg, Some(3857));
        assert_eq!(answer.size(), [80, 90]);
        let [left, bottom] = lonlat_to_web_mercator(10.0, 48.5);
        let [right, top] = lonlat_to_web_mercator(12.0, 50.0);
        assert_close(answer.bounds, [left, bottom, right, top], 60_000.0);
        assert!((answer.bounds[0] - left).abs() < 1e-3);
        assert!((answer.bounds[3] - top).abs() < 1e-3);
        for row in 0..3 {
            for column in 0..4 {
                let centre = lonlat_to_web_mercator(
                    10.25 + 0.5 * f64::from(column),
                    49.75 - 0.5 * f64::from(row),
                );
                let expected = if (row, column) == (1, 1) {
                    -9999.0
                } else {
                    f64::from(row * 10 + column)
                };
                assert_eq!(answer.value_at(centre), expected, "{row} {column}");
            }
        }
    }
}

#[tokio::test]
async fn wcs_reprojected_cells_outside_the_coverage_have_the_nodata_of_the_file() {
    for (nodata, expected) in [(Some(-32768.0), -32768.0), (None, f64::NAN)] {
        let dir = tempfile::tempdir().unwrap();
        write_grid(dir.path(), nodata);
        let parameters =
            "outputCrs=http://www.opengis.net/def/crs/EPSG/0/25833&scaleSize=i(100),j(100)";
        let (status, body) = get_dem(dir.path(), parameters).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(declared_nodata(&body), Some(Nodata::F64(expected)));
        let answer = dem(dir.path(), parameters).await;
        assert_eq!(answer.epsg, Some(25833));
        // meridians lean west of zone 33 northwards, so two corners are outside the coverage
        let values = answer.raster.data();
        let is_nodata = |value: &&f64| **value == expected || value.is_nan() && expected.is_nan();
        let absent = values.iter().filter(is_nodata).count();
        assert!((100..5000).contains(&absent), "{absent}");
        let [min_x, min_y, max_x, max_y] = answer.bounds;
        // proj puts 10.25, 49.75 at 157884.07, 5521670.18 in EPSG:25833
        let first_cell = [157_884.07, 5_521_670.18];
        assert!((min_x..max_x).contains(&first_cell[0]));
        assert!((min_y..max_y).contains(&first_cell[1]));
        assert_eq!(answer.value_at(first_cell), 0.0);
    }
}

#[tokio::test]
async fn wcs_subsettingcrs_is_the_crs_of_the_subset_and_by_default_of_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let [left, bottom] = lonlat_to_web_mercator(10.6, 49.1);
    let [right, top] = lonlat_to_web_mercator(11.4, 49.9);
    let subset = format!(
        "subset=x({left},{right})&subset=y({bottom},{top})\
         &subsettingCrs=http://www.opengis.net/def/crs/EPSG/0/3857"
    );
    let native = dem(dir.path(), &format!("{subset}&outputCrs=EPSG:4326")).await;
    assert_eq!(native.epsg, Some(4326));
    assert_close(native.bounds, [10.5, 49.0, 11.5, 50.0], 1e-9);
    assert_eq!(native.raster.data(), [1.0, 2.0, -9999.0, 12.0]);
    assert_eq!(dem(dir.path(), &subset).await.epsg, Some(3857));

    let open = format!("subset=x({left},*)&subsettingCrs=EPSG:3857&outputCrs=EPSG:4326");
    let open = dem(dir.path(), &open).await;
    assert_close(open.bounds, [10.5, 48.5, 12.0, 50.0], 1e-9);
}

#[tokio::test]
async fn wcs_scaling_and_crs_errors_have_the_codes_of_the_extensions() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    for (parameters, code, status) in [
        ("scaleFactor=0", "InvalidScaleFactor", StatusCode::NOT_FOUND),
        ("scaleFactor=", "InvalidScaleFactor", StatusCode::NOT_FOUND),
        ("scaleSize=i(0)", "InvalidExtent", StatusCode::NOT_FOUND),
        (
            "scaleSize=time(5)",
            "ScaleAxisUndefined",
            StatusCode::NOT_FOUND,
        ),
        (
            "scaleFactor=2&scaleSize=i(5)",
            "InvalidParameterValue",
            StatusCode::BAD_REQUEST,
        ),
        (
            "scaleFactor=1e9",
            "InvalidParameterValue",
            StatusCode::BAD_REQUEST,
        ),
        (
            "scaleSize=i(4000000000),j(4000000000)",
            "InvalidParameterValue",
            StatusCode::BAD_REQUEST,
        ),
        (
            "interpolation=linear",
            "InvalidParameterValue",
            StatusCode::BAD_REQUEST,
        ),
        // 5773 is a height, 5513 has southing and westing axes
        (
            "outputCrs=EPSG:5773",
            "OutputCrs-NotSupported",
            StatusCode::NOT_FOUND,
        ),
        (
            "outputCrs=EPSG:5513",
            "OutputCrs-NotSupported",
            StatusCode::NOT_FOUND,
        ),
        (
            "outputCrs=%22%3E%3C",
            "OutputCrs-NotSupported",
            StatusCode::NOT_FOUND,
        ),
        (
            "subsettingCrs=EPSG:1",
            "SubsettingCrs-NotSupported",
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (actual_status, body) = get_dem(dir.path(), parameters).await;
        assert_eq!(actual_status, status, "{parameters}");
        let xml = String::from_utf8(body).unwrap();
        let document = roxmltree::Document::parse(&xml).unwrap();
        let exception = document.root_element().first_element_child().unwrap();
        assert_eq!(exception.attribute("exceptionCode"), Some(code), "{xml}");
    }
}

#[tokio::test]
async fn wcs_capabilities_list_the_crs_getcoverage_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let (_, body) = get(dir.path(), "/wcs?service=WCS&request=GetCapabilities").await;
    let xml = String::from_utf8(body).unwrap();
    let lists = |code: u16| {
        xml.contains(&format!(
            "crsSupported>http://www.opengis.net/def/crs/EPSG/0/{code}</"
        ))
    };
    for code in [4326, 3857, 32632, 2154, 3031, 27700] {
        assert!(lists(code), "{code}");
    }
    // a height, a geocentric crs, a 3d crs and a crs with a westing axis
    for code in [5773, 4978, 4979, 5513] {
        assert!(!lists(code), "{code}");
    }
}

#[tokio::test]
async fn wcs_a_world_coverage_is_cut_at_the_edge_of_web_mercator() {
    let dir = tempfile::tempdir().unwrap();
    let raster = Raster::from_vec(36, 18, vec![7.0; 36 * 18], 10.0, f64::NAN).unwrap();
    let params = CogParams {
        tile_width: 36,
        tile_height: 18,
        overview_levels: 0,
        origin_x: -180.0,
        origin_y: 90.0,
        pixel_width: 10.0,
        pixel_height: 10.0,
        striped: true,
        ..CogParams::default()
    };
    let mut file = std::fs::File::create(dir.path().join("dem.tif")).unwrap();
    write_cog(&raster, &params, &mut file).unwrap();
    let answer = dem(dir.path(), "outputCrs=EPSG:3857").await;
    let half = 20_037_508.342_789_244;
    let cell = (answer.bounds[2] - answer.bounds[0]) / answer.raster.width() as f64;
    assert_close(answer.bounds, [-half, -half, half, half], cell);
    assert!(answer.raster.data().iter().all(|value| *value == 7.0));
}
