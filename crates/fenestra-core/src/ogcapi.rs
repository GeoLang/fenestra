use serde::{Deserialize, Serialize};

/// GeoJSON geometry types supported by OGC API Features.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum Geometry {
    Point {
        coordinates: [f64; 2],
    },
    LineString {
        coordinates: Vec<[f64; 2]>,
    },
    Polygon {
        coordinates: Vec<Vec<[f64; 2]>>,
    },
    MultiPoint {
        coordinates: Vec<[f64; 2]>,
    },
    MultiLineString {
        coordinates: Vec<Vec<[f64; 2]>>,
    },
    MultiPolygon {
        coordinates: Vec<Vec<Vec<[f64; 2]>>>,
    },
    GeometryCollection {
        geometries: Vec<Geometry>,
    },
}

impl Geometry {
    /// The GeoJSON type name of this geometry.
    pub fn type_name(&self) -> &'static str {
        match self {
            Geometry::Point { .. } => "Point",
            Geometry::LineString { .. } => "LineString",
            Geometry::Polygon { .. } => "Polygon",
            Geometry::MultiPoint { .. } => "MultiPoint",
            Geometry::MultiLineString { .. } => "MultiLineString",
            Geometry::MultiPolygon { .. } => "MultiPolygon",
            Geometry::GeometryCollection { .. } => "GeometryCollection",
        }
    }

    /// Every coordinate in this geometry, in document order.
    pub fn coordinates(&self) -> Vec<[f64; 2]> {
        match self {
            Geometry::Point { coordinates } => vec![*coordinates],
            Geometry::LineString { coordinates } | Geometry::MultiPoint { coordinates } => {
                coordinates.clone()
            }
            Geometry::Polygon { coordinates } | Geometry::MultiLineString { coordinates } => {
                coordinates.concat()
            }
            Geometry::MultiPolygon { coordinates } => {
                coordinates.iter().flat_map(|part| part.concat()).collect()
            }
            Geometry::GeometryCollection { geometries } => {
                geometries.iter().flat_map(Geometry::coordinates).collect()
            }
        }
    }
}

/// A GeoJSON Feature.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Feature {
    #[serde(rename = "type")]
    pub feature_type: String,
    pub id: Option<String>,
    pub geometry: Option<Geometry>,
    pub properties: serde_json::Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
}

impl Feature {
    pub fn new(id: Option<String>, geometry: Geometry, properties: serde_json::Value) -> Self {
        Self {
            feature_type: "Feature".to_string(),
            id,
            geometry: Some(geometry),
            properties,
            links: Vec::new(),
        }
    }
}

/// A GeoJSON FeatureCollection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureCollection {
    #[serde(rename = "type")]
    pub collection_type: String,
    pub features: Vec<Feature>,
    #[serde(rename = "numberMatched", skip_serializing_if = "Option::is_none")]
    pub number_matched: Option<usize>,
    #[serde(rename = "numberReturned", skip_serializing_if = "Option::is_none")]
    pub number_returned: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
}

impl FeatureCollection {
    pub fn new(features: Vec<Feature>) -> Self {
        let count = features.len();
        Self {
            collection_type: "FeatureCollection".to_string(),
            features,
            number_matched: Some(count),
            number_returned: Some(count),
            links: Vec::new(),
        }
    }
}

/// OGC API Features collection metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionInfo {
    pub id: String,
    pub title: String,
    pub description: String,
    #[serde(rename = "itemType")]
    pub item_type: String,
    pub crs: Vec<String>,
    pub links: Vec<Link>,
}

/// HATEOAS link for OGC API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Link {
    pub href: String,
    pub rel: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// OGC API Features landing page response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandingPage {
    pub title: String,
    pub description: String,
    pub links: Vec<Link>,
}

impl LandingPage {
    pub fn new(title: &str, description: &str, base_url: &str) -> Self {
        Self {
            title: title.to_string(),
            description: description.to_string(),
            links: vec![
                Link {
                    href: format!("{base_url}/"),
                    rel: "self".to_string(),
                    media_type: Some("application/json".to_string()),
                    title: Some("This document".to_string()),
                },
                Link {
                    href: format!("{base_url}/conformance"),
                    rel: "conformance".to_string(),
                    media_type: Some("application/json".to_string()),
                    title: Some("Conformance classes".to_string()),
                },
                Link {
                    href: format!("{base_url}/collections"),
                    rel: "data".to_string(),
                    media_type: Some("application/json".to_string()),
                    title: Some("Feature collections".to_string()),
                },
                Link {
                    href: format!("{base_url}/api"),
                    rel: "service-desc".to_string(),
                    media_type: Some("application/vnd.oai.openapi+json;version=3.0".to_string()),
                    title: Some("OpenAPI definition".to_string()),
                },
            ],
        }
    }
}

/// OGC API conformance declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConformanceDeclaration {
    #[serde(rename = "conformsTo")]
    pub conforms_to: Vec<String>,
}

impl ConformanceDeclaration {
    pub fn ogc_api_features() -> Self {
        Self {
            conforms_to: vec![
                "http://www.opengis.net/spec/ogcapi-features-1/1.0/conf/core".to_string(),
                "http://www.opengis.net/spec/ogcapi-features-1/1.0/conf/geojson".to_string(),
                "http://www.opengis.net/spec/ogcapi-features-1/1.0/conf/oas30".to_string(),
                "http://www.opengis.net/spec/ogcapi-features-3/1.0/conf/queryables".to_string(),
                "http://www.opengis.net/spec/ogcapi-features-3/1.0/conf/filter".to_string(),
                "http://www.opengis.net/spec/ogcapi-features-3/1.0/conf/features-filter"
                    .to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Queryable {
    pub name: String,
    pub title: Option<String>,
    pub schema_type: &'static str,
    pub format: Option<&'static str>,
}

impl Queryable {
    pub fn of_properties(feature: &Feature) -> Vec<Self> {
        let schema_type = |value: &serde_json::Value| match value {
            serde_json::Value::String(_) => Some("string"),
            serde_json::Value::Bool(_) => Some("boolean"),
            serde_json::Value::Number(number) if number.is_f64() => Some("number"),
            serde_json::Value::Number(_) => Some("integer"),
            _ => None,
        };
        feature
            .properties
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| {
                Some(Self {
                    name: name.clone(),
                    title: None,
                    schema_type: schema_type(value)?,
                    format: None,
                })
            })
            .collect()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryablesDocument {
    #[serde(rename = "$schema")]
    schema: &'static str,
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "type")]
    schema_type: &'static str,
    title: String,
    properties: serde_json::Map<String, serde_json::Value>,
    #[serde(rename = "additionalProperties")]
    additional_properties: bool,
}

impl QueryablesDocument {
    pub fn new(id: String, title: String, geometry_type: &str, queryables: Vec<Queryable>) -> Self {
        let mut properties = serde_json::Map::new();
        for queryable in queryables {
            let mut property = serde_json::json!({"type": queryable.schema_type});
            if let Some(title) = queryable.title {
                property["title"] = title.into();
            }
            if let Some(format) = queryable.format {
                property["format"] = format.into();
            }
            properties.insert(queryable.name, property);
        }
        properties.insert(
            "geometry".to_string(),
            serde_json::json!({
                "format": geometry_format(geometry_type),
                "x-ogc-role": "primary-geometry",
            }),
        );
        Self {
            schema: "https://json-schema.org/draft/2020-12/schema",
            id,
            schema_type: "object",
            title,
            properties,
            additional_properties: true,
        }
    }
}

fn geometry_format(geometry_type: &str) -> &'static str {
    match geometry_type.replace('_', "").as_str() {
        "point" => "geometry-point",
        "multipoint" => "geometry-multipoint",
        "linestring" | "multilinestring" => "geometry-linestring-or-multilinestring",
        "polygon" | "multipolygon" => "geometry-polygon-or-multipolygon",
        "geometrycollection" => "geometry-geometrycollection",
        _ => "geometry-any",
    }
}

/// Bounding box query parameter for spatial filtering.
#[derive(Debug, Clone)]
pub struct BboxFilter {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl BboxFilter {
    /// Parse a bbox query parameter string "minx,miny,maxx,maxy".
    pub fn parse(bbox_str: &str) -> Option<Self> {
        let parts: Vec<f64> = bbox_str
            .split(',')
            .map(|s| {
                s.trim()
                    .parse()
                    .ok()
                    .filter(|value: &f64| value.is_finite())
            })
            .collect::<Option<_>>()?;
        let [min_x, min_y, max_x, max_y] = parts[..] else {
            return None;
        };
        Some(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }
}

/// Extent of these features as `[min_x, min_y, max_x, max_y]`, `None` when
/// none of them carries a geometry.
pub fn features_bbox(features: &[Feature]) -> Option<[f64; 4]> {
    let mut bbox = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut seen = false;
    for feature in features {
        let Some(geometry) = &feature.geometry else {
            continue;
        };
        for coordinate in geometry.coordinates() {
            seen = true;
            bbox[0] = bbox[0].min(coordinate[0]);
            bbox[1] = bbox[1].min(coordinate[1]);
            bbox[2] = bbox[2].max(coordinate[0]);
            bbox[3] = bbox[3].max(coordinate[1]);
        }
    }
    seen.then_some(bbox)
}

/// Paginate a feature list.
pub fn paginate_features(features: &[Feature], offset: usize, limit: usize) -> FeatureCollection {
    let total = features.len();
    let page: Vec<Feature> = features.iter().skip(offset).take(limit).cloned().collect();
    let returned = page.len();
    FeatureCollection {
        collection_type: "FeatureCollection".to_string(),
        features: page,
        number_matched: Some(total),
        number_returned: Some(returned),
        links: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_feature_serialization() {
        let feature = Feature::new(
            Some("1".to_string()),
            Geometry::Point {
                coordinates: [1.0, 2.0],
            },
            json!({"name": "test"}),
        );
        let json = serde_json::to_string(&feature).unwrap();
        assert!(json.contains("\"type\":\"Feature\""));
        assert!(json.contains("\"type\":\"Point\""));
        assert!(json.contains("[1.0,2.0]"));
    }

    #[test]
    fn test_feature_collection() {
        let features = vec![
            Feature::new(
                Some("1".to_string()),
                Geometry::Point {
                    coordinates: [0.0, 0.0],
                },
                json!({}),
            ),
            Feature::new(
                Some("2".to_string()),
                Geometry::Point {
                    coordinates: [1.0, 1.0],
                },
                json!({}),
            ),
        ];
        let fc = FeatureCollection::new(features);
        assert_eq!(fc.number_matched, Some(2));
        assert_eq!(fc.features.len(), 2);
    }

    #[test]
    fn test_landing_page() {
        let page = LandingPage::new("Test API", "A test", "http://localhost:8080");
        assert_eq!(page.links.len(), 4);
        assert!(page.links[0].href.ends_with('/'));
    }

    #[test]
    fn test_pagination() {
        let features: Vec<Feature> = (0..10)
            .map(|i| {
                Feature::new(
                    Some(i.to_string()),
                    Geometry::Point {
                        coordinates: [i as f64, 0.0],
                    },
                    json!({}),
                )
            })
            .collect();

        let page1 = paginate_features(&features, 0, 3);
        assert_eq!(page1.number_matched, Some(10));
        assert_eq!(page1.number_returned, Some(3));
        assert_eq!(page1.features[0].id, Some("0".to_string()));

        let page2 = paginate_features(&features, 3, 3);
        assert_eq!(page2.features[0].id, Some("3".to_string()));
    }

    #[test]
    fn test_geometry_polygon_deserialization() {
        let json_str = r#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,1],[0,0]]]}"#;
        let geom: Geometry = serde_json::from_str(json_str).unwrap();
        match geom {
            Geometry::Polygon { coordinates } => {
                assert_eq!(coordinates.len(), 1);
                assert_eq!(coordinates[0].len(), 5);
            }
            _ => panic!("expected Polygon"),
        }
    }
}
