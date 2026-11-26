use crate::ogcapi::{Feature, Geometry};
use jung_mvt::{MvtFeature, MvtGeometry, MvtPolygon, MvtValue};

fn mvt_polygon(rings: &[Vec<[f64; 2]>]) -> Option<MvtPolygon> {
    let (exterior, holes) = rings.split_first()?;
    Some(MvtPolygon {
        exterior: exterior.clone(),
        holes: holes.to_vec(),
    })
}

pub fn mvt_geometry(geometry: &Geometry) -> MvtGeometry {
    match geometry {
        Geometry::Point { coordinates } => MvtGeometry::Point(vec![*coordinates]),
        Geometry::MultiPoint { coordinates } => MvtGeometry::Point(coordinates.clone()),
        Geometry::LineString { coordinates } => MvtGeometry::LineString(vec![coordinates.clone()]),
        Geometry::MultiLineString { coordinates } => MvtGeometry::LineString(coordinates.clone()),
        Geometry::Polygon { coordinates } => {
            MvtGeometry::Polygon(mvt_polygon(coordinates).into_iter().collect())
        }
        Geometry::MultiPolygon { coordinates } => {
            MvtGeometry::Polygon(coordinates.iter().filter_map(|p| mvt_polygon(p)).collect())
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

pub fn mvt_feature(feature: &Feature) -> Option<MvtFeature> {
    let geometry = mvt_geometry(feature.geometry.as_ref()?);
    let properties = feature
        .properties
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), mvt_value(value)?)))
                .collect()
        })
        .unwrap_or_default();
    Some(MvtFeature {
        id: feature.id.as_ref().and_then(|id| id.parse().ok()),
        geometry,
        properties,
    })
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
        match mvt_geometry(&multi_polygon) {
            MvtGeometry::Polygon(polygons) => {
                let hole_counts: Vec<usize> = polygons.iter().map(|p| p.holes.len()).collect();
                assert_eq!(hole_counts, [1, 0]);
                assert_eq!(polygons[1].exterior[1], [3.0, 2.0]);
            }
            other => panic!("expected Polygon, got {other:?}"),
        }

        let multi_point = Geometry::MultiPoint {
            coordinates: vec![[0.0, 0.0], [1.0, 1.0]],
        };
        match mvt_geometry(&multi_point) {
            MvtGeometry::Point(points) => assert_eq!(points.len(), 2),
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
        let mvt = mvt_feature(&feature).expect("feature with a geometry");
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
        assert_eq!(mvt_feature(&uuid_id).unwrap().id, None);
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
        assert!(mvt_feature(&feature).is_none());
    }
}
