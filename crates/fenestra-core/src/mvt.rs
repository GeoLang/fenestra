use crate::ogcapi::{Feature, Geometry};
use jung_mvt::{MvtFeature, MvtGeometry, MvtPolygon, MvtValue};
use std::collections::BTreeMap;

fn mvt_polygon(rings: &[Vec<[f64; 2]>]) -> Option<MvtPolygon> {
    let (exterior, holes) = rings.split_first()?;
    Some(MvtPolygon {
        exterior: exterior.clone(),
        holes: holes.to_vec(),
    })
}

pub fn mvt_geometries(geometry: &Geometry) -> Vec<MvtGeometry> {
    match geometry {
        Geometry::Point { coordinates } => vec![MvtGeometry::Point(vec![*coordinates])],
        Geometry::MultiPoint { coordinates } => vec![MvtGeometry::Point(coordinates.clone())],
        Geometry::LineString { coordinates } => {
            vec![MvtGeometry::LineString(vec![coordinates.clone()])]
        }
        Geometry::MultiLineString { coordinates } => {
            vec![MvtGeometry::LineString(coordinates.clone())]
        }
        Geometry::Polygon { coordinates } => {
            vec![MvtGeometry::Polygon(
                mvt_polygon(coordinates).into_iter().collect(),
            )]
        }
        Geometry::MultiPolygon { coordinates } => {
            vec![MvtGeometry::Polygon(
                coordinates.iter().filter_map(|p| mvt_polygon(p)).collect(),
            )]
        }
        Geometry::GeometryCollection { geometries } => {
            geometries.iter().flat_map(mvt_geometries).collect()
        }
    }
}

pub fn mvt_value(value: &serde_json::Value) -> Option<MvtValue> {
    match value {
        serde_json::Value::String(s) => Some(MvtValue::String(s.clone())),
        serde_json::Value::Bool(b) => Some(MvtValue::Bool(*b)),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(MvtValue::Int)
            .or_else(|| n.as_f64().map(MvtValue::Double)),
        _ => None,
    }
}

pub fn mvt_features(feature: &Feature) -> Vec<MvtFeature> {
    let Some(geometry) = &feature.geometry else {
        return Vec::new();
    };
    let properties: BTreeMap<String, MvtValue> = feature
        .properties
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), mvt_value(value)?)))
                .collect()
        })
        .unwrap_or_default();
    mvt_geometries(geometry)
        .into_iter()
        .map(|geometry| MvtFeature {
            id: feature.id.as_ref().and_then(|id| id.parse().ok()),
            geometry,
            properties: properties.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geojson_multi_part_geometries_keep_every_part() {
        let multi_polygon = Geometry::MultiPolygon {
            coordinates: vec![
                vec![
                    vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]],
                    vec![[0.5, 0.2], [0.8, 0.2], [0.8, 0.5], [0.5, 0.2]],
                ],
                vec![vec![[2.0, 2.0], [3.0, 2.0], [3.0, 3.0], [2.0, 2.0]]],
            ],
        };
        match &mvt_geometries(&multi_polygon)[..] {
            [MvtGeometry::Polygon(polygons)] => {
                let hole_counts: Vec<usize> = polygons.iter().map(|p| p.holes.len()).collect();
                assert_eq!(hole_counts, [1, 0]);
                assert_eq!(polygons[1].exterior[1], [3.0, 2.0]);
            }
            other => panic!("expected Polygon, got {other:?}"),
        }

        let multi_point = Geometry::MultiPoint {
            coordinates: vec![[0.0, 0.0], [1.0, 1.0]],
        };
        match &mvt_geometries(&multi_point)[..] {
            [MvtGeometry::Point(points)] => assert_eq!(points.len(), 2),
            other => panic!("expected Point, got {other:?}"),
        }
    }

    #[test]
    fn geojson_feature_keeps_a_numeric_id_and_scalar_properties() {
        let feature = Feature::new(
            Some("42".to_string()),
            Geometry::Point {
                coordinates: [0.5, 0.5],
            },
            serde_json::json!({"name": "test", "lanes": 4, "tags": ["a"], "note": null}),
        );
        let mvt = mvt_features(&feature).remove(0);
        assert_eq!(mvt.id, Some(42));
        assert_eq!(
            mvt.properties.get("name"),
            Some(&MvtValue::String("test".to_string()))
        );
        assert_eq!(mvt.properties.get("lanes"), Some(&MvtValue::Int(4)));
        assert!(!mvt.properties.contains_key("tags"));
        assert!(!mvt.properties.contains_key("note"));

        let uuid_id = Feature::new(
            Some("0f8b7a3e-0000-0000-0000-000000000000".to_string()),
            Geometry::Point {
                coordinates: [0.5, 0.5],
            },
            serde_json::json!({}),
        );
        assert_eq!(mvt_features(&uuid_id)[0].id, None);
    }

    #[test]
    fn geojson_feature_without_a_geometry_is_dropped() {
        let feature = Feature {
            feature_type: "Feature".to_string(),
            id: None,
            geometry: None,
            properties: serde_json::json!({}),
            links: Vec::new(),
        };
        assert!(mvt_features(&feature).is_empty());
    }

    #[test]
    fn a_geometry_collection_becomes_one_feature_per_part() {
        let collection = Geometry::GeometryCollection {
            geometries: vec![
                Geometry::Point {
                    coordinates: [0.5, 0.5],
                },
                Geometry::LineString {
                    coordinates: vec![[0.0, 0.0], [1.0, 1.0]],
                },
            ],
        };
        let feature = Feature::new(
            Some("7".to_string()),
            collection,
            serde_json::json!({"name": "a"}),
        );
        let features = mvt_features(&feature);
        assert!(matches!(
            [&features[0].geometry, &features[1].geometry],
            [MvtGeometry::Point(_), MvtGeometry::LineString(_)]
        ));
        for part in &features {
            assert_eq!(part.id, Some(7));
            assert_eq!(
                part.properties.get("name"),
                Some(&MvtValue::String("a".to_string()))
            );
        }
        assert_eq!(features.len(), 2);
    }
}
