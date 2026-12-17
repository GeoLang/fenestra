//! Projection helpers and render-layer assembly.
//!
//! Ptolemy serves features in EPSG:4326. WMS/WMTS requests may use 4326 or
//! 3857, so features get reprojected to match the request bbox before the
//! core renderer maps world coordinates to pixels.

use fenestra_core::crs::{lonlat_to_web_mercator, web_mercator_to_lonlat};
use fenestra_core::renderer::RenderLayer;
use fenestra_core::{Error, Feature, Geometry, Style, StyledLayerDescriptor};

/// Supported coordinate reference systems.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Crs {
    Geographic,
    WebMercator,
}

pub struct RequestCrs {
    pub crs: Crs,
    pub latitude_first: bool,
}

impl RequestCrs {
    pub fn x_first(&self, [first, second, third, fourth]: [f64; 4]) -> [f64; 4] {
        if self.latitude_first {
            [second, first, fourth, third]
        } else {
            [first, second, third, fourth]
        }
    }
}

// ogc reads these forms in the axis order of the epsg database
const EPSG_AXIS_ORDER_PREFIXES: [&str; 4] = [
    "urn:ogc:def:crs:epsg:",
    "urn:x-ogc:def:crs:epsg:",
    "http://www.opengis.net/def/crs/epsg/",
    "https://www.opengis.net/def/crs/epsg/",
];

pub fn parse_crs(name: &str) -> Result<RequestCrs, Error> {
    let lowercase = name.to_ascii_lowercase();
    if lowercase == "crs:84" || lowercase.ends_with("crs84") {
        return Ok(RequestCrs {
            crs: Crs::Geographic,
            latitude_first: false,
        });
    }
    let epsg_axis_order = EPSG_AXIS_ORDER_PREFIXES
        .iter()
        .any(|prefix| lowercase.starts_with(prefix));
    let code = if epsg_axis_order {
        lowercase.rsplit([':', '/']).next()
    } else {
        lowercase
            .strip_prefix("epsg:")
            .or_else(|| lowercase.strip_prefix("esri:"))
    };
    match code {
        Some("4326") => Ok(RequestCrs {
            crs: Crs::Geographic,
            latitude_first: epsg_axis_order,
        }),
        Some("3857" | "900913" | "102100") => Ok(RequestCrs {
            crs: Crs::WebMercator,
            latitude_first: false,
        }),
        _ => Err(Error::UnsupportedCrs(name.to_string())),
    }
}

/// Convert a request bbox to EPSG:4326 for filtering 4326 features.
pub fn bbox_to_4326(bbox: [f64; 4], crs: Crs) -> [f64; 4] {
    match crs {
        Crs::Geographic => bbox,
        Crs::WebMercator => {
            let min = web_mercator_to_lonlat(bbox[0], bbox[1]);
            let max = web_mercator_to_lonlat(bbox[2], bbox[3]);
            [min[0], min[1], max[0], max[1]]
        }
    }
}

fn project_point(c: [f64; 2], crs: Crs) -> [f64; 2] {
    match crs {
        Crs::Geographic => c,
        Crs::WebMercator => lonlat_to_web_mercator(c[0], c[1]),
    }
}

fn project_geometry(geom: &Geometry, crs: Crs) -> Geometry {
    if crs == Crs::Geographic {
        return geom.clone();
    }
    let p = |c: &[f64; 2]| project_point(*c, crs);
    match geom {
        Geometry::Point { coordinates } => Geometry::Point {
            coordinates: p(coordinates),
        },
        Geometry::MultiPoint { coordinates } => Geometry::MultiPoint {
            coordinates: coordinates.iter().map(p).collect(),
        },
        Geometry::LineString { coordinates } => Geometry::LineString {
            coordinates: coordinates.iter().map(p).collect(),
        },
        Geometry::MultiLineString { coordinates } => Geometry::MultiLineString {
            coordinates: coordinates
                .iter()
                .map(|ls| ls.iter().map(p).collect())
                .collect(),
        },
        Geometry::Polygon { coordinates } => Geometry::Polygon {
            coordinates: coordinates
                .iter()
                .map(|ring| ring.iter().map(p).collect())
                .collect(),
        },
        Geometry::MultiPolygon { coordinates } => Geometry::MultiPolygon {
            coordinates: coordinates
                .iter()
                .map(|poly| {
                    poly.iter()
                        .map(|ring| ring.iter().map(p).collect())
                        .collect()
                })
                .collect(),
        },
    }
}

/// Reproject a feature's geometry into `crs`, keeping everything else.
pub fn project_feature(f: &Feature, crs: Crs) -> Feature {
    Feature {
        feature_type: f.feature_type.clone(),
        id: f.id.clone(),
        geometry: f.geometry.as_ref().map(|g| project_geometry(g, crs)),
        properties: f.properties.clone(),
        links: f.links.clone(),
    }
}

/// Build a render layer, reprojecting features into the request CRS.
pub fn build_layer(name: &str, features: &[Feature], crs: Crs, style: Style) -> RenderLayer {
    RenderLayer {
        name: name.to_string(),
        features: features.iter().map(|f| project_feature(f, crs)).collect(),
        style,
    }
}

/// Resolve a style for a layer from a parsed SLD, or an empty style (which the
/// renderer draws with sensible defaults).
pub fn resolve_style(sld: Option<&StyledLayerDescriptor>, layer: &str) -> Style {
    if let Some(sld) = sld {
        let named = sld
            .named_layers
            .iter()
            .find(|l| l.name == layer)
            .or_else(|| sld.named_layers.first());
        if let Some(style) = named.and_then(|l| l.styles.first()) {
            return style.clone();
        }
    }
    Style {
        name: None,
        rules: Vec::new(),
    }
}
