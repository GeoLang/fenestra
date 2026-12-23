use super::{
    DEFAULT_POINT_SIZE, DEFAULT_STROKE_WIDTH, MITER_LIMIT, RenderLayer, UNSTYLED_POINT_SIZE,
    matching_rule_indices,
};
use crate::ogcapi::{Feature, Geometry};
use crate::sld::{Fill, Stroke, Symbolizer, TextSymbolizer, WellKnownName};
use tiny_skia::{Color, Path, PathBuilder, PathSegment, Point, StrokeDash, Transform};

pub(super) trait Canvas {
    fn fill(&mut self, path: &Path, color: Color);
    fn stroke(&mut self, path: &Path, color: Color, width: f32);
    fn draw_label(&mut self, feature: &Feature, label: &TextSymbolizer);
}

pub(super) struct MapTransform {
    width: u32,
    height: u32,
    scale_x: f64,
    scale_y: f64,
    offset_x: f64,
    offset_y: f64,
}

impl MapTransform {
    pub(super) fn new(width: u32, height: u32, bbox: &[f64; 4]) -> Self {
        let world_width = bbox[2] - bbox[0];
        let world_height = bbox[3] - bbox[1];
        Self {
            width,
            height,
            scale_x: width as f64 / world_width,
            scale_y: height as f64 / world_height,
            offset_x: bbox[0],
            offset_y: bbox[3],
        }
    }

    pub(super) fn pixel_position(&self, x: f64, y: f64) -> (f64, f64) {
        (
            (x - self.offset_x) * self.scale_x,
            (self.offset_y - y) * self.scale_y,
        )
    }

    pub(super) fn world_to_pixel(&self, x: f64, y: f64) -> (f32, f32) {
        let (px, py) = self.pixel_position(x, y);
        (px as f32, py as f32)
    }
}

pub(super) fn draw_layer(
    canvas: &mut impl Canvas,
    layer: &RenderLayer,
    transform: &MapTransform,
    denom: f64,
) {
    if layer.style.feature_type_styles.is_empty() {
        for geom in layer.features.iter().filter_map(|f| f.geometry.as_ref()) {
            draw_unstyled(canvas, geom, transform);
        }
        return;
    }

    for rules in &layer.style.feature_type_styles {
        for feature in &layer.features {
            let Some(geom) = &feature.geometry else {
                continue;
            };
            let symbolizers = matching_rule_indices(feature, rules, denom)
                .into_iter()
                .flat_map(|index| &rules[index].symbolizers);
            for symbolizer in symbolizers {
                draw_symbolizer(canvas, feature, geom, symbolizer, transform);
            }
        }
    }
}

fn draw_unstyled(canvas: &mut impl Canvas, geom: &Geometry, transform: &MapTransform) {
    let fill = Some(Color::from_rgba8(100, 149, 237, 128));
    let outline = |width| Outline {
        color: Color::BLACK,
        width,
        dash_lengths: Vec::new(),
        dash_offset: 0.0,
    };
    let point = MarkSymbol {
        shape: WellKnownName::Circle,
        size: UNSTYLED_POINT_SIZE,
        rotation_degrees: 0.0,
        fill,
        outline: None,
    };
    draw_points(canvas, geom, transform, &point);
    draw_lines(canvas, geom, transform, &outline(1.5));
    draw_polygons(canvas, geom, transform, fill, Some(&outline(1.0)));
}

fn draw_symbolizer(
    canvas: &mut impl Canvas,
    feature: &Feature,
    geom: &Geometry,
    symbolizer: &Symbolizer,
    transform: &MapTransform,
) {
    match symbolizer {
        Symbolizer::Point(ps) => {
            let mark = ps.graphic.mark.as_ref();
            let (fill, outline) = match mark {
                Some(mark) if mark.fill.is_some() || mark.stroke.is_some() => (
                    mark.fill.as_ref().map(fill_color),
                    mark.stroke.as_ref().map(outline),
                ),
                _ => (Some(Color::from_rgba8(255, 0, 0, 255)), None),
            };
            let symbol = MarkSymbol {
                shape: mark.map(|mark| mark.well_known_name).unwrap_or_default(),
                size: ps.graphic.size.unwrap_or(DEFAULT_POINT_SIZE) as f32,
                rotation_degrees: (ps.graphic.rotation.unwrap_or(0.0) % 360.0) as f32,
                fill,
                outline,
            };
            draw_points(canvas, geom, transform, &symbol);
        }
        Symbolizer::Line(ls) => draw_lines(canvas, geom, transform, &outline(&ls.stroke)),
        Symbolizer::Polygon(ps) => {
            let fill = ps.fill.as_ref().map(fill_color);
            let outline = ps.stroke.as_ref().map(outline);
            draw_polygons(canvas, geom, transform, fill, outline.as_ref());
        }
        Symbolizer::Text(label) => canvas.draw_label(feature, label),
    }
}

struct Outline {
    color: Color,
    width: f32,
    dash_lengths: Vec<f32>,
    dash_offset: f64,
}

fn draw_path(
    canvas: &mut impl Canvas,
    path: &Path,
    transform: &MapTransform,
    fill: Option<Color>,
    outline: Option<&Outline>,
) {
    if let Some(fill) = fill {
        canvas.fill(path, fill);
    }
    // tiny-skia draws a zero width stroke as a hairline
    let Some(outline) = outline.filter(|outline| outline.width > 0.0) else {
        return;
    };
    if outline.dash_lengths.is_empty() {
        canvas.stroke(path, outline.color, outline.width);
    } else if let Some(dashes) = visible_dashes(path, outline, transform) {
        canvas.stroke(&dashes, outline.color, outline.width);
    }
}

struct PixelBounds {
    min: [f64; 2],
    max: [f64; 2],
}

impl PixelBounds {
    fn contains(&self, point: &Point) -> bool {
        let [x, y] = [f64::from(point.x), f64::from(point.y)];
        (self.min[0]..=self.max[0]).contains(&x) && (self.min[1]..=self.max[1]).contains(&y)
    }

    fn fractions_inside(&self, start: Point, end: Point) -> Option<(f64, f64)> {
        let start = [f64::from(start.x), f64::from(start.y)];
        let end = [f64::from(end.x), f64::from(end.y)];
        let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
        for axis in 0..2 {
            let delta = end[axis] - start[axis];
            if delta == 0.0 {
                if start[axis] < self.min[axis] || start[axis] > self.max[axis] {
                    return None;
                }
                continue;
            }
            let at_min = (self.min[axis] - start[axis]) / delta;
            let at_max = (self.max[axis] - start[axis]) / delta;
            enter = enter.max(at_min.min(at_max));
            leave = leave.min(at_min.max(at_max));
        }
        (enter < leave).then_some((enter, leave))
    }
}

struct Contour {
    points: Vec<Point>,
    closed: bool,
}

fn flat_contours(path: &Path) -> Vec<Contour> {
    const LINES_PER_CURVE: u16 = 16;
    let mut contours: Vec<Contour> = Vec::new();
    for segment in path.segments() {
        if let PathSegment::MoveTo(point) = segment {
            contours.push(Contour {
                points: vec![point],
                closed: false,
            });
            continue;
        }
        let contour = contours
            .last_mut()
            .expect("tiny-skia starts every contour with a move");
        let start = contour.points[contour.points.len() - 1];
        match segment {
            PathSegment::LineTo(point) => contour.points.push(point),
            PathSegment::QuadTo(control, end) => {
                contour.points.extend((1..=LINES_PER_CURVE).map(|step| {
                    let t = f32::from(step) / f32::from(LINES_PER_CURVE);
                    let at = |start: f32, control: f32, end: f32| {
                        (1.0 - t) * (1.0 - t) * start + 2.0 * (1.0 - t) * t * control + t * t * end
                    };
                    Point::from_xy(at(start.x, control.x, end.x), at(start.y, control.y, end.y))
                }));
            }
            PathSegment::Close => {
                contour.closed = true;
                contour.points.push(contour.points[0]);
            }
            PathSegment::MoveTo(_) | PathSegment::CubicTo(..) => {
                unreachable!("symbol outlines are lines and circles")
            }
        }
    }
    contours
}

struct VisibleRun {
    points: Vec<Point>,
    start_distance: f64,
}

fn visible_runs(points: &[Point], bounds: &PixelBounds) -> Vec<VisibleRun> {
    let mut runs: Vec<VisibleRun> = Vec::new();
    let mut continues = false;
    let mut distance = 0.0;
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let delta_x = f64::from(end.x) - f64::from(start.x);
        let delta_y = f64::from(end.y) - f64::from(start.y);
        let length = delta_x.hypot(delta_y);
        if length == 0.0 {
            continue;
        }
        let Some((enter, leave)) = bounds.fractions_inside(start, end) else {
            continues = false;
            distance += length;
            continue;
        };
        let point_at = |fraction: f64| {
            Point::from_xy(
                (f64::from(start.x) + fraction * delta_x) as f32,
                (f64::from(start.y) + fraction * delta_y) as f32,
            )
        };
        if !continues || enter > 0.0 {
            runs.push(VisibleRun {
                points: vec![point_at(enter)],
                start_distance: distance + enter * length,
            });
        }
        if let Some(run) = runs.last_mut() {
            run.points.push(point_at(leave));
        }
        continues = leave == 1.0;
        distance += length;
    }
    runs
}

fn visible_dashes(path: &Path, outline: &Outline, transform: &MapTransform) -> Option<Path> {
    // tiny-skia returns no path past a million dashes, which a line far longer than the image reaches
    let margin = f64::from(outline.width * MITER_LIMIT);
    let bounds = PixelBounds {
        min: [-margin, -margin],
        max: [
            f64::from(transform.width) + margin,
            f64::from(transform.height) + margin,
        ],
    };
    let period: f64 = outline.dash_lengths.iter().copied().map(f64::from).sum();
    let mut dashes = PathBuilder::new();
    let mut add_dashes = |points: &[Point], closed: bool, start_distance: f64| {
        let mut builder = PathBuilder::new();
        builder.move_to(points[0].x, points[0].y);
        for point in &points[1..] {
            builder.line_to(point.x, point.y);
        }
        if closed {
            builder.close();
        }
        let offset = (outline.dash_offset + start_distance).rem_euclid(period) as f32;
        let dashed = StrokeDash::new(outline.dash_lengths.clone(), offset)
            .and_then(|dash| builder.finish()?.dash(&dash, 1.0));
        if let Some(dashed) = dashed {
            dashes.push_path(&dashed);
        }
    };
    for contour in flat_contours(path) {
        if contour.closed && contour.points.iter().all(|point| bounds.contains(point)) {
            add_dashes(&contour.points, true, 0.0);
            continue;
        }
        for run in visible_runs(&contour.points, &bounds) {
            add_dashes(&run.points, false, run.start_distance);
        }
    }
    dashes.finish()
}

fn add_line(builder: &mut PathBuilder, coordinates: &[[f64; 2]], transform: &MapTransform) {
    for (index, [x, y]) in coordinates.iter().enumerate() {
        let (px, py) = transform.world_to_pixel(*x, *y);
        if index == 0 {
            builder.move_to(px, py);
        } else {
            builder.line_to(px, py);
        }
    }
}

fn points(geom: &Geometry) -> Vec<[f64; 2]> {
    match geom {
        Geometry::Point { coordinates } => vec![*coordinates],
        Geometry::MultiPoint { coordinates } => coordinates.clone(),
        Geometry::GeometryCollection { geometries } => geometries.iter().flat_map(points).collect(),
        _ => Vec::new(),
    }
}

struct MarkSymbol {
    shape: WellKnownName,
    size: f32,
    rotation_degrees: f32,
    fill: Option<Color>,
    outline: Option<Outline>,
}

// geoserver draws these corners, one unit is the mark size and y is up
const SQUARE: &[[f32; 2]] = &[[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
const TRIANGLE: &[[f32; 2]] = &[[0.0, 0.25], [0.433, -0.5], [-0.433, -0.5]];
const STAR: &[[f32; 2]] = &[
    [-0.309, -0.5],
    [-0.25, -0.156],
    [-0.5, 0.088],
    [-0.154, 0.138],
    [0.0, 0.451],
    [0.154, 0.138],
    [0.5, 0.088],
    [0.25, -0.156],
    [0.309, -0.5],
    [0.0, -0.338],
];
const CROSS: &[[f32; 2]] = &[
    [0.5, 0.125],
    [0.125, 0.125],
    [0.125, 0.5],
    [-0.125, 0.5],
    [-0.125, 0.125],
    [-0.5, 0.125],
    [-0.5, -0.125],
    [-0.125, -0.125],
    [-0.125, -0.5],
    [0.125, -0.5],
    [0.125, -0.125],
    [0.5, -0.125],
];

fn mark_path(symbol: &MarkSymbol) -> Option<Path> {
    if symbol.size <= 0.0 {
        return None;
    }
    let (corners, shape_degrees) = match symbol.shape {
        WellKnownName::Circle => (None, 0.0),
        WellKnownName::Square => (Some(SQUARE), 0.0),
        WellKnownName::Triangle => (Some(TRIANGLE), 0.0),
        WellKnownName::Star => (Some(STAR), 0.0),
        WellKnownName::Cross => (Some(CROSS), 0.0),
        WellKnownName::X => (Some(CROSS), 45.0),
    };
    let mut builder = PathBuilder::new();
    match corners {
        None => builder.push_circle(0.0, 0.0, 0.5),
        Some(corners) => {
            builder.move_to(corners[0][0], corners[0][1]);
            for [x, y] in &corners[1..] {
                builder.line_to(*x, *y);
            }
            builder.close();
        }
    }
    let placement = Transform::from_rotate(symbol.rotation_degrees + shape_degrees)
        .pre_scale(symbol.size, -symbol.size);
    builder.finish()?.transform(placement)
}

fn draw_points(
    canvas: &mut impl Canvas,
    geom: &Geometry,
    transform: &MapTransform,
    symbol: &MarkSymbol,
) {
    let Some(mark) = mark_path(symbol) else {
        return;
    };
    for [x, y] in points(geom) {
        let (px, py) = transform.world_to_pixel(x, y);
        if let Some(path) = mark.clone().transform(Transform::from_translate(px, py)) {
            draw_path(
                canvas,
                &path,
                transform,
                symbol.fill,
                symbol.outline.as_ref(),
            );
        }
    }
}

fn lines(geom: &Geometry) -> Vec<&Vec<[f64; 2]>> {
    match geom {
        Geometry::LineString { coordinates } => vec![coordinates],
        Geometry::MultiLineString { coordinates } => coordinates.iter().collect(),
        Geometry::GeometryCollection { geometries } => geometries.iter().flat_map(lines).collect(),
        _ => Vec::new(),
    }
}

fn draw_lines(
    canvas: &mut impl Canvas,
    geom: &Geometry,
    transform: &MapTransform,
    outline: &Outline,
) {
    for line in lines(geom) {
        if line.len() < 2 {
            continue;
        }
        let mut builder = PathBuilder::new();
        add_line(&mut builder, line, transform);
        if let Some(path) = builder.finish() {
            draw_path(canvas, &path, transform, None, Some(outline));
        }
    }
}

fn polygons(geom: &Geometry) -> Vec<&Vec<Vec<[f64; 2]>>> {
    match geom {
        Geometry::Polygon { coordinates } => vec![coordinates],
        Geometry::MultiPolygon { coordinates } => coordinates.iter().collect(),
        Geometry::GeometryCollection { geometries } => {
            geometries.iter().flat_map(polygons).collect()
        }
        _ => Vec::new(),
    }
}

fn draw_polygons(
    canvas: &mut impl Canvas,
    geom: &Geometry,
    transform: &MapTransform,
    fill: Option<Color>,
    outline: Option<&Outline>,
) {
    for rings in polygons(geom) {
        if rings.first().is_none_or(|exterior| exterior.len() < 3) {
            continue;
        }
        let mut builder = PathBuilder::new();
        for ring in rings {
            add_line(&mut builder, ring, transform);
            builder.close();
        }
        if let Some(path) = builder.finish() {
            draw_path(canvas, &path, transform, fill, outline);
        }
    }
}

fn color_with_opacity(color: Option<&str>, opacity: Option<f64>, default: Color) -> Color {
    let mut color = color.map_or(default, parse_color);
    color.apply_opacity(opacity.unwrap_or(1.0) as f32);
    color
}

pub(super) fn fill_color(f: &Fill) -> Color {
    let default = Color::from_rgba8(200, 200, 200, 128);
    color_with_opacity(f.color.as_deref(), f.opacity, default)
}

fn outline(s: &Stroke) -> Outline {
    Outline {
        color: color_with_opacity(s.color.as_deref(), s.opacity, Color::BLACK),
        width: s.width.unwrap_or(DEFAULT_STROKE_WIDTH) as f32,
        dash_lengths: s.dash_array.as_deref().map_or(Vec::new(), dash_lengths),
        dash_offset: s.dash_offset.unwrap_or(0.0),
    }
}

fn dash_lengths(dash_array: &[f64]) -> Vec<f32> {
    // geoserver draws a solid line for dashes under a tenth of a pixel
    const MIN_MEAN_LENGTH: f64 = 0.1;
    let total: f64 = dash_array.iter().sum();
    if total < MIN_MEAN_LENGTH * dash_array.len() as f64 {
        return Vec::new();
    }
    let repeats = if dash_array.len() % 2 == 0 { 1 } else { 2 };
    dash_array
        .repeat(repeats)
        .into_iter()
        .map(|length| length as f32)
        .collect()
}

pub(super) fn parse_color(hex: &str) -> Color {
    let hex = hex.trim_start_matches('#');
    if hex.len() >= 6 {
        let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(0);
        let a = if hex.len() == 8 {
            u8::from_str_radix(&hex[6..8], 16).unwrap_or(255)
        } else {
            255
        };
        Color::from_rgba8(r, g, b, a)
    } else {
        Color::BLACK
    }
}
