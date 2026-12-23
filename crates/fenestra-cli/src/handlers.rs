//! Axum request handlers for WMS, WFS, WMTS, WCS, and OGC API Features.

use crate::caller::Caller;
use crate::coverage::CoverageError;
use crate::coverage_crs::{SUPPORTED_EPSG_CODES, converted_bounds, supported_epsg_code, transform};
use crate::openapi::{OPENAPI_MEDIA_TYPE, openapi_document};
use crate::render::{Crs, bbox_to_4326, build_layer, parse_crs, project_feature, resolve_style};
use crate::source::{Collection, FeatureQuery, SourceError};
use crate::{AppState, metrics_counter};
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use fenestra_core::crs::{EPSG_3857, EPSG_4326};
use fenestra_core::mvt::mvt_features;
use fenestra_core::renderer::{
    feature_indices_at_pixel, pointer_tolerance_pixels, render_map, symbol_overhang_pixels,
};
use fenestra_core::xml::{OWS_1_1_NAMESPACE, OWS_2_0_NAMESPACE};
use fenestra_core::{
    BboxFilter, CollectionInfo, ConformanceDeclaration, DESCRIBE_FEATURE_TYPE_FORMAT, Error,
    FEATURE_INFO_FORMATS, FEATURE_INFO_JSON, FEATURE_INFO_TEXT, Feature, FeatureTypeSchema,
    GEOJSON_OUTPUT_FORMAT, LandingPage, Link, Queryable, QueryablesDocument, SCALING_PARAMETERS,
    ServiceConfig, Style, TRANSPARENT_BACKGROUND, WHITE_BACKGROUND, WmsGetMapRequest,
    WmtsGetTileRequest, cql2_text_to_json, describe_feature_type_xml, features_bbox,
    paginate_features, parse_scaling, parse_sld, sld_to_symbology, wfs_hits_xml,
    wms_1_1_exception_xml, wms_1_3_exception_xml, wmts_capabilities_xml,
};
use jung_mvt::{DEFAULT_EXTENT, MVT_MEDIA_TYPE, MvtLayer, encode_tile};
use serde::Serialize;
use std::collections::HashMap;

/// Media type of a GeoJSON feature or feature collection.
const GEOJSON_MEDIA_TYPE: &str = "application/geo+json";

/// The only tile matrix set the vector tile route serves.
const WEB_MERCATOR_QUAD: &str = "WebMercatorQuad";

/// Features per page when no `limit` is given.
const DEFAULT_ITEMS_LIMIT: usize = 10;

/// Extent advertised for a collection whose features have no geometry.
const WORLD_BBOX: [f64; 4] = [-180.0, -90.0, 180.0, 90.0];

/// GetFeature output formats accepted as a request for GeoJSON.
const GEOJSON_OUTPUT_FORMAT_ALIASES: [&str; 4] = [
    GEOJSON_OUTPUT_FORMAT,
    "json",
    "geojson",
    "application/geo+json",
];

/// OGC KVP parameters with case-insensitive keys.
struct Kvp(HashMap<String, String>);

impl Kvp {
    fn new(raw: HashMap<String, String>) -> Self {
        Self(
            raw.into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v))
                .collect(),
        )
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .get(key)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    fn get_or_empty(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    fn first(&self, keys: &[&str]) -> Option<&str> {
        keys.iter().find_map(|k| self.get(k))
    }
}

fn png_response(bytes: Vec<u8>) -> Response {
    ([("content-type", "image/png")], bytes).into_response()
}

fn xml_response(body: String) -> Response {
    ([("content-type", "application/xml")], body).into_response()
}

fn bad_request(msg: impl std::fmt::Display) -> Response {
    (StatusCode::BAD_REQUEST, msg.to_string()).into_response()
}

fn upstream_error(msg: impl std::fmt::Display) -> Response {
    (StatusCode::BAD_GATEWAY, msg.to_string()).into_response()
}

fn not_found(msg: impl std::fmt::Display) -> Response {
    (StatusCode::NOT_FOUND, msg.to_string()).into_response()
}

/// A source failure as a status: a name the source does not know is the
/// client's mistake, anything else is the upstream's.
fn source_error(err: SourceError) -> Response {
    match err {
        SourceError::NotFound(what) => not_found(format!("{what} not found")),
        SourceError::InvalidQuery(msg) => bad_request(msg),
        SourceError::Upstream(msg) => upstream_error(msg),
    }
}

fn ows_exception(
    status: StatusCode,
    code: &str,
    locator: &str,
    message: impl std::fmt::Display,
) -> Response {
    (
        status,
        [("content-type", "application/xml")],
        fenestra_core::ows_exception_xml(OWS_1_1_NAMESPACE, code, locator, &message.to_string()),
    )
        .into_response()
}

fn upstream_exception(err: SourceError) -> Response {
    ows_exception(StatusCode::BAD_GATEWAY, "NoApplicableCode", "request", err)
}

/// Serialize a body as JSON under a media type of its own.
fn json_response(content_type: &'static str, body: &impl Serialize) -> Response {
    match serde_json::to_vec(body) {
        Ok(bytes) => ([("content-type", content_type)], bytes).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Normalize a bbox so component 0/1 are the minimums.
fn norm_bbox(b: [f64; 4]) -> BboxFilter {
    BboxFilter {
        min_x: b[0].min(b[2]),
        min_y: b[1].min(b[3]),
        max_x: b[0].max(b[2]),
        max_y: b[1].max(b[3]),
    }
}

fn drawn_area(
    bbox: [f64; 4],
    crs: Crs,
    image: &WmsGetMapRequest,
    overhang_pixels: f64,
) -> BboxFilter {
    let shown = norm_bbox(bbox);
    let overhang_x = overhang_pixels * (shown.max_x - shown.min_x) / f64::from(image.width);
    let overhang_y = overhang_pixels * (shown.max_y - shown.min_y) / f64::from(image.height);
    norm_bbox(bbox_to_4326(
        [
            shown.min_x - overhang_x,
            shown.min_y - overhang_y,
            shown.max_x + overhang_x,
            shown.max_y + overhang_y,
        ],
        crs,
    ))
}

fn within(bbox: BboxFilter) -> FeatureQuery {
    FeatureQuery {
        bbox: Some(bbox),
        ..FeatureQuery::default()
    }
}

fn one_feature() -> FeatureQuery {
    FeatureQuery {
        limit: Some(1),
        ..FeatureQuery::default()
    }
}

async fn per_layer<T: Send + 'static>(
    state: &AppState,
    caller: &Caller,
    layers: &[String],
    query: &FeatureQuery,
    map: fn(Vec<Feature>) -> T,
) -> Result<Vec<T>, SourceError> {
    let mut tasks = tokio::task::JoinSet::new();
    for (index, layer) in layers.iter().enumerate() {
        let source = state.source.clone();
        let caller = caller.clone();
        let layer = layer.clone();
        let query = query.clone();
        tasks.spawn(async move {
            let mapped = match source.features(&caller, &layer, &query).await {
                Ok(features) => Ok(map(features)),
                Err(SourceError::NotFound(_)) => Ok(map(Vec::new())),
                Err(e) => Err(e),
            };
            (index, mapped)
        });
    }
    let mut results: Vec<Option<T>> = (0..layers.len()).map(|_| None).collect();
    while let Some(joined) = tasks.join_next().await {
        let (index, value) = joined.expect("layer fetch task");
        results[index] = Some(value?);
    }
    Ok(results
        .into_iter()
        .map(|value| value.expect("every layer mapped"))
        .collect())
}

fn extent_of(features: Vec<Feature>) -> [f64; 4] {
    features_bbox(&features).unwrap_or(WORLD_BBOX)
}

fn first_of(features: Vec<Feature>) -> Option<Feature> {
    features.into_iter().next()
}

/// Build the capabilities view of the source: one layer per collection, with
/// the extent of its features.
async fn config_with_layers(
    state: &AppState,
    caller: &Caller,
) -> Result<ServiceConfig, SourceError> {
    let mut config = ServiceConfig::default();
    let collections = state.source.collections(caller).await?;
    let names: Vec<String> = collections.iter().map(|c| c.id.clone()).collect();
    let extents = per_layer(state, caller, &names, &FeatureQuery::default(), extent_of).await?;
    config.layers = collections
        .iter()
        .zip(extents)
        .map(|(collection, bbox)| fenestra_core::LayerConfig {
            name: collection.id.clone(),
            title: collection.title.clone(),
            srs: vec![EPSG_4326.to_string(), EPSG_3857.to_string()],
            bbox,
            source: String::new(),
        })
        .collect();
    Ok(config)
}

// ─── WMS ─────────────────────────────────────────────────────────────────────

pub async fn wms(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Query(raw): Query<HashMap<String, String>>,
) -> Response {
    metrics_counter("fenestra_wms_requests");
    let kvp = Kvp::new(raw);
    match kvp.get("request").unwrap_or("GetCapabilities") {
        "GetCapabilities" => {
            let config = match config_with_layers(&state, &caller).await {
                Ok(config) => config,
                Err(e) => return upstream_exception(e),
            };
            xml_response(fenestra_core::capabilities::wms_capabilities_xml(
                &config,
                &state.base_url,
            ))
        }
        "GetMap" => render_getmap(&state, &caller, &kvp).await,
        "GetFeatureInfo" => feature_info(&state, &caller, &kvp).await,
        other => bad_request(format!("Unsupported WMS request: {other}")),
    }
}

fn map_background(kvp: &Kvp) -> Result<[u8; 4], Error> {
    let transparent = kvp.get("transparent").unwrap_or("FALSE");
    if transparent.eq_ignore_ascii_case("TRUE") {
        return Ok(TRANSPARENT_BACKGROUND);
    }
    if !transparent.eq_ignore_ascii_case("FALSE") {
        return Err(Error::InvalidRequest(format!(
            "TRANSPARENT must be TRUE or FALSE, got {transparent}"
        )));
    }
    let Some(color) = kvp.get("bgcolor") else {
        return Ok(WHITE_BACKGROUND);
    };
    let [_, red, green, blue] = color
        .strip_prefix("0x")
        .or_else(|| color.strip_prefix("0X"))
        .filter(|digits| digits.len() == 6)
        .and_then(|digits| u32::from_str_radix(digits, 16).ok())
        .ok_or_else(|| {
            Error::InvalidRequest(format!("BGCOLOR must be written as 0xRRGGBB, got {color}"))
        })?
        .to_be_bytes();
    Ok([red, green, blue, 255])
}

fn requested_styles(kvp: &Kvp, layers: &[&str]) -> Result<Vec<Style>, Error> {
    let Some(document) = kvp.get("sld_body") else {
        return Ok(vec![Style::default(); layers.len()]);
    };
    let sld = parse_sld(document)?;
    layers
        .iter()
        .map(|layer| resolve_style(&sld, layer))
        .collect()
}

const MAX_IMAGE_SIDE: u32 = 4096;

struct RequestedMap {
    image: WmsGetMapRequest,
    crs: Crs,
    bbox: [f64; 4],
}

fn is_wms_1_3(kvp: &Kvp) -> bool {
    kvp.get("version") == Some("1.3.0")
}

fn requested_map(kvp: &Kvp) -> Result<RequestedMap, Error> {
    if kvp.get("sld").is_some() {
        return Err(Error::InvalidRequest(
            "SLD by URL is not supported, send the document in SLD_BODY".to_string(),
        ));
    }
    let width: u32 = kvp.get("width").and_then(|s| s.parse().ok()).unwrap_or(256);
    let height: u32 = kvp
        .get("height")
        .and_then(|s| s.parse().ok())
        .unwrap_or(256);
    let image_sides = 1..=MAX_IMAGE_SIDE;
    if !image_sides.contains(&width) || !image_sides.contains(&height) {
        return Err(Error::InvalidRequest(format!(
            "WIDTH and HEIGHT must be from 1 to {MAX_IMAGE_SIDE}, got {width}x{height}"
        )));
    }
    let crs_name = kvp.first(&["crs", "srs"]).unwrap_or(EPSG_4326);
    let mut request_crs = parse_crs(crs_name)?;
    // wms 1.3.0 is latitude first for EPSG:4326, wms 1.1.1 is longitude first
    if is_wms_1_3(kvp) && crs_name.eq_ignore_ascii_case(EPSG_4326) {
        request_crs.latitude_first = true;
    }
    let world = if request_crs.latitude_first {
        "-90,-180,90,180"
    } else {
        "-180,-90,180,90"
    };
    let mut image = WmsGetMapRequest {
        layers: kvp.get("layers").unwrap_or("").to_string(),
        styles: kvp.get("styles").unwrap_or("").to_string(),
        crs: request_crs.crs.epsg_name().to_string(),
        bbox: kvp.get("bbox").unwrap_or(world).to_string(),
        width,
        height,
        format: kvp.get("format").unwrap_or("image/png").to_string(),
        background: WHITE_BACKGROUND,
    };
    let bbox = request_crs.x_first(image.parse_bbox()?);
    image.bbox = bbox.map(|value| value.to_string()).join(",");
    Ok(RequestedMap {
        image,
        crs: request_crs.crs,
        bbox,
    })
}

fn listed_names(names: &str) -> Vec<&str> {
    names.split(',').filter(|name| !name.is_empty()).collect()
}

async fn render_getmap(state: &AppState, caller: &Caller, kvp: &Kvp) -> Response {
    let mut map = match requested_map(kvp) {
        Ok(map) => map,
        Err(e) => return bad_request(e),
    };
    map.image.background = match map_background(kvp) {
        Ok(background) => background,
        Err(e) => {
            return ows_exception(
                StatusCode::BAD_REQUEST,
                "InvalidParameterValue",
                "request",
                e,
            );
        }
    };
    let layer_names = listed_names(&map.image.layers);
    let styles = match requested_styles(kvp, &layer_names) {
        Ok(styles) => styles,
        Err(e) => {
            return ows_exception(
                StatusCode::BAD_REQUEST,
                "InvalidParameterValue",
                "sld_body",
                e,
            );
        }
    };

    let mut render_layers = Vec::new();
    for (name, style) in layer_names.into_iter().zip(styles) {
        let area = drawn_area(
            map.bbox,
            map.crs,
            &map.image,
            symbol_overhang_pixels(&style),
        );
        let features = match state.source.features(caller, name, &within(area)).await {
            Ok(f) => f,
            Err(e) => return upstream_error(e),
        };
        render_layers.push(build_layer(name, &features, map.crs, style));
    }

    png_response(render_map(&map.image, &render_layers))
}

fn wms_exception(
    kvp: &Kvp,
    status: StatusCode,
    code: Option<&str>,
    message: impl std::fmt::Display,
) -> Response {
    let message = message.to_string();
    let (media_type, report) = if is_wms_1_3(kvp) {
        ("text/xml", wms_1_3_exception_xml(code, &message))
    } else {
        (
            "application/vnd.ogc.se_xml",
            wms_1_1_exception_xml(code, &message),
        )
    };
    (status, [("content-type", media_type)], report).into_response()
}

fn requested_pixel(kvp: &Kvp, image: &WmsGetMapRequest) -> Option<[u32; 2]> {
    let coordinate = |keys: &[&str], side: u32| {
        kvp.first(keys)
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|pixel| *pixel < side)
    };
    Some([
        coordinate(&["i", "x"], image.width)?,
        coordinate(&["j", "y"], image.height)?,
    ])
}

fn area_around_pixel(
    map: &RequestedMap,
    [column, row]: [u32; 2],
    tolerance_pixels: f64,
) -> BboxFilter {
    let [min_x, min_y, max_x, max_y] = map.bbox;
    let pixel_width = (max_x - min_x) / f64::from(map.image.width);
    let pixel_height = (max_y - min_y) / f64::from(map.image.height);
    let x = min_x + (f64::from(column) + 0.5) * pixel_width;
    let y = max_y - (f64::from(row) + 0.5) * pixel_height;
    norm_bbox(bbox_to_4326(
        [
            x - tolerance_pixels * pixel_width,
            y - tolerance_pixels * pixel_height,
            x + tolerance_pixels * pixel_width,
            y + tolerance_pixels * pixel_height,
        ],
        map.crs,
    ))
}

#[derive(Serialize)]
struct FeatureInLayer {
    layer: String,
    #[serde(flatten)]
    feature: Feature,
}

#[derive(Serialize)]
struct FeatureInfo {
    #[serde(rename = "type")]
    collection_type: &'static str,
    features: Vec<FeatureInLayer>,
}

fn feature_info_text(found: &[FeatureInLayer]) -> String {
    let mut text = String::new();
    for FeatureInLayer { layer, feature } in found {
        let id = feature.id.as_deref().unwrap_or("");
        text.push_str(&format!("layer: {layer}\nfeature: {id}\n"));
        for (name, value) in feature.properties.as_object().into_iter().flatten() {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            text.push_str(&format!("  {name} = {value}\n"));
        }
    }
    text
}

const MAX_FEATURE_COUNT: usize = 100;

async fn feature_info(state: &AppState, caller: &Caller, kvp: &Kvp) -> Response {
    let refused =
        |code, message: String| wms_exception(kvp, StatusCode::BAD_REQUEST, code, message);
    let map = match requested_map(kvp) {
        Ok(map) => map,
        Err(e) => {
            let crs_code = if is_wms_1_3(kvp) {
                "InvalidCRS"
            } else {
                "InvalidSRS"
            };
            let code = matches!(e, Error::UnsupportedCrs(_)).then_some(crs_code);
            return refused(code, e.to_string());
        }
    };
    let [min_x, min_y, max_x, max_y] = map.bbox;
    if !map.bbox.iter().all(|value| value.is_finite()) || min_x >= max_x || min_y >= max_y {
        return refused(
            None,
            "BBOX must have a minimum below its maximum on both axes".to_string(),
        );
    }
    let info_format = kvp.get("info_format").unwrap_or(FEATURE_INFO_JSON);
    if !FEATURE_INFO_FORMATS.contains(&info_format) {
        return refused(
            Some("InvalidFormat"),
            format!(
                "INFO_FORMAT must be one of {}, got {info_format}",
                FEATURE_INFO_FORMATS.join(", ")
            ),
        );
    }
    let Some(pixel) = requested_pixel(kvp, &map.image) else {
        return refused(
            Some("InvalidPoint"),
            format!(
                "I and J (X and Y in WMS 1.1.1) must be a pixel of the {}x{} map",
                map.image.width, map.image.height
            ),
        );
    };
    let layer_names = listed_names(kvp.get("query_layers").unwrap_or(""));
    if layer_names.is_empty() {
        return refused(None, "QUERY_LAYERS is required".to_string());
    }
    let styles = match requested_styles(kvp, &layer_names) {
        Ok(styles) => styles,
        Err(e) => return refused(None, e.to_string()),
    };
    // wms gives FEATURE_COUNT the default of 1 when it is not a positive integer
    let feature_count = kvp
        .get("feature_count")
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|count| *count > 0)
        .unwrap_or(1)
        .min(MAX_FEATURE_COUNT);

    let mut found = Vec::new();
    for (name, style) in layer_names.into_iter().zip(styles) {
        let area = area_around_pixel(&map, pixel, pointer_tolerance_pixels(&style));
        let features = match state.source.features(caller, name, &within(area)).await {
            Ok(features) => features,
            Err(e @ SourceError::NotFound(_)) => {
                return wms_exception(kvp, StatusCode::NOT_FOUND, Some("LayerNotDefined"), e);
            }
            Err(e) => return wms_exception(kvp, StatusCode::BAD_GATEWAY, None, e),
        };
        let layer = build_layer(name, &features, map.crs, style);
        let hits = match feature_indices_at_pixel(&map.image, &layer, pixel) {
            Ok(hits) => hits,
            Err(e) => return refused(None, e.to_string()),
        };
        found.extend(
            hits.into_iter()
                .take(feature_count)
                .map(|index| FeatureInLayer {
                    layer: name.to_string(),
                    feature: features[index].clone(),
                }),
        );
    }
    if info_format == FEATURE_INFO_TEXT {
        return (
            [("content-type", FEATURE_INFO_TEXT)],
            feature_info_text(&found),
        )
            .into_response();
    }
    json_response(
        FEATURE_INFO_JSON,
        &FeatureInfo {
            collection_type: "FeatureCollection",
            features: found,
        },
    )
}

// ─── WFS ─────────────────────────────────────────────────────────────────────

pub async fn wfs(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Query(raw): Query<HashMap<String, String>>,
) -> Response {
    metrics_counter("fenestra_wfs_requests");
    let kvp = Kvp::new(raw);
    match kvp.get("request").unwrap_or("GetCapabilities") {
        "GetCapabilities" => {
            let mut config = match config_with_layers(&state, &caller).await {
                Ok(config) => config,
                Err(e) => return upstream_exception(e),
            };
            for layer in &mut config.layers {
                layer.name = wfs_type_name(&layer.name);
            }
            xml_response(fenestra_core::capabilities::wfs_capabilities_xml(
                &config,
                &state.base_url,
            ))
        }
        "DescribeFeatureType" => describe_feature_type(&state, &caller, &kvp).await,
        "GetFeature" => get_feature(&state, &caller, &kvp).await,
        other => ows_exception(
            StatusCode::BAD_REQUEST,
            "OperationNotSupported",
            "request",
            format!("Unsupported WFS request: {other}"),
        ),
    }
}

const WFS_TYPE_NAME_PREFIX: &str = "dataset-";

fn wfs_type_name(collection_id: &str) -> String {
    // xml schema names cannot start with a digit, and most dataset ids do
    format!("{WFS_TYPE_NAME_PREFIX}{collection_id}")
}

fn requested_collection_ids(kvp: &Kvp) -> Vec<&str> {
    kvp.first(&["typenames", "typename", "type_names"])
        .unwrap_or("")
        .split(',')
        .map(|name| name.rsplit(':').next().unwrap_or(name).trim())
        .filter(|name| !name.is_empty())
        .map(|name| name.strip_prefix(WFS_TYPE_NAME_PREFIX).unwrap_or(name))
        .collect()
}

async fn describe_feature_type(state: &AppState, caller: &Caller, kvp: &Kvp) -> Response {
    let collections = match state.source.collections(caller).await {
        Ok(c) => c,
        Err(e) => return upstream_error(e),
    };
    let requested = requested_collection_ids(kvp);
    let selected: Vec<&Collection> = if requested.is_empty() {
        collections.iter().collect()
    } else {
        let mut selected = Vec::new();
        for name in requested {
            let Some(collection) = collections.iter().find(|c| c.id == name) else {
                return ows_exception(
                    StatusCode::NOT_FOUND,
                    "InvalidParameterValue",
                    "typeNames",
                    format!("unknown feature type {name}"),
                );
            };
            selected.push(collection);
        }
        selected
    };

    let names: Vec<String> = selected.iter().map(|c| c.id.clone()).collect();
    let samples = match per_layer(state, caller, &names, &one_feature(), first_of).await {
        Ok(samples) => samples,
        Err(e) => return upstream_exception(e),
    };
    let schemas: Vec<FeatureTypeSchema> = selected
        .iter()
        .zip(&samples)
        .map(|(collection, sample)| {
            FeatureTypeSchema::derive(
                &wfs_type_name(&collection.id),
                &collection.geometry_type,
                sample.as_ref(),
            )
        })
        .collect();
    (
        [("content-type", DESCRIBE_FEATURE_TYPE_FORMAT)],
        describe_feature_type_xml(&schemas),
    )
        .into_response()
}

fn wfs_timestamp(time: jiff::Timestamp) -> String {
    // jiff trims every trailing zero from the fraction, so the digits are set in groups of three
    let fraction_digits = match time.subsec_nanosecond() {
        0 => 0,
        nanosecond if nanosecond % 1_000_000 == 0 => 3,
        nanosecond if nanosecond % 1_000 == 0 => 6,
        _ => 9,
    };
    format!(
        "{:.fraction_digits$}",
        time.display_with_offset(jiff::tz::Offset::UTC)
    )
}

fn parse_wfs_bbox(value: &str) -> Result<BboxFilter, Error> {
    let (corners, crs_name) = match value.match_indices(',').nth(3) {
        Some((comma, _)) => (&value[..comma], value[comma + 1..].trim()),
        None => (value, EPSG_4326),
    };
    let request_crs = parse_crs(crs_name)?;
    let corners = BboxFilter::parse(corners).ok_or_else(|| {
        Error::InvalidRequest(format!(
            "BBOX must be four numbers and an optional CRS, got {value}"
        ))
    })?;
    let bbox = request_crs.x_first([corners.min_x, corners.min_y, corners.max_x, corners.max_y]);
    Ok(norm_bbox(bbox_to_4326(bbox, request_crs.crs)))
}

async fn get_feature(state: &AppState, caller: &Caller, kvp: &Kvp) -> Response {
    if let Some(format) = kvp.first(&["outputformat", "output_format"])
        && !GEOJSON_OUTPUT_FORMAT_ALIASES
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(format))
    {
        return ows_exception(
            StatusCode::BAD_REQUEST,
            "InvalidParameterValue",
            "outputFormat",
            format!("unsupported outputFormat {format}, only {GEOJSON_OUTPUT_FORMAT}"),
        );
    }
    if let Some(srs_name) = kvp.first(&["srsname", "srs_name"])
        && !crs_matches(EPSG_4326, srs_name)
    {
        return ows_exception(
            StatusCode::BAD_REQUEST,
            "InvalidParameterValue",
            "srsName",
            format!("unsupported srsName {srs_name}, features are served in {EPSG_4326}"),
        );
    }
    let result_type = kvp
        .first(&["resulttype", "result_type"])
        .unwrap_or("results");
    let hits_only = result_type.eq_ignore_ascii_case("hits");
    let count = kvp
        .first(&["count", "maxfeatures"])
        .and_then(|s| s.parse::<usize>().ok());
    let start_index = kvp
        .first(&["startindex", "start_index"])
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let query = match kvp.get("bbox").map(parse_wfs_bbox).transpose() {
        Ok(bbox) => FeatureQuery {
            bbox,
            ..FeatureQuery::default()
        },
        Err(e) => {
            return ows_exception(StatusCode::BAD_REQUEST, "InvalidParameterValue", "bbox", e);
        }
    };

    // numberMatched and resultType=hits both need the whole set, so the page
    // narrows the answer rather than the fetch
    let mut collected: Vec<Feature> = Vec::new();
    for name in requested_collection_ids(kvp) {
        match state.source.features(caller, name, &query).await {
            Ok(features) => collected.extend(features),
            Err(e) => return upstream_error(e),
        }
    }

    if hits_only {
        let timestamp = wfs_timestamp(jiff::Timestamp::now());
        return xml_response(wfs_hits_xml(collected.len(), &timestamp));
    }
    Json(paginate_features(
        &collected,
        start_index,
        count.unwrap_or(usize::MAX),
    ))
    .into_response()
}

// ─── WMTS ────────────────────────────────────────────────────────────────────

pub async fn wmts(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Query(raw): Query<HashMap<String, String>>,
) -> Response {
    metrics_counter("fenestra_wms_requests");
    let kvp = Kvp::new(raw);
    match kvp.get("request").unwrap_or("GetCapabilities") {
        "GetCapabilities" => {
            let config = match config_with_layers(&state, &caller).await {
                Ok(config) => config,
                Err(e) => return upstream_exception(e),
            };
            xml_response(wmts_capabilities_xml(&config.layers, &state.base_url))
        }
        "GetTile" => {
            let layer = kvp.get("layer").unwrap_or("");
            let number = |keys: &[&str]| kvp.first(keys).and_then(|s| s.parse::<u32>().ok());
            match (
                kvp.first(&["tilematrix", "tile_matrix"]),
                number(&["tilerow", "tile_row"]),
                number(&["tilecol", "tile_col"]),
            ) {
                (Some(matrix), Some(row), Some(col)) => {
                    render_tile(&state, &caller, layer, matrix, row, col).await
                }
                _ => ows_exception(
                    StatusCode::BAD_REQUEST,
                    "MissingParameterValue",
                    "request",
                    "GetTile requires TILEMATRIX and whole numbers in TILEROW and TILECOL",
                ),
            }
        }
        other => bad_request(format!("Unsupported WMTS request: {other}")),
    }
}

pub async fn wmts_rest(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path((layer, _tms, matrix, row, col)): Path<(String, String, String, u32, String)>,
) -> Response {
    metrics_counter("fenestra_wms_requests");
    let col = col.trim_end_matches(".png");
    match col.parse::<u32>() {
        Ok(col) => render_tile(&state, &caller, &layer, &matrix, row, col).await,
        Err(_) => bad_request("invalid tile column"),
    }
}

async fn render_tile(
    state: &AppState,
    caller: &Caller,
    layer: &str,
    matrix: &str,
    row: u32,
    col: u32,
) -> Response {
    let tile = match WmtsGetTileRequest::parse(
        layer,
        "default",
        "WebMercatorQuad",
        matrix,
        row,
        col,
        "image/png",
    ) {
        Ok(t) => t,
        Err(e) => {
            return ows_exception(
                StatusCode::BAD_REQUEST,
                "InvalidParameterValue",
                "request",
                e,
            );
        }
    };
    let (min_x, min_y, max_x, max_y) = tile.tile_bounds();
    let request = WmsGetMapRequest {
        layers: layer.to_string(),
        styles: String::new(),
        crs: EPSG_3857.to_string(),
        bbox: format!("{min_x},{min_y},{max_x},{max_y}"),
        width: 256,
        height: 256,
        format: "image/png".to_string(),
        background: TRANSPARENT_BACKGROUND,
    };
    let style = Style::default();
    let area = drawn_area(
        [min_x, min_y, max_x, max_y],
        Crs::WebMercator,
        &request,
        symbol_overhang_pixels(&style),
    );
    let features = match state.source.features(caller, layer, &within(area)).await {
        Ok(f) => f,
        Err(e) => return upstream_error(e),
    };
    let render_layers = vec![build_layer(layer, &features, Crs::WebMercator, style)];
    png_response(render_map(&request, &render_layers))
}

// ─── WCS ─────────────────────────────────────────────────────────────────────

fn tiff_response(bytes: Vec<u8>) -> Response {
    ([("content-type", "image/tiff")], bytes).into_response()
}

/// OWS ExceptionReport response, the WCS error convention.
fn wcs_exception(
    status: StatusCode,
    code: &str,
    locator: &str,
    message: impl std::fmt::Display,
) -> Response {
    (
        status,
        [("content-type", "application/xml")],
        fenestra_core::ows_exception_xml(OWS_2_0_NAMESPACE, code, locator, &message.to_string()),
    )
        .into_response()
}

fn coverage_error_response(err: CoverageError) -> Response {
    match err {
        CoverageError::NotFound(id) => wcs_exception(
            StatusCode::NOT_FOUND,
            "NoSuchCoverage",
            "coverageId",
            format!("coverage {id} not found"),
        ),
        CoverageError::TooLarge(reason) => wcs_exception(
            StatusCode::BAD_REQUEST,
            "InvalidParameterValue",
            "request",
            reason,
        ),
        other => wcs_exception(
            StatusCode::INTERNAL_SERVER_ERROR,
            "NoApplicableCode",
            "coverageId",
            other,
        ),
    }
}

/// True when `given` names the same CRS as native `EPSG:<code>`.
fn crs_matches(native: &str, given: &str) -> bool {
    let code = native.strip_prefix("EPSG:").unwrap_or(native);
    let given = given.to_ascii_lowercase();
    given == native.to_ascii_lowercase()
        || given == format!("http://www.opengis.net/def/crs/epsg/0/{code}")
        || given == format!("urn:ogc:def:crs:epsg::{code}")
}

// WCS KVP allows repeated SUBSET parameters, so this handler extracts query
// pairs instead of a map.
pub async fn wcs(
    State(state): State<AppState>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    metrics_counter("fenestra_wcs_requests");
    let subsets: Vec<String> = pairs
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("subset"))
        .map(|(_, v)| v.clone())
        .collect();
    let kvp = Kvp::new(pairs.into_iter().collect());
    match kvp.get("request").unwrap_or("GetCapabilities") {
        "GetCapabilities" => {
            let ids = state.coverages.ids();
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            let title = fenestra_core::ServiceConfig::default().title;
            xml_response(fenestra_core::wcs_capabilities_xml(
                &title,
                &refs,
                &SUPPORTED_EPSG_CODES,
            ))
        }
        "DescribeCoverage" => describe_coverage(&state, &kvp),
        "GetCoverage" => {
            // tokio answers no other request on a thread that is busy resampling
            tokio::task::spawn_blocking(move || get_coverage(&state, &kvp, &subsets))
                .await
                .expect("coverage task")
        }
        other => wcs_exception(
            StatusCode::BAD_REQUEST,
            "OperationNotSupported",
            "request",
            format!("Unsupported WCS request: {other}"),
        ),
    }
}

fn describe_coverage(state: &AppState, kvp: &Kvp) -> Response {
    let Some(ids) = kvp.get("coverageid") else {
        return wcs_exception(
            StatusCode::BAD_REQUEST,
            "MissingParameterValue",
            "coverageId",
            "COVERAGEID is required",
        );
    };
    let mut descriptions = Vec::new();
    for id in ids.split(',').filter(|s| !s.is_empty()) {
        match state.coverages.describe(id) {
            Ok(desc) => descriptions.push(desc),
            Err(e) => return coverage_error_response(e),
        }
    }
    xml_response(fenestra_core::describe_coverage_xml(&descriptions))
}

fn get_coverage(state: &AppState, kvp: &Kvp, subsets: &[String]) -> Response {
    let Some(coverage_id) = kvp.get("coverageid") else {
        return wcs_exception(
            StatusCode::BAD_REQUEST,
            "MissingParameterValue",
            "coverageId",
            "COVERAGEID is required",
        );
    };
    if let Some(format) = kvp.get("format")
        && !format.eq_ignore_ascii_case("image/tiff")
    {
        return wcs_exception(
            StatusCode::BAD_REQUEST,
            "InvalidParameterValue",
            "format",
            format!("unsupported format {format}, only image/tiff"),
        );
    }
    if kvp.get("interpolation").is_some() {
        return wcs_exception(
            StatusCode::BAD_REQUEST,
            "InvalidParameterValue",
            "interpolation",
            "interpolation is not supported, cells are resampled by nearest neighbour",
        );
    }
    let mut scalings = SCALING_PARAMETERS
        .iter()
        .filter_map(|parameter| Some((*parameter, kvp.get_or_empty(parameter)?)));
    let scaling = match (scalings.next(), scalings.next()) {
        (None, _) => None,
        (Some((parameter, value)), None) => match parse_scaling(parameter, value) {
            Ok(scaling) => Some(scaling),
            Err(e) => return wcs_exception(StatusCode::NOT_FOUND, e.code(), value, e),
        },
        (Some((first, _)), Some((second, _))) => {
            return wcs_exception(
                StatusCode::BAD_REQUEST,
                "InvalidParameterValue",
                second,
                format!("{first} and {second} cannot be combined"),
            );
        }
    };

    let coverage = match state.coverages.read(coverage_id) {
        Ok(v) => v,
        Err(e) => return coverage_error_response(e),
    };
    let native = coverage.epsg;
    let requested_epsg = |parameter: &str, code: &str| {
        let Some(crs) = kvp.get_or_empty(parameter) else {
            return Ok(None);
        };
        if crs_matches(&format!("EPSG:{native}"), crs) {
            return Ok(Some(native));
        }
        supported_epsg_code(crs).map(Some).ok_or_else(|| {
            Box::new(wcs_exception(
                StatusCode::NOT_FOUND,
                code,
                crs,
                format!("CRS {crs} is not supported"),
            ))
        })
    };
    let subsetting_epsg = match requested_epsg("subsettingcrs", "SubsettingCrs-NotSupported") {
        Ok(epsg) => epsg.unwrap_or(native),
        Err(response) => return *response,
    };
    let output_epsg = match requested_epsg("outputcrs", "OutputCrs-NotSupported") {
        Ok(epsg) => epsg.unwrap_or(subsetting_epsg),
        Err(response) => return *response,
    };
    let no_transform = |crs: u16| {
        wcs_exception(
            StatusCode::NOT_FOUND,
            "CrsMismatch",
            &format!("EPSG:{crs}"),
            format!(
                "coverage {coverage_id} cannot be converted between EPSG:{native} and EPSG:{crs}"
            ),
        )
    };

    let mut request = fenestra_core::WcsGetCoverageRequest {
        coverage_id: coverage_id.to_string(),
        format: "image/tiff".to_string(),
        subset_x: None,
        subset_y: None,
        subset_time: None,
        range_subset: None,
        interpolation: None,
    };
    for subset in subsets {
        let (axis, spec) = match fenestra_core::parse_subset(subset) {
            Ok(parsed) => parsed,
            Err(fenestra_core::Error::InvalidAxisLabel(label)) => {
                return wcs_exception(
                    StatusCode::NOT_FOUND,
                    "InvalidAxisLabel",
                    "subset",
                    format!("unknown axis {label}"),
                );
            }
            Err(e) => {
                return wcs_exception(StatusCode::NOT_FOUND, "InvalidSubsetting", "subset", e);
            }
        };
        let slot = match axis {
            fenestra_core::SubsetAxis::X => &mut request.subset_x,
            fenestra_core::SubsetAxis::Y => &mut request.subset_y,
        };
        if slot.is_some() {
            return wcs_exception(
                StatusCode::NOT_FOUND,
                "InvalidSubsetting",
                "subset",
                "duplicate subset axis",
            );
        }
        *slot = Some(spec);
    }
    if let Err(e) = request.validate() {
        return wcs_exception(
            StatusCode::BAD_REQUEST,
            "InvalidParameterValue",
            "request",
            e,
        );
    }

    let bbox = if subsets.is_empty() || subsetting_epsg == native {
        request.effective_bbox(&coverage.bounds)
    } else {
        let (Ok(from_native), Ok(to_native)) = (
            transform(native, subsetting_epsg),
            transform(subsetting_epsg, native),
        ) else {
            return no_transform(subsetting_epsg);
        };
        let Some(full) = converted_bounds(&from_native, coverage.bounds) else {
            return no_transform(subsetting_epsg);
        };
        let [min_x, min_y, max_x, max_y] = request.effective_bbox(&full);
        let subset = [
            if min_x.is_finite() { min_x } else { full[0] },
            if min_y.is_finite() { min_y } else { full[1] },
            if max_x.is_finite() { max_x } else { full[2] },
            if max_y.is_finite() { max_y } else { full[3] },
        ];
        if subset[0] > subset[2] || subset[1] > subset[3] {
            return wcs_exception(
                StatusCode::NOT_FOUND,
                "InvalidSubsetting",
                "subset",
                "subset low exceeds high",
            );
        }
        let Some(bbox) = converted_bounds(&to_native, subset) else {
            return no_transform(subsetting_epsg);
        };
        bbox
    };
    let mut answer = match coverage.cropped(bbox) {
        Ok(v) => v,
        Err(e) => return wcs_exception(StatusCode::NOT_FOUND, "InvalidSubsetting", "subset", e),
    };

    let mut grid = answer.grid();
    let mut to_native = None;
    if output_epsg != native {
        let (Ok(forward), Ok(inverse)) = (
            transform(native, output_epsg),
            transform(output_epsg, native),
        ) else {
            return no_transform(output_epsg);
        };
        let Some(reprojected) = grid.reprojected(native, output_epsg, &forward) else {
            return no_transform(output_epsg);
        };
        grid = reprojected;
        to_native = Some(inverse);
    }
    if let Some(scaling) = scaling {
        [grid.columns, grid.rows] = scaling.scaled_size([grid.columns, grid.rows]);
    }
    if scaling.is_some() || to_native.is_some() {
        answer = match answer.resampled(&grid, output_epsg, to_native.as_ref()) {
            Ok(resampled) => resampled,
            Err(e) => return coverage_error_response(e),
        };
    }
    match answer.to_geotiff() {
        Ok(bytes) => tiff_response(bytes),
        Err(e) => coverage_error_response(e),
    }
}

// ─── OGC API Features ────────────────────────────────────────────────────────

#[derive(Serialize)]
struct CollectionsResponse {
    collections: Vec<CollectionInfo>,
    links: Vec<Link>,
}

fn link(href: String, rel: &str, media_type: &str, title: &str) -> Link {
    Link {
        href,
        rel: rel.to_string(),
        media_type: Some(media_type.to_string()),
        title: Some(title.to_string()),
    }
}

const QUERYABLES_RELATION: &str = "http://www.opengis.net/def/rel/ogc/1.0/queryables";
const QUERYABLES_MEDIA_TYPE: &str = "application/schema+json";

fn collection_info(collection: &Collection, base_url: &str) -> CollectionInfo {
    let self_href = format!("{base_url}/ogc/collections/{}", collection.id);
    CollectionInfo {
        id: collection.id.clone(),
        title: collection.title.clone(),
        description: format!("Ptolemy dataset {}", collection.id),
        item_type: "feature".to_string(),
        crs: vec![CRS84.to_string()],
        links: vec![
            link(
                self_href.clone(),
                "self",
                "application/json",
                &collection.title,
            ),
            link(
                format!("{self_href}/queryables"),
                QUERYABLES_RELATION,
                QUERYABLES_MEDIA_TYPE,
                "Properties a filter can use",
            ),
            link(
                format!("{self_href}/items"),
                "items",
                GEOJSON_MEDIA_TYPE,
                &collection.title,
            ),
            link(
                format!(
                    "{self_href}/tiles/{WEB_MERCATOR_QUAD}/{{tileMatrix}}/{{tileRow}}/{{tileCol}}"
                ),
                "tiles",
                MVT_MEDIA_TYPE,
                "Vector tiles on the WebMercatorQuad grid",
            ),
        ],
    }
}

pub async fn landing(State(state): State<AppState>) -> Response {
    let page = LandingPage::new(
        "Fenestra OGC API",
        "OGC API Features backed by Ptolemy",
        &format!("{}/ogc", state.base_url),
    );
    Json(page).into_response()
}

pub async fn conformance() -> Response {
    Json(ConformanceDeclaration::ogc_api_features()).into_response()
}

pub async fn collections(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
) -> Response {
    match state.source.collections(&caller).await {
        Ok(cols) => {
            let collections = cols
                .iter()
                .map(|c| collection_info(c, &state.base_url))
                .collect();
            Json(CollectionsResponse {
                collections,
                links: vec![Link {
                    href: format!("{}/ogc/collections", state.base_url),
                    rel: "self".to_string(),
                    media_type: Some("application/json".to_string()),
                    title: None,
                }],
            })
            .into_response()
        }
        Err(e) => upstream_error(e),
    }
}

pub async fn collection(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Response {
    match state.source.collections(&caller).await {
        Ok(cols) => match cols.iter().find(|c| c.id == id) {
            Some(c) => Json(collection_info(c, &state.base_url)).into_response(),
            None => (StatusCode::NOT_FOUND, format!("collection {id} not found")).into_response(),
        },
        Err(e) => upstream_error(e),
    }
}

pub async fn queryables(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Response {
    let collections = match state.source.collections(&caller).await {
        Ok(collections) => collections,
        Err(e) => return source_error(e),
    };
    let Some(collection) = collections.into_iter().find(|c| c.id == id) else {
        return not_found(format!("collection {id} not found"));
    };
    let mut queryables = match state.source.declared_queryables(&caller, &id).await {
        Ok(queryables) => queryables,
        Err(e) => return source_error(e),
    };
    if queryables.is_empty() {
        let sample = match state.source.features(&caller, &id, &one_feature()).await {
            Ok(features) => first_of(features),
            Err(e) => return source_error(e),
        };
        queryables = sample
            .as_ref()
            .map(Queryable::of_properties)
            .unwrap_or_default();
    }
    json_response(
        QUERYABLES_MEDIA_TYPE,
        &QueryablesDocument::new(
            format!("{}/ogc/collections/{id}/queryables", state.base_url),
            collection.title,
            &collection.geometry_type,
            queryables,
        ),
    )
}

/// A page URL for the items of a collection. The bbox is the parsed one, so a
/// query string cannot travel through a link untouched.
fn items_href(items_url: &str, limit: usize, offset: usize, kvp: &Kvp) -> String {
    let mut href = format!("{items_url}?limit={limit}&offset={offset}");
    if let Some(b) = kvp.get("bbox").and_then(BboxFilter::parse) {
        let b = norm_bbox([b.min_x, b.min_y, b.max_x, b.max_y]);
        href.push_str(&format!(
            "&bbox={},{},{},{}",
            b.min_x, b.min_y, b.max_x, b.max_y
        ));
    }
    let mut filters = form_urlencoded::Serializer::new(String::new());
    for name in ["datetime", "filter", "filter-lang", "filter-crs"] {
        if let Some(value) = kvp.get(name) {
            filters.append_pair(name, value);
        }
    }
    let filters = filters.finish();
    if !filters.is_empty() {
        href.push_str(&format!("&{filters}"));
    }
    href
}

pub(crate) const FILTER_LANGUAGES: [&str; 2] = ["cql2-text", "cql2-json"];
pub(crate) const CRS84: &str = "http://www.opengis.net/def/crs/OGC/1.3/CRS84";

fn requested_filter(kvp: &Kvp) -> Result<Option<serde_json::Value>, Error> {
    let language = kvp
        .get_or_empty("filter-lang")
        .unwrap_or(FILTER_LANGUAGES[0]);
    if !FILTER_LANGUAGES.contains(&language) {
        return Err(Error::InvalidRequest(format!(
            "filter-lang must be one of {}, got {language}",
            FILTER_LANGUAGES.join(", ")
        )));
    }
    if let Some(crs) = kvp.get_or_empty("filter-crs")
        && crs != CRS84
    {
        return Err(Error::InvalidRequest(format!(
            "filter-crs must be {CRS84}, got {crs}"
        )));
    }
    let Some(filter) = kvp.get_or_empty("filter") else {
        return Ok(None);
    };
    if language == "cql2-text" {
        return cql2_text_to_json(filter).map(Some);
    }
    serde_json::from_str(filter)
        .map(Some)
        .map_err(|e| Error::InvalidRequest(format!("filter is not readable JSON: {e}")))
}

pub async fn items(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    Query(raw): Query<HashMap<String, String>>,
) -> Response {
    let kvp = Kvp::new(raw);
    let limit = kvp
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_ITEMS_LIMIT);
    let offset = kvp
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let bbox = match kvp.get("bbox") {
        Some(value) => match BboxFilter::parse(value) {
            Some(f) => Some(norm_bbox([f.min_x, f.min_y, f.max_x, f.max_y])),
            None => return bad_request(format!("bbox must be four numbers, got {value}")),
        },
        None => None,
    };

    let cql2_json = match requested_filter(&kvp) {
        Ok(filter) => filter,
        Err(e) => return bad_request(e),
    };
    let query = FeatureQuery {
        bbox,
        datetime: kvp.get_or_empty("datetime").map(str::to_string),
        cql2_json,
        limit: None,
    };
    let features = match state.source.features(&caller, &id, &query).await {
        Ok(f) => f,
        Err(e) => return source_error(e),
    };
    let mut page = paginate_features(&features, offset, limit);
    let items_url = format!("{}/ogc/collections/{id}/items", state.base_url);
    let href = |offset| items_href(&items_url, limit, offset, &kvp);
    page.links = vec![link(
        href(offset),
        "self",
        GEOJSON_MEDIA_TYPE,
        "This page of features",
    )];
    let matched = page.number_matched.unwrap_or_default();
    let returned = page.number_returned.unwrap_or_default();
    if offset + returned < matched {
        page.links.push(link(
            href(offset + returned),
            "next",
            GEOJSON_MEDIA_TYPE,
            "Next page",
        ));
    }
    if offset > 0 {
        page.links.push(link(
            href(offset.saturating_sub(limit)),
            "prev",
            GEOJSON_MEDIA_TYPE,
            "Previous page",
        ));
    }
    page.links.push(link(
        format!("{}/ogc/collections/{id}", state.base_url),
        "collection",
        "application/json",
        "The collection these features belong to",
    ));
    json_response(GEOJSON_MEDIA_TYPE, &page)
}

pub async fn item(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path((id, feature_id)): Path<(String, String)>,
) -> Response {
    let found = match state.source.feature(&caller, &id, &feature_id).await {
        Ok(f) => f,
        Err(e) => return source_error(e),
    };
    let Some(mut feature) = found else {
        return not_found(format!("feature {feature_id} not found in collection {id}"));
    };
    feature.links = vec![
        link(
            format!("{}/ogc/collections/{id}/items/{feature_id}", state.base_url),
            "self",
            GEOJSON_MEDIA_TYPE,
            "This feature",
        ),
        link(
            format!("{}/ogc/collections/{id}", state.base_url),
            "collection",
            "application/json",
            "The collection this feature belongs to",
        ),
    ];
    json_response(GEOJSON_MEDIA_TYPE, &feature)
}

pub async fn openapi(State(state): State<AppState>) -> Response {
    json_response(OPENAPI_MEDIA_TYPE, &openapi_document(&state.base_url))
}

/// A vector tile of one collection on the WebMercatorQuad grid. Features are
/// filtered in CRS84 and encoded in the tile's own web mercator box.
pub async fn collection_tile(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Path((id, tile_matrix, tile_row, tile_col)): Path<(String, u32, u32, u32)>,
) -> Response {
    metrics_counter("fenestra_vector_tile_requests");
    let tile = match WmtsGetTileRequest::parse(
        &id,
        "default",
        WEB_MERCATOR_QUAD,
        &tile_matrix.to_string(),
        tile_row,
        tile_col,
        MVT_MEDIA_TYPE,
    ) {
        Ok(t) => t,
        Err(e) => return bad_request(e),
    };
    let (min_x, min_y, max_x, max_y) = tile.tile_bounds();
    let bbox = [min_x, min_y, max_x, max_y];
    let tile_area = norm_bbox(bbox_to_4326(bbox, Crs::WebMercator));
    let features = match state
        .source
        .features(&caller, &id, &within(tile_area))
        .await
    {
        Ok(f) => f,
        Err(e) => return source_error(e),
    };
    let layer = MvtLayer {
        name: id,
        extent: DEFAULT_EXTENT,
        features: features
            .iter()
            .map(|feature| project_feature(feature, Crs::WebMercator))
            .flat_map(|feature| mvt_features(&feature))
            .collect(),
    };
    (
        [("content-type", MVT_MEDIA_TYPE)],
        encode_tile(&[layer], bbox),
    )
        .into_response()
}

// ─── SLD conversion ──────────────────────────────────────────────────────────

/// Convert a posted SLD document into viewer symbology. `layer` and `style`
/// pick one of several in the document; without them the first of each is used.
pub async fn sld_symbology(Query(raw): Query<HashMap<String, String>>, body: String) -> Response {
    metrics_counter("fenestra_sld_symbology_requests");
    let kvp = Kvp::new(raw);

    let sld = match parse_sld(&body) {
        Ok(sld) => sld,
        Err(e) => return bad_request(e),
    };
    match sld_to_symbology(&sld, kvp.get("layer"), kvp.get("style")) {
        Ok(conversion) => Json(conversion).into_response(),
        Err(e) => bad_request(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wfs_timestamp_pads_the_fraction_to_whole_groups_of_three_digits() {
        let at = |nanosecond| wfs_timestamp(jiff::Timestamp::constant(1_764_590_400, nanosecond));
        assert_eq!(at(0), "2025-12-01T12:00:00+00:00");
        assert_eq!(at(120_000_000), "2025-12-01T12:00:00.120+00:00");
        assert_eq!(at(123_400_000), "2025-12-01T12:00:00.123400+00:00");
        assert_eq!(at(5), "2025-12-01T12:00:00.000000005+00:00");
    }
}
