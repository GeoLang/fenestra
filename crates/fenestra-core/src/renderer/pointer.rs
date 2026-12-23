use super::symbols::MapTransform;
use super::{RenderLayer, matching_rule_indices, scale_denominator, symbol_overhang_pixels};
use crate::Error;
use crate::ogcapi::{Feature, Geometry};
use crate::sld::Style;
use crate::wms::WmsGetMapRequest;

const MINIMUM_POINTER_TOLERANCE_PIXELS: f64 = 5.0;

pub fn pointer_tolerance_pixels(style: &Style) -> f64 {
    symbol_overhang_pixels(style).max(MINIMUM_POINTER_TOLERANCE_PIXELS)
}

pub fn feature_indices_at_pixel(
    request: &WmsGetMapRequest,
    layer: &RenderLayer,
    [column, row]: [u32; 2],
) -> Result<Vec<usize>, Error> {
    let bbox = request.parse_bbox()?;
    let transform = MapTransform::new(request.width, request.height, &bbox);
    let denominator = scale_denominator(&bbox, request.width, &request.crs);
    let rule_lists = &layer.style.feature_type_styles;
    let is_drawn = |feature: &Feature| {
        rule_lists.is_empty()
            || rule_lists
                .iter()
                .any(|rules| !matching_rule_indices(feature, rules, denominator).is_empty())
    };
    let pointer = [f64::from(column) + 0.5, f64::from(row) + 0.5];
    let tolerance = pointer_tolerance_pixels(&layer.style);

    let mut hits: Vec<(usize, f64)> = layer
        .features
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, feature)| is_drawn(feature))
        .filter_map(|(index, feature)| {
            let distance = pixel_distance(feature.geometry.as_ref()?, &transform, pointer)?;
            (distance <= tolerance).then_some((index, distance))
        })
        .collect();
    hits.sort_by(|(_, left), (_, right)| left.total_cmp(right));
    Ok(hits.into_iter().map(|(index, _)| index).collect())
}

fn pixel_distance(geometry: &Geometry, transform: &MapTransform, pointer: [f64; 2]) -> Option<f64> {
    let offset = |[x, y]: [f64; 2]| {
        let (column, row) = transform.pixel_position(x, y);
        [column - pointer[0], row - pointer[1]]
    };
    let to_point = |point: &[f64; 2]| {
        let [x, y] = offset(*point);
        x.hypot(y)
    };
    let to_line = |line: &Vec<[f64; 2]>| {
        line.windows(2)
            .map(|ends| distance_from_origin(offset(ends[0]), offset(ends[1])))
            .reduce(f64::min)
    };
    let is_inside = |rings: &Vec<Vec<[f64; 2]>>| {
        let crossings = rings
            .iter()
            .flat_map(|ring| ring.windows(2))
            .filter(|ends| crosses_ray_from_origin(offset(ends[0]), offset(ends[1])))
            .count();
        crossings % 2 == 1
    };
    match geometry {
        Geometry::Point { coordinates } => Some(to_point(coordinates)),
        Geometry::MultiPoint { coordinates } => coordinates.iter().map(to_point).reduce(f64::min),
        Geometry::LineString { coordinates } => to_line(coordinates),
        Geometry::MultiLineString { coordinates } => {
            coordinates.iter().filter_map(to_line).reduce(f64::min)
        }
        Geometry::Polygon { coordinates } => is_inside(coordinates).then_some(0.0),
        Geometry::MultiPolygon { coordinates } => coordinates.iter().any(is_inside).then_some(0.0),
        Geometry::GeometryCollection { geometries } => geometries
            .iter()
            .filter_map(|part| pixel_distance(part, transform, pointer))
            .reduce(f64::min),
    }
}

fn distance_from_origin(start: [f64; 2], end: [f64; 2]) -> f64 {
    let [along_x, along_y] = [end[0] - start[0], end[1] - start[1]];
    let length_squared = along_x * along_x + along_y * along_y;
    if length_squared == 0.0 {
        return start[0].hypot(start[1]);
    }
    let fraction = -(start[0] * along_x + start[1] * along_y) / length_squared;
    let fraction = fraction.clamp(0.0, 1.0);
    (start[0] + fraction * along_x).hypot(start[1] + fraction * along_y)
}

fn crosses_ray_from_origin(start: [f64; 2], end: [f64; 2]) -> bool {
    if (start[1] > 0.0) == (end[1] > 0.0) {
        return false;
    }
    start[0] - start[1] * (end[0] - start[0]) / (end[1] - start[1]) > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_sld;
    use crate::wms::WHITE_BACKGROUND;
    use serde_json::json;

    fn hits(geometries: Vec<Geometry>, style: Style, pixel: [u32; 2]) -> Vec<usize> {
        let request = WmsGetMapRequest {
            layers: "layer".to_string(),
            styles: String::new(),
            crs: "EPSG:3857".to_string(),
            bbox: "0,0,1000,500".to_string(),
            width: 200,
            height: 100,
            format: "image/png".to_string(),
            background: WHITE_BACKGROUND,
        };
        let layer = RenderLayer {
            name: "layer".to_string(),
            features: geometries
                .into_iter()
                .enumerate()
                .map(|(index, geometry)| Feature::new(None, geometry, json!({"index": index})))
                .collect(),
            style,
        };
        feature_indices_at_pixel(&request, &layer, pixel).unwrap()
    }

    fn point(x: f64, y: f64) -> Geometry {
        Geometry::Point {
            coordinates: [x, y],
        }
    }

    fn square(min: f64, max: f64) -> Vec<[f64; 2]> {
        vec![[min, min], [max, min], [max, max], [min, max], [min, min]]
    }

    #[test]
    fn a_point_is_hit_up_to_five_pixels_away() {
        // one pixel is five units, so x 502.5 and y 247.5 are the centre of pixel 100, 50
        let at = |pixel| hits(vec![point(502.5, 247.5)], Style::default(), pixel);
        assert_eq!(at([100, 50]), [0]);
        assert_eq!(at([105, 50]), [0]);
        assert_eq!(at([100, 45]), [0]);
        assert!(at([106, 50]).is_empty());
        assert!(at([104, 54]).is_empty());
    }

    #[test]
    fn a_line_is_hit_beside_its_segments_and_not_past_its_ends() {
        let line = || Geometry::LineString {
            coordinates: vec![[202.5, 247.5], [602.5, 247.5]],
        };
        assert_eq!(hits(vec![line()], Style::default(), [80, 54]), [0]);
        assert!(hits(vec![line()], Style::default(), [80, 57]).is_empty());
        assert!(hits(vec![line()], Style::default(), [130, 50]).is_empty());
    }

    #[test]
    fn a_polygon_is_hit_inside_its_shell_and_outside_its_holes() {
        let ring_shaped = || Geometry::Polygon {
            coordinates: vec![square(100.0, 400.0), square(200.0, 300.0)],
        };
        assert_eq!(hits(vec![ring_shaped()], Style::default(), [30, 50]), [0]);
        assert!(hits(vec![ring_shaped()], Style::default(), [50, 50]).is_empty());
        assert!(hits(vec![ring_shaped()], Style::default(), [18, 50]).is_empty());
    }

    #[test]
    fn the_nearest_feature_is_first_and_the_last_drawn_wins_a_tie() {
        let parcel = || Geometry::Polygon {
            coordinates: vec![square(100.0, 400.0)],
        };
        let features = vec![point(252.5, 247.5), point(262.5, 247.5), parcel(), parcel()];
        assert_eq!(hits(features, Style::default(), [51, 50]), [3, 2, 1, 0]);
    }

    fn style(rule: &str) -> Style {
        let document = format!(
            "<StyledLayerDescriptor><NamedLayer><UserStyle><Rule>{rule}</Rule></UserStyle>\
             </NamedLayer></StyledLayerDescriptor>"
        );
        parse_sld(&document).unwrap().named_layers[0].styles[0].clone()
    }

    #[test]
    fn a_feature_no_rule_draws_is_not_hit() {
        let only_the_second = style(
            "<Filter><PropertyIsEqualTo><PropertyName>index</PropertyName><Literal>1</Literal>\
             </PropertyIsEqualTo></Filter><PointSymbolizer/>",
        );
        let features = vec![point(502.5, 247.5), point(502.5, 247.5)];
        assert_eq!(hits(features, only_the_second, [100, 50]), [1]);
    }

    #[test]
    fn a_large_symbol_is_hit_where_it_is_drawn() {
        let large =
            style("<PointSymbolizer><Graphic><Mark/><Size>40</Size></Graphic></PointSymbolizer>");
        assert_eq!(hits(vec![point(502.5, 247.5)], large, [118, 50]), [0]);
    }
}
