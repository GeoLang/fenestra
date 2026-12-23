//! Map renderer — server-side rasterization of geospatial features to PNG.
//!
//! Supports two rendering backends:
//! - **CPU (default)**: `tiny-skia` — pure-Rust software rasterizer, works headless
//! - **GPU (feature `vello`)**: `jung-vello` — Vello + wgpu GPU-accelerated path rendering
//!
//! The GPU backend is preferred when available (10-100x faster for complex scenes).
//! Falls back to CPU when no GPU is present or for headless CI/server environments.

use crate::crs::{EPSG_4326, METERS_PER_DEGREE};
use crate::ogcapi::{Feature, Geometry};
use crate::sld::{ComparisonOp, Filter, Rule, Stroke, Style, Symbolizer, TextSymbolizer};
use crate::wms::WmsGetMapRequest;
use std::sync::OnceLock;

mod pointer;
mod symbols;

pub use pointer::{feature_indices_at_pixel, pointer_tolerance_pixels};

/// Bundled Caladea (Apache-2.0) so GetMap labels do not need a system font.
const LABEL_FONT: &[u8] = include_bytes!("../fonts/Caladea-Regular.ttf");

fn label_font() -> &'static jung_core::text::FontFace {
    static FONT: OnceLock<jung_core::text::FontFace> = OnceLock::new();
    FONT.get_or_init(|| {
        jung_core::text::FontFace::from_bytes(LABEL_FONT.to_vec())
            .expect("bundled Caladea is a valid font")
    })
}

/// A map layer with features and styling.
pub struct RenderLayer {
    pub name: String,
    pub features: Vec<Feature>,
    pub style: Style,
}

/// Rendering backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// CPU-based rendering via tiny-skia (default, always available).
    Cpu,
    /// GPU-accelerated rendering via Vello/wgpu (requires `vello` feature + GPU).
    Gpu,
}

impl Default for Backend {
    fn default() -> Self {
        if cfg!(feature = "vello") {
            Self::Gpu
        } else {
            Self::Cpu
        }
    }
}

const UNSTYLED_POINT_SIZE: f32 = 6.0;
const DEFAULT_POINT_SIZE: f64 = 8.0;
const DEFAULT_STROKE_WIDTH: f64 = 1.0;
const MITER_LIMIT: f32 = 4.0;

pub fn symbol_overhang_pixels(style: &Style) -> f64 {
    if style.feature_type_styles.is_empty() {
        return f64::from(UNSTYLED_POINT_SIZE) / 2.0;
    }
    let stroke_width = |stroke: &Stroke| stroke.width.unwrap_or(DEFAULT_STROKE_WIDTH);
    style
        .rules()
        .flat_map(|rule| &rule.symbolizers)
        .map(|symbolizer| match symbolizer {
            Symbolizer::Point(point) => {
                let outline = point
                    .graphic
                    .mark
                    .as_ref()
                    .and_then(|mark| mark.stroke.as_ref());
                let size = point.graphic.size.unwrap_or(DEFAULT_POINT_SIZE);
                let miter_width = outline.map_or(0.0, stroke_width) * f64::from(MITER_LIMIT);
                (size * std::f64::consts::SQRT_2 + miter_width) / 2.0
            }
            Symbolizer::Line(line) => stroke_width(&line.stroke) / 2.0,
            Symbolizer::Polygon(polygon) => polygon.stroke.as_ref().map_or(0.0, stroke_width) / 2.0,
            Symbolizer::Text(_) => 0.0,
        })
        .fold(0.0, f64::max)
}

/// Render features to a PNG image for WMS GetMap using the default backend.
pub fn render_map(request: &WmsGetMapRequest, layers: &[RenderLayer]) -> Vec<u8> {
    render_map_with_backend(request, layers, Backend::default())
}

/// Render features to a PNG image using a specific backend.
pub fn render_map_with_backend(
    request: &WmsGetMapRequest,
    layers: &[RenderLayer],
    backend: Backend,
) -> Vec<u8> {
    match backend {
        Backend::Cpu => cpu::render(request, layers),
        Backend::Gpu => {
            #[cfg(feature = "vello")]
            {
                gpu::render(request, layers)
            }
            #[cfg(not(feature = "vello"))]
            {
                // Fall back to CPU if vello feature not enabled
                cpu::render(request, layers)
            }
        }
    }
}

fn scale_denominator(bbox: &[f64; 4], width: u32, crs: &str) -> f64 {
    let meters_per_unit = if crs == EPSG_4326 {
        METERS_PER_DEGREE
    } else {
        1.0
    };
    let map_width = (bbox[2] - bbox[0]).abs() * meters_per_unit;
    map_width / (width as f64 * 0.000_28)
}

fn rule_applies_at_scale(rule: &Rule, denom: f64) -> bool {
    rule.min_scale.is_none_or(|min| denom >= min) && rule.max_scale.is_none_or(|max| denom < max)
}

fn property_text(feature: &Feature, property: &str) -> Option<String> {
    match feature.properties.get(property)? {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

fn compare_literals(left: &str, op: ComparisonOp, right: &str) -> bool {
    let ord = match (left.parse::<f64>(), right.parse::<f64>()) {
        (Ok(l), Ok(r)) => l.partial_cmp(&r),
        _ => Some(left.cmp(right)),
    };
    match ord {
        Some(std::cmp::Ordering::Equal) => matches!(
            op,
            ComparisonOp::EqualTo
                | ComparisonOp::LessThanOrEqualTo
                | ComparisonOp::GreaterThanOrEqualTo
        ),
        Some(std::cmp::Ordering::Less) => matches!(
            op,
            ComparisonOp::NotEqualTo | ComparisonOp::LessThan | ComparisonOp::LessThanOrEqualTo
        ),
        Some(std::cmp::Ordering::Greater) => matches!(
            op,
            ComparisonOp::NotEqualTo
                | ComparisonOp::GreaterThan
                | ComparisonOp::GreaterThanOrEqualTo
        ),
        None => false,
    }
}

fn feature_matches_filter(feature: &Feature, filter: &Filter, already_matched: bool) -> bool {
    match filter {
        Filter::Else => !already_matched,
        Filter::Unsupported(_) => false,
        Filter::Comparison {
            property,
            op,
            value,
        } => property_text(feature, property).is_some_and(|got| compare_literals(&got, *op, value)),
        Filter::Between {
            property,
            lower,
            upper,
        } => property_text(feature, property).is_some_and(|got| {
            match (
                got.parse::<f64>(),
                lower.parse::<f64>(),
                upper.parse::<f64>(),
            ) {
                (Ok(v), Ok(lo), Ok(hi)) => v >= lo && v <= hi,
                _ => got.as_str() >= lower.as_str() && got.as_str() <= upper.as_str(),
            }
        }),
    }
}

fn matching_rule_indices(feature: &Feature, rules: &[Rule], denom: f64) -> Vec<usize> {
    let mut matched = Vec::new();
    for is_else in [false, true] {
        let already_matched = !matched.is_empty();
        let applies = |rule: &Rule| {
            matches!(rule.filter, Some(Filter::Else)) == is_else
                && rule_applies_at_scale(rule, denom)
                && rule
                    .filter
                    .as_ref()
                    .is_none_or(|filter| feature_matches_filter(feature, filter, already_matched))
        };
        matched.extend((0..rules.len()).filter(|index| applies(&rules[*index])));
    }
    matched
}

// ─── CPU Backend (tiny-skia) ─────────────────────────────────────────────────

mod cpu {
    use super::symbols::{Canvas, MapTransform, draw_layer, fill_color};
    use super::*;

    struct PixmapCanvas<'a> {
        pixmap: tiny_skia::Pixmap,
        transform: &'a MapTransform,
    }

    pub(super) fn render(request: &WmsGetMapRequest, layers: &[RenderLayer]) -> Vec<u8> {
        let width = request.width;
        let height = request.height;
        let bbox = request.parse_bbox().unwrap_or([-180.0, -90.0, 180.0, 90.0]);

        let mut pixmap = tiny_skia::Pixmap::new(width, height)
            .unwrap_or_else(|| tiny_skia::Pixmap::new(1, 1).unwrap());

        let [red, green, blue, alpha] = request.background;
        pixmap.fill(tiny_skia::Color::from_rgba8(red, green, blue, alpha));

        let transform = MapTransform::new(width, height, &bbox);
        let denom = scale_denominator(&bbox, width, &request.crs);

        let mut canvas = PixmapCanvas {
            pixmap,
            transform: &transform,
        };
        for layer in layers {
            draw_layer(&mut canvas, layer, &transform, denom);
        }
        let pixmap = canvas.pixmap;

        // png stores straight alpha and tiny-skia premultiplied
        let rgba: Vec<u8> = pixmap
            .pixels()
            .iter()
            .flat_map(|pixel| {
                let color = pixel.demultiply();
                [color.red(), color.green(), color.blue(), color.alpha()]
            })
            .collect();
        encode_png(pixmap.width(), pixmap.height(), &rgba)
    }

    fn solid_paint(color: tiny_skia::Color) -> tiny_skia::Paint<'static> {
        let mut paint = tiny_skia::Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color(color);
        paint
    }

    impl Canvas for PixmapCanvas<'_> {
        fn fill(&mut self, path: &tiny_skia::Path, color: tiny_skia::Color) {
            self.pixmap.fill_path(
                path,
                &solid_paint(color),
                tiny_skia::FillRule::EvenOdd,
                tiny_skia::Transform::identity(),
                None,
            );
        }

        fn stroke(&mut self, path: &tiny_skia::Path, color: tiny_skia::Color, width: f32) {
            let stroke = tiny_skia::Stroke {
                width,
                miter_limit: MITER_LIMIT,
                line_cap: tiny_skia::LineCap::Butt,
                line_join: tiny_skia::LineJoin::Miter,
                dash: None,
            };
            self.pixmap.stroke_path(
                path,
                &solid_paint(color),
                &stroke,
                tiny_skia::Transform::identity(),
                None,
            );
        }

        fn draw_label(&mut self, feature: &Feature, ts: &TextSymbolizer) {
            let Some(text) = property_text(feature, &ts.label_property) else {
                return;
            };
            if text.is_empty() {
                return;
            }
            let Some((wx, wy)) = feature.geometry.as_ref().and_then(label_anchor) else {
                return;
            };
            let size = ts.font_size.unwrap_or(10.0) as f32;
            if size <= 0.0 {
                return;
            }
            let color = ts
                .fill
                .as_ref()
                .map(fill_color)
                .unwrap_or(tiny_skia::Color::BLACK);
            let (px, py) = self.transform.world_to_pixel(wx, wy);
            blit_label(&mut self.pixmap, &text, px, py, size, color);
        }
    }

    fn label_anchor(geom: &Geometry) -> Option<(f64, f64)> {
        match geom {
            Geometry::Point { coordinates } => Some((coordinates[0], coordinates[1])),
            Geometry::MultiPoint { coordinates } => coordinates.first().map(|c| (c[0], c[1])),
            Geometry::LineString { coordinates } => mean_coord(coordinates),
            Geometry::MultiLineString { coordinates } => {
                coordinates.first().and_then(|line| mean_coord(line))
            }
            Geometry::Polygon { coordinates } => {
                coordinates.first().and_then(|ring| mean_coord(ring))
            }
            Geometry::MultiPolygon { coordinates } => coordinates
                .first()
                .and_then(|poly| poly.first().and_then(|ring| mean_coord(ring))),
            Geometry::GeometryCollection { geometries } => geometries.iter().find_map(label_anchor),
        }
    }

    fn mean_coord(coords: &[[f64; 2]]) -> Option<(f64, f64)> {
        let n = coords.len();
        if n == 0 {
            return None;
        }
        let end = if n >= 2 && coords[0] == coords[n - 1] {
            n - 1
        } else {
            n
        };
        if end == 0 {
            return None;
        }
        let sx: f64 = coords[..end].iter().map(|c| c[0]).sum();
        let sy: f64 = coords[..end].iter().map(|c| c[1]).sum();
        Some((sx / end as f64, sy / end as f64))
    }

    fn blit_label(
        pixmap: &mut tiny_skia::Pixmap,
        text: &str,
        px: f32,
        py: f32,
        size: f32,
        color: tiny_skia::Color,
    ) {
        let font = super::label_font();
        let advances: Vec<f32> = text
            .chars()
            .map(|ch| {
                font.measure_text(ch.encode_utf8(&mut [0; 4]), f64::from(size))
                    .width as f32
            })
            .collect();
        let width: f32 = advances.iter().sum();
        let mut pen_x = px - width / 2.0;
        let baseline = py + size * 0.35;
        for (ch, advance) in text.chars().zip(advances) {
            if let Some(glyph) = font.rasterize_glyph(ch, f64::from(size)) {
                let origin_x = (pen_x + glyph.bearing_x as f32).round() as i32;
                let origin_y = (baseline - glyph.bearing_y as f32).round() as i32;
                for row in 0..glyph.height {
                    for col in 0..glyph.width {
                        let coverage = glyph.coverage[(row * glyph.width + col) as usize];
                        blend_coverage(
                            pixmap,
                            origin_x + col as i32,
                            origin_y + row as i32,
                            color,
                            coverage,
                        );
                    }
                }
            }
            pen_x += advance;
        }
    }

    fn blend_coverage(
        pixmap: &mut tiny_skia::Pixmap,
        x: i32,
        y: i32,
        color: tiny_skia::Color,
        coverage: u8,
    ) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as u32, y as u32);
        if x >= pixmap.width() || y >= pixmap.height() {
            return;
        }
        let src = color.to_color_u8();
        let src_a = (u16::from(src.alpha()) * u16::from(coverage) / 255) as u8;
        if src_a == 0 {
            return;
        }
        let i = (y * pixmap.width() + x) as usize;
        let pixels = pixmap.pixels_mut();
        let dst = pixels[i];
        let inv = 255 - u16::from(src_a);
        let pr = u16::from(src.red()) * u16::from(src_a) / 255;
        let pg = u16::from(src.green()) * u16::from(src_a) / 255;
        let pb = u16::from(src.blue()) * u16::from(src_a) / 255;
        let out_a = (u16::from(src_a) + u16::from(dst.alpha()) * inv / 255) as u8;
        let out_r = ((pr + u16::from(dst.red()) * inv / 255) as u8).min(out_a);
        let out_g = ((pg + u16::from(dst.green()) * inv / 255) as u8).min(out_a);
        let out_b = ((pb + u16::from(dst.blue()) * inv / 255) as u8).min(out_a);
        if let Some(pixel) = tiny_skia::PremultipliedColorU8::from_rgba(out_r, out_g, out_b, out_a)
        {
            pixels[i] = pixel;
        }
    }

    pub(super) fn encode_png(width: u32, height: u32, rgba_data: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("PNG header");
            writer.write_image_data(rgba_data).expect("PNG data");
        }
        buf
    }
}

// ─── GPU Backend (Vello via jung-vello) ──────────────────────────────────────

#[cfg(feature = "vello")]
mod gpu {
    use super::symbols::{Canvas, MapTransform, draw_layer, fill_color};
    use super::*;
    use std::collections::HashMap;

    pub(super) fn render(request: &WmsGetMapRequest, layers: &[RenderLayer]) -> Vec<u8> {
        match try_render_gpu(request, layers) {
            Ok(png) => png,
            Err(_) => super::cpu::render(request, layers),
        }
    }

    pub(super) fn try_render_gpu(
        request: &WmsGetMapRequest,
        layers: &[RenderLayer],
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        use jung_core::renderer::BBox;
        use jung_vello::SceneBuilder;
        use vello::wgpu;

        let bbox_arr = request.parse_bbox().unwrap_or([-180.0, -90.0, 180.0, 90.0]);
        let bbox = BBox {
            min_x: bbox_arr[0],
            min_y: bbox_arr[1],
            max_x: bbox_arr[2],
            max_y: bbox_arr[3],
        };
        let scale_denom = scale_denominator(&bbox_arr, request.width, &request.crs);

        let builder = SceneBuilder::new(request.width, request.height, bbox)
            .with_font(LABEL_FONT.to_vec())
            .expect("bundled Caladea is a valid font");
        let transform = MapTransform::new(request.width, request.height, &bbox_arr);
        let mut canvas = SceneCanvas {
            scene: vello::Scene::new(),
            label_builder: builder,
        };
        for layer in layers {
            draw_layer(&mut canvas, layer, &transform, scale_denom);
        }
        let scene = canvas.scene;

        let [red, green, blue, alpha] = request.background;
        let params = vello::RenderParams {
            base_color: vello::peniko::Color::from_rgba8(red, green, blue, alpha),
            width: request.width,
            height: request.height,
            antialiasing_method: vello::AaConfig::Msaa16,
        };

        let (device, queue) = pollster::block_on(async {
            let instance = wgpu::Instance::default();
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions::default())
                .await
                .map_err(|e| format!("adapter error: {e}"))?;
            adapter
                .request_device(&wgpu::DeviceDescriptor::default())
                .await
                .map_err(|e| format!("device error: {e}"))
        })?;

        let mut renderer = vello::Renderer::new(
            &device,
            vello::RendererOptions {
                use_cpu: false,
                antialiasing_support: vello::AaSupport::all(),
                num_init_threads: None,
                pipeline_cache: None,
            },
        )
        .map_err(|e| format!("vello renderer error: {e}"))?;

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wms_render"),
            size: wgpu::Extent3d {
                width: request.width,
                height: request.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        renderer
            .render_to_texture(&device, &queue, &scene, &view, &params)
            .map_err(|e| format!("render error: {e}"))?;

        let bytes_per_pixel_row = 4 * request.width;
        // wgpu starts every row of a texture to buffer copy on a 256 byte boundary
        let bytes_per_buffer_row = bytes_per_pixel_row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer_size = (bytes_per_buffer_row * request.height) as u64;
        let output_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("wms_output"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &output_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_buffer_row),
                    rows_per_image: Some(request.height),
                },
            },
            wgpu::Extent3d {
                width: request.width,
                height: request.height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));

        let buffer_slice = output_buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .unwrap();
        rx.recv()??;

        let data = buffer_slice.get_mapped_range();
        let pixels: Vec<u8> = data
            .chunks_exact(bytes_per_buffer_row as usize)
            .flat_map(|row| &row[..bytes_per_pixel_row as usize])
            .copied()
            .collect();
        drop(data);
        output_buffer.unmap();

        Ok(super::cpu::encode_png(
            request.width,
            request.height,
            &pixels,
        ))
    }

    struct SceneCanvas {
        scene: vello::Scene,
        label_builder: jung_vello::SceneBuilder,
    }

    impl Canvas for SceneCanvas {
        fn fill(&mut self, path: &tiny_skia::Path, color: tiny_skia::Color) {
            self.scene.fill(
                vello::peniko::Fill::EvenOdd,
                vello::kurbo::Affine::IDENTITY,
                vello_color(color),
                None,
                &vello_path(path),
            );
        }

        fn stroke(&mut self, path: &tiny_skia::Path, color: tiny_skia::Color, width: f32) {
            let stroke = vello::kurbo::Stroke::new(f64::from(width))
                .with_caps(vello::kurbo::Cap::Butt)
                .with_join(vello::kurbo::Join::Miter)
                .with_miter_limit(f64::from(MITER_LIMIT));
            self.scene.stroke(
                &stroke,
                vello::kurbo::Affine::IDENTITY,
                vello_color(color),
                None,
                &vello_path(path),
            );
        }

        fn draw_label(&mut self, feature: &Feature, label: &TextSymbolizer) {
            use jung_style::StyleValue;

            let color = label
                .fill
                .as_ref()
                .map_or(tiny_skia::Color::BLACK, fill_color)
                .to_color_u8();
            let layer = jung_style::Layer {
                // jung-vello draws a black dot or line under the label when the layer has no fill
                fill_color: Some(StyleValue::Literal(jung_style::Color::rgba(0, 0, 0, 0))),
                text_field: Some(StyleValue::Literal(format!("{{{}}}", label.label_property))),
                font_size: Some(StyleValue::Literal(label.font_size.unwrap_or(10.0) as f32)),
                font_family: label.font_family.clone(),
                text_color: Some(StyleValue::Literal(jung_style::Color::rgba(
                    color.red(),
                    color.green(),
                    color.blue(),
                    color.alpha(),
                ))),
                ..Default::default()
            };
            let part = self
                .label_builder
                .build_layer(&layer, &convert_features([feature]));
            self.scene.append(&part, None);
        }
    }

    fn vello_color(color: tiny_skia::Color) -> vello::peniko::Color {
        vello::peniko::Color::new([color.red(), color.green(), color.blue(), color.alpha()])
    }

    fn vello_path(path: &tiny_skia::Path) -> vello::kurbo::BezPath {
        use tiny_skia::PathSegment;
        use vello::kurbo::{PathEl, Point};

        let point = |point: tiny_skia::Point| Point::new(f64::from(point.x), f64::from(point.y));
        path.segments()
            .map(|segment| match segment {
                PathSegment::MoveTo(end) => PathEl::MoveTo(point(end)),
                PathSegment::LineTo(end) => PathEl::LineTo(point(end)),
                PathSegment::QuadTo(control, end) => PathEl::QuadTo(point(control), point(end)),
                PathSegment::CubicTo(first, second, end) => {
                    PathEl::CurveTo(point(first), point(second), point(end))
                }
                PathSegment::Close => PathEl::ClosePath,
            })
            .collect()
    }

    /// Convert fenestra OGC features to jung-core geometry features.
    fn convert_features<'a>(
        features: impl IntoIterator<Item = &'a Feature>,
    ) -> Vec<jung_core::geometry::Feature> {
        features
            .into_iter()
            .flat_map(|f| {
                let properties = convert_properties(&f.properties);
                f.geometry
                    .iter()
                    .flat_map(jung_geometries)
                    .map(|geometry| jung_core::geometry::Feature {
                        geometry,
                        properties: properties.clone(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn jung_points(coordinates: &[[f64; 2]]) -> Vec<jung_core::geometry::Point> {
        coordinates
            .iter()
            .map(|[x, y]| jung_core::geometry::Point { x: *x, y: *y })
            .collect()
    }

    fn jung_polygon(rings: &[Vec<[f64; 2]>]) -> Option<jung_core::geometry::PolygonGeom> {
        let (exterior, holes) = rings.split_first()?;
        Some(jung_core::geometry::PolygonGeom {
            exterior: jung_points(exterior),
            holes: holes.iter().map(|ring| jung_points(ring)).collect(),
        })
    }

    fn jung_geometries(geom: &Geometry) -> Vec<jung_core::geometry::Geometry> {
        use jung_core::geometry::Geometry as JungGeom;

        match geom {
            Geometry::Point { coordinates } => {
                vec![JungGeom::MultiPoint(jung_points(&[*coordinates]))]
            }
            Geometry::MultiPoint { coordinates } => {
                vec![JungGeom::MultiPoint(jung_points(coordinates))]
            }
            Geometry::LineString { coordinates } => {
                vec![JungGeom::LineString(jung_points(coordinates))]
            }
            Geometry::MultiLineString { coordinates } => {
                let lines = coordinates.iter().map(|line| jung_points(line));
                vec![JungGeom::MultiLineString(lines.collect())]
            }
            Geometry::Polygon { coordinates } => {
                let polygon = jung_polygon(coordinates);
                vec![JungGeom::MultiPolygon(polygon.into_iter().collect())]
            }
            Geometry::MultiPolygon { coordinates } => {
                let polygons = coordinates.iter().filter_map(|rings| jung_polygon(rings));
                vec![JungGeom::MultiPolygon(polygons.collect())]
            }
            Geometry::GeometryCollection { geometries } => {
                geometries.iter().flat_map(jung_geometries).collect()
            }
        }
    }

    /// Convert serde_json::Value properties to jung PropertyValue map.
    fn convert_properties(value: &serde_json::Value) -> HashMap<String, jung_style::PropertyValue> {
        use jung_style::PropertyValue;

        let mut map = HashMap::new();
        if let Some(obj) = value.as_object() {
            for (k, v) in obj {
                let pv = match v {
                    serde_json::Value::String(s) => PropertyValue::String(s.clone()),
                    serde_json::Value::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            PropertyValue::Integer(i)
                        } else {
                            PropertyValue::Number(n.as_f64().unwrap_or(0.0))
                        }
                    }
                    serde_json::Value::Bool(b) => PropertyValue::Boolean(*b),
                    _ => PropertyValue::Null,
                };
                map.insert(k.clone(), pv);
            }
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crs::EPSG_3857;
    use crate::sld::Fill;
    use crate::wms::{TRANSPARENT_BACKGROUND, WHITE_BACKGROUND};

    #[test]
    fn test_render_empty_map() {
        let request = WmsGetMapRequest {
            layers: "test".to_string(),
            styles: "".to_string(),
            crs: "EPSG:4326".to_string(),
            bbox: "-180,-90,180,90".to_string(),
            width: 256,
            height: 256,
            format: "image/png".to_string(),
            background: WHITE_BACKGROUND,
        };
        let png = render_map(&request, &[]);
        assert!(!png.is_empty());
        assert_eq!(&png[0..4], &[137, 80, 78, 71]); // PNG magic
    }

    #[test]
    fn test_render_with_points() {
        let request = WmsGetMapRequest {
            layers: "points".to_string(),
            styles: "".to_string(),
            crs: "EPSG:4326".to_string(),
            bbox: "0,0,10,10".to_string(),
            width: 256,
            height: 256,
            format: "image/png".to_string(),
            background: WHITE_BACKGROUND,
        };
        let layer = RenderLayer {
            name: "points".to_string(),
            features: vec![Feature::new(
                Some("1".to_string()),
                Geometry::Point {
                    coordinates: [5.0, 5.0],
                },
                serde_json::json!({}),
            )],
            style: Style::default(),
        };
        let png = render_map(&request, &[layer]);
        assert!(png.len() > 100);
    }

    #[test]
    fn test_parse_color() {
        let c = symbols::parse_color("#ff0000");
        assert_eq!(c, tiny_skia::Color::from_rgba8(255, 0, 0, 255));
        let c2 = symbols::parse_color("#00ff0080");
        assert_eq!(c2, tiny_skia::Color::from_rgba8(0, 255, 0, 128));
    }

    #[test]
    fn test_backend_selection() {
        // Without vello feature, GPU should still work (falls back to CPU)
        let request = WmsGetMapRequest {
            layers: "test".to_string(),
            styles: "".to_string(),
            crs: "EPSG:4326".to_string(),
            bbox: "-180,-90,180,90".to_string(),
            width: 64,
            height: 64,
            format: "image/png".to_string(),
            background: WHITE_BACKGROUND,
        };
        let png = render_map_with_backend(&request, &[], Backend::Gpu);
        assert!(!png.is_empty());
    }

    fn typed_feature(id: &str, r#type: &str, geom: Geometry) -> Feature {
        Feature::new(
            Some(id.to_string()),
            geom,
            serde_json::json!({"type": r#type}),
        )
    }

    fn square(minx: f64, miny: f64, maxx: f64, maxy: f64) -> Geometry {
        Geometry::Polygon {
            coordinates: vec![vec![
                [minx, miny],
                [maxx, miny],
                [maxx, maxy],
                [minx, maxy],
                [minx, miny],
            ]],
        }
    }

    fn eq_type(value: &str) -> Filter {
        Filter::Comparison {
            property: "type".into(),
            op: ComparisonOp::EqualTo,
            value: value.into(),
        }
    }

    fn fill_rule(filter: Option<Filter>, color: &str, min_scale: Option<f64>) -> Rule {
        Rule {
            name: None,
            filter,
            min_scale,
            max_scale: None,
            symbolizers: vec![Symbolizer::Polygon(crate::sld::PolygonSymbolizer {
                fill: Some(Fill {
                    color: Some(color.into()),
                    opacity: None,
                }),
                stroke: Some(Stroke {
                    color: Some(color.into()),
                    width: Some(0.0),
                    opacity: None,
                    dash_array: None,
                    dash_offset: None,
                }),
            })],
        }
    }

    fn map_request(bbox: &str, width: u32, height: u32) -> WmsGetMapRequest {
        WmsGetMapRequest {
            layers: "test".to_string(),
            styles: "".to_string(),
            crs: "EPSG:4326".to_string(),
            bbox: bbox.to_string(),
            width,
            height,
            format: "image/png".to_string(),
            background: WHITE_BACKGROUND,
        }
    }

    fn rgba_at(png: &[u8], x: u32, y: u32) -> [u8; 4] {
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        let i = (y * info.width + x) as usize * 4;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    #[test]
    fn equal_to_filter_matches_property() {
        let a = typed_feature("1", "A", square(0.0, 0.0, 1.0, 1.0));
        let b = typed_feature("2", "B", square(1.0, 0.0, 2.0, 1.0));
        let filter_a = eq_type("A");
        let filter_b = eq_type("B");
        assert!(feature_matches_filter(&a, &filter_a, false));
        assert!(!feature_matches_filter(&a, &filter_b, false));
        assert!(feature_matches_filter(&b, &filter_b, false));
        assert!(!feature_matches_filter(&b, &filter_a, false));
    }

    #[test]
    fn else_filter_only_when_unmatched() {
        let a = typed_feature("1", "A", square(0.0, 0.0, 1.0, 1.0));
        assert!(feature_matches_filter(&a, &Filter::Else, false));
        assert!(!feature_matches_filter(&a, &Filter::Else, true));
    }

    #[test]
    fn unsupported_filter_matches_nothing() {
        let a = typed_feature("1", "A", square(0.0, 0.0, 1.0, 1.0));
        assert!(!feature_matches_filter(
            &a,
            &Filter::Unsupported("PropertyIsLike".into()),
            false
        ));
    }

    #[test]
    fn between_filter_is_inclusive() {
        let feature = Feature::new(
            Some("1".into()),
            square(0.0, 0.0, 1.0, 1.0),
            serde_json::json!({"pop": 500}),
        );
        let filter = Filter::Between {
            property: "pop".into(),
            lower: "0".into(),
            upper: "999".into(),
        };
        assert!(feature_matches_filter(&feature, &filter, false));
        let high = Feature::new(
            Some("2".into()),
            square(0.0, 0.0, 1.0, 1.0),
            serde_json::json!({"pop": 1000}),
        );
        assert!(!feature_matches_filter(&high, &filter, false));
    }

    #[test]
    fn equal_to_rules_claim_their_features() {
        let a = typed_feature("1", "A", square(0.0, 0.0, 1.0, 1.0));
        let b = typed_feature("2", "B", square(1.0, 0.0, 2.0, 1.0));
        let rules = vec![
            fill_rule(Some(eq_type("A")), "#FF0000", None),
            fill_rule(Some(eq_type("B")), "#0000FF", None),
        ];
        assert_eq!(matching_rule_indices(&a, &rules, 1.0), [0]);
        assert_eq!(matching_rule_indices(&b, &rules, 1.0), [1]);
    }

    #[test]
    fn else_rule_catches_unmatched_features() {
        let a = typed_feature("1", "A", square(0.0, 0.0, 1.0, 1.0));
        let b = typed_feature("2", "B", square(1.0, 0.0, 2.0, 1.0));
        let rules = vec![
            fill_rule(Some(eq_type("A")), "#FF0000", None),
            fill_rule(Some(Filter::Else), "#00FF00", None),
        ];
        assert_eq!(matching_rule_indices(&a, &rules, 1.0), [0]);
        assert_eq!(matching_rule_indices(&b, &rules, 1.0), [1]);
    }

    #[test]
    fn min_scale_skips_rule() {
        let a = typed_feature("1", "A", square(0.0, 0.0, 1.0, 1.0));
        let rules = vec![fill_rule(Some(eq_type("A")), "#FF0000", Some(10_000.0))];
        assert!(matching_rule_indices(&a, &rules, 139.0).is_empty());
        assert_eq!(matching_rule_indices(&a, &rules, 10_000.0), [0]);
        assert!(matching_rule_indices(&a, &rules, 9_999.0).is_empty());
    }

    #[test]
    fn max_scale_is_exclusive() {
        let a = typed_feature("1", "A", square(0.0, 0.0, 1.0, 1.0));
        let mut rule = fill_rule(Some(eq_type("A")), "#FF0000", None);
        rule.max_scale = Some(500.0);
        let rules = vec![rule];
        assert_eq!(matching_rule_indices(&a, &rules, 499.0), [0]);
        assert!(matching_rule_indices(&a, &rules, 500.0).is_empty());
    }

    #[test]
    fn scale_denominator_uses_ogc_pixel_size() {
        let denom = scale_denominator(&[0.0, 0.0, 256.0 * 0.000_28, 1.0], 256, EPSG_3857);
        assert!((denom - 1.0).abs() < 1e-9);
    }

    #[test]
    fn render_map_applies_categorized_equal_to_filters() {
        let request = map_request("0,0,20,10", 200, 100);
        let layer = RenderLayer {
            name: "landuse".to_string(),
            features: vec![
                typed_feature("1", "A", square(0.0, 0.0, 10.0, 10.0)),
                typed_feature("2", "B", square(10.0, 0.0, 20.0, 10.0)),
            ],
            style: style_of(vec![
                fill_rule(Some(eq_type("A")), "#FF0000", None),
                fill_rule(Some(eq_type("B")), "#0000FF", None),
            ]),
        };
        let png = render_map(&request, &[layer]);
        assert_eq!(rgba_at(&png, 50, 50), [255, 0, 0, 255]);
        assert_eq!(rgba_at(&png, 150, 50), [0, 0, 255, 255]);
    }

    #[test]
    fn render_map_else_filter_draws_unmatched_features() {
        let request = map_request("0,0,20,10", 200, 100);
        let layer = RenderLayer {
            name: "landuse".to_string(),
            features: vec![
                typed_feature("1", "A", square(0.0, 0.0, 10.0, 10.0)),
                typed_feature("2", "B", square(10.0, 0.0, 20.0, 10.0)),
            ],
            style: style_of(vec![
                fill_rule(Some(eq_type("A")), "#FF0000", None),
                fill_rule(Some(Filter::Else), "#00FF00", None),
            ]),
        };
        let png = render_map(&request, &[layer]);
        assert_eq!(rgba_at(&png, 50, 50), [255, 0, 0, 255]);
        assert_eq!(rgba_at(&png, 150, 50), [0, 255, 0, 255]);
    }

    #[test]
    fn scale_denominator_of_degrees_is_in_meters() {
        // 10 degrees of the WGS 84 equator over 200 pixels of 0.28 mm
        let denom = scale_denominator(&[0.0, 0.0, 10.0, 10.0], 200, EPSG_4326);
        assert!((denom - 19_878_480.498_8).abs() < 0.01, "{denom}");
    }

    #[test]
    fn render_map_applies_the_scale_limits_to_degrees() {
        let request = map_request("0,0,10,10", 200, 100);
        for (min_scale, max_scale, drawn) in [
            (Some(19_000_000.0), None, true),
            (Some(20_000_000.0), None, false),
            (None, Some(20_000_000.0), true),
            (None, Some(19_000_000.0), false),
        ] {
            let mut rule = fill_rule(None, "#FF0000", min_scale);
            rule.max_scale = max_scale;
            let layer = RenderLayer {
                name: "landuse".to_string(),
                features: vec![typed_feature("1", "A", square(0.0, 0.0, 10.0, 10.0))],
                style: style_of(vec![rule]),
            };
            let expected = if drawn {
                [255, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            };
            let png = render_map_with_backend(&request, &[layer], Backend::Cpu);
            assert_eq!(
                rgba_at(&png, 100, 50),
                expected,
                "{min_scale:?} {max_scale:?}"
            );
        }
    }

    #[test]
    fn render_map_unsupported_filter_does_not_draw() {
        let request = map_request("0,0,10,10", 200, 100);
        let layer = RenderLayer {
            name: "landuse".to_string(),
            features: vec![typed_feature("1", "A", square(0.0, 0.0, 10.0, 10.0))],
            style: style_of(vec![fill_rule(
                Some(Filter::Unsupported("PropertyIsLike".into())),
                "#FF0000",
                None,
            )]),
        };
        let png = render_map(&request, &[layer]);
        assert_eq!(rgba_at(&png, 100, 50), [255, 255, 255, 255]);
    }

    #[test]
    fn render_map_parsed_categorized_sld() {
        let sld_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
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
          <Fill><CssParameter name="fill">#FF0000</CssParameter></Fill>
          <Stroke><CssParameter name="stroke-width">0</CssParameter></Stroke>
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
          <Fill><CssParameter name="fill">#0000FF</CssParameter></Fill>
          <Stroke><CssParameter name="stroke-width">0</CssParameter></Stroke>
        </PolygonSymbolizer>
      </Rule>
    </UserStyle>
  </NamedLayer>
</StyledLayerDescriptor>"#;
        let sld = crate::sld::parse_sld(sld_xml).unwrap();
        let style = sld.named_layers[0].styles[0].clone();
        let request = map_request("0,0,20,10", 200, 100);
        let layer = RenderLayer {
            name: "landuse".to_string(),
            features: vec![
                typed_feature("1", "forest", square(0.0, 0.0, 10.0, 10.0)),
                typed_feature("2", "water", square(10.0, 0.0, 20.0, 10.0)),
            ],
            style,
        };
        let png = render_map(&request, &[layer]);
        assert_eq!(rgba_at(&png, 50, 50), [255, 0, 0, 255]);
        assert_eq!(rgba_at(&png, 150, 50), [0, 0, 255, 255]);
    }

    fn png_has_rgba(png: &[u8], want: [u8; 4]) -> bool {
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.as_chunks::<4>()
            .0
            .iter()
            .take((info.width * info.height) as usize)
            .any(|pixel| *pixel == want)
    }

    fn style_of(rules: Vec<Rule>) -> Style {
        Style {
            name: None,
            feature_type_styles: vec![rules],
        }
    }

    fn line_rule(symbolizers: Vec<Symbolizer>) -> Rule {
        Rule {
            name: None,
            filter: None,
            min_scale: None,
            max_scale: None,
            symbolizers,
        }
    }

    fn line_stroke(color: &str, width: f64) -> Symbolizer {
        Symbolizer::Line(crate::sld::LineSymbolizer {
            stroke: Stroke {
                color: Some(color.into()),
                width: Some(width),
                opacity: None,
                dash_array: None,
                dash_offset: None,
            },
        })
    }

    #[test]
    fn later_same_type_symbolizer_paints_on_top() {
        let request = map_request("0,0,10,10", 100, 100);
        let layer = RenderLayer {
            name: "roads".to_string(),
            features: vec![Feature::new(
                Some("1".into()),
                Geometry::LineString {
                    coordinates: vec![[0.0, 5.0], [10.0, 5.0]],
                },
                serde_json::json!({}),
            )],
            style: style_of(vec![line_rule(vec![
                line_stroke("#FF0000", 20.0),
                line_stroke("#0000FF", 20.0),
            ])]),
        };
        let png = render_map(&request, &[layer]);
        assert_eq!(
            rgba_at(&png, 50, 50),
            [0, 0, 255, 255],
            "the later line symbolizer should cover the earlier one"
        );
    }

    #[test]
    fn text_symbolizer_draws_label_from_property() {
        let request = map_request("0,0,10,10", 200, 200);
        let layer = RenderLayer {
            name: "places".to_string(),
            features: vec![Feature::new(
                Some("1".into()),
                Geometry::Point {
                    coordinates: [5.0, 5.0],
                },
                serde_json::json!({"name": "X"}),
            )],
            style: style_of(vec![line_rule(vec![Symbolizer::Text(
                crate::sld::TextSymbolizer {
                    label_property: "name".into(),
                    font_family: None,
                    font_size: Some(64.0),
                    fill: Some(Fill {
                        color: Some("#FF0000".into()),
                        opacity: None,
                    }),
                },
            )])]),
        };
        let png = render_map(&request, &[layer]);
        assert!(
            png_has_rgba(&png, [255, 0, 0, 255]),
            "a TextSymbolizer should paint the property as red label pixels"
        );
        assert_eq!(rgba_at(&png, 2, 2), [255, 255, 255, 255]);
    }

    #[test]
    fn text_symbolizer_skips_missing_property() {
        let request = map_request("0,0,10,10", 80, 80);
        let layer = RenderLayer {
            name: "places".to_string(),
            features: vec![Feature::new(
                Some("1".into()),
                Geometry::Point {
                    coordinates: [5.0, 5.0],
                },
                serde_json::json!({"other": "X"}),
            )],
            style: style_of(vec![line_rule(vec![Symbolizer::Text(
                crate::sld::TextSymbolizer {
                    label_property: "name".into(),
                    font_family: None,
                    font_size: Some(32.0),
                    fill: Some(Fill {
                        color: Some("#FF0000".into()),
                        opacity: None,
                    }),
                },
            )])]),
        };
        let png = render_map(&request, &[layer]);
        assert!(
            !png_has_rgba(&png, [255, 0, 0, 255]),
            "no label when the property is absent"
        );
    }

    fn sld_map(
        geometry: Geometry,
        rules: &str,
        background: [u8; 4],
    ) -> (WmsGetMapRequest, RenderLayer) {
        let sld = crate::sld::parse_sld(&format!(
            "<StyledLayerDescriptor><NamedLayer><UserStyle>{rules}</UserStyle></NamedLayer>\
             </StyledLayerDescriptor>"
        ))
        .unwrap();
        let mut request = map_request("0,0,10,10", 100, 100);
        request.background = background;
        let layer = RenderLayer {
            name: "parcels".to_string(),
            features: vec![Feature::new(
                Some("1".into()),
                geometry,
                serde_json::json!({"type": "A"}),
            )],
            style: sld.named_layers[0].styles[0].clone(),
        };
        (request, layer)
    }

    fn render_sld(geometry: Geometry, rules: &str, background: [u8; 4]) -> Vec<u8> {
        let (request, layer) = sld_map(geometry, rules, background);
        render_map_with_backend(&request, &[layer], Backend::Cpu)
    }

    fn assert_pixels(geometry: Geometry, rules: &str, expected: &[(u32, u32, [u8; 4])]) {
        let (request, layer) = sld_map(geometry, rules, WHITE_BACKGROUND);
        let layers = [layer];
        let images = [
            ("cpu", cpu::render(&request, &layers)),
            #[cfg(feature = "vello")]
            ("gpu", gpu::try_render_gpu(&request, &layers).unwrap()),
        ];
        for (backend, png) in &images {
            for (x, y, color) in expected {
                assert_eq!(
                    rgba_at(png, *x, *y),
                    *color,
                    "{backend} pixel {x},{y} of {rules}"
                );
            }
        }
    }

    fn polygon_rule(filter: &str, fill: &str) -> String {
        format!(
            "<Rule>{filter}<PolygonSymbolizer><Fill>\
             <CssParameter name=\"fill\">{fill}</CssParameter>\
             </Fill></PolygonSymbolizer></Rule>"
        )
    }

    const WHITE_PIXEL: [u8; 4] = [255, 255, 255, 255];

    #[test]
    fn a_hole_in_a_polygon_is_not_filled() {
        let Geometry::Polygon { mut coordinates } = square(1.0, 1.0, 9.0, 9.0) else {
            unreachable!();
        };
        let Geometry::Polygon { coordinates: hole } = square(4.0, 4.0, 6.0, 6.0) else {
            unreachable!();
        };
        coordinates.extend(hole);
        let png = render_sld(
            Geometry::Polygon { coordinates },
            &polygon_rule("", "#FF0000"),
            WHITE_BACKGROUND,
        );
        assert_eq!(rgba_at(&png, 50, 50), WHITE_PIXEL);
        assert_eq!(rgba_at(&png, 25, 50), [255, 0, 0, 255]);
    }

    #[test]
    fn a_fill_without_a_stroke_has_no_outline() {
        let png = render_sld(
            square(2.0, 2.0, 8.0, 8.0),
            &polygon_rule("", "#FF0000"),
            WHITE_BACKGROUND,
        );
        // the square starts at pixel 20, where a one pixel outline is half over each side
        assert_eq!(rgba_at(&png, 19, 50), WHITE_PIXEL);
        assert_eq!(rgba_at(&png, 22, 50), [255, 0, 0, 255]);
    }

    #[test]
    fn a_stroke_without_a_fill_leaves_the_inside_empty() {
        let png = render_sld(
            square(2.0, 2.0, 8.0, 8.0),
            "<Rule><PolygonSymbolizer><Stroke>\
             <CssParameter name=\"stroke\">#0000FF</CssParameter>\
             <CssParameter name=\"stroke-width\">4</CssParameter>\
             </Stroke></PolygonSymbolizer></Rule>",
            WHITE_BACKGROUND,
        );
        assert_eq!(rgba_at(&png, 50, 50), WHITE_PIXEL);
        assert_eq!(rgba_at(&png, 20, 50), [0, 0, 255, 255]);
    }

    #[test]
    fn opacity_is_mixed_with_the_background() {
        let png = render_sld(
            square(2.0, 2.0, 8.0, 8.0),
            "<Rule><PolygonSymbolizer>\
             <Fill><CssParameter name=\"fill\">#FF0000</CssParameter>\
             <CssParameter name=\"fill-opacity\">0.3</CssParameter></Fill>\
             <Stroke><CssParameter name=\"stroke\">#0000FF</CssParameter>\
             <CssParameter name=\"stroke-opacity\">0.5</CssParameter>\
             <CssParameter name=\"stroke-width\">4</CssParameter></Stroke>\
             </PolygonSymbolizer></Rule>",
            WHITE_BACKGROUND,
        );
        // 0.7 of white is 178.5, and 0.5 of white is 127.5
        let [red, green, blue, _] = rgba_at(&png, 50, 50);
        assert_eq!(red, 255);
        assert!((177..=180).contains(&green) && green == blue, "{green}");
        let [red, green, blue, _] = rgba_at(&png, 19, 50);
        assert_eq!(blue, 255);
        assert!((126..=129).contains(&red) && red == green, "{red}");
    }

    #[test]
    fn a_transparent_background_keeps_the_fill_color_and_its_opacity() {
        let png = render_sld(
            square(2.0, 2.0, 8.0, 8.0),
            &polygon_rule("", "#FF000080"),
            TRANSPARENT_BACKGROUND,
        );
        assert_eq!(rgba_at(&png, 5, 5), [0, 0, 0, 0]);
        let [red, green, blue, alpha] = rgba_at(&png, 50, 50);
        assert!(
            red >= 253 && green == 0 && blue == 0,
            "{red} {green} {blue}"
        );
        assert!((127..=129).contains(&alpha), "{alpha}");
    }

    #[test]
    fn every_matching_rule_draws() {
        let only_a = "<Filter><PropertyIsEqualTo><PropertyName>type</PropertyName>\
                      <Literal>A</Literal></PropertyIsEqualTo></Filter>";
        let outline = "<Rule><PolygonSymbolizer><Stroke>\
                       <CssParameter name=\"stroke\">#0000FF</CssParameter>\
                       <CssParameter name=\"stroke-width\">4</CssParameter>\
                       </Stroke></PolygonSymbolizer></Rule>";
        let unmatched = polygon_rule("<ElseFilter/>", "#00FF00");
        for rules in [
            format!("{}{outline}{unmatched}", polygon_rule(only_a, "#FF0000")),
            format!(
                "<FeatureTypeStyle>{}</FeatureTypeStyle><FeatureTypeStyle>{outline}</FeatureTypeStyle>",
                polygon_rule(only_a, "#FF0000")
            ),
        ] {
            let png = render_sld(square(2.0, 2.0, 8.0, 8.0), &rules, WHITE_BACKGROUND);
            assert_eq!(rgba_at(&png, 50, 50), [255, 0, 0, 255], "{rules}");
            assert_eq!(rgba_at(&png, 20, 50), [0, 0, 255, 255], "{rules}");
        }
    }

    #[test]
    fn an_else_rule_is_matched_inside_its_feature_type_style() {
        let only_a = "<Filter><PropertyIsEqualTo><PropertyName>type</PropertyName>\
                      <Literal>A</Literal></PropertyIsEqualTo></Filter>";
        let only_b = only_a.replace(">A<", ">B<");
        let rules = format!(
            "<FeatureTypeStyle>{}</FeatureTypeStyle><FeatureTypeStyle>{}{}</FeatureTypeStyle>",
            polygon_rule(only_a, "#FF0000"),
            polygon_rule(&only_b, "#0000FF"),
            polygon_rule("<ElseFilter/>", "#00FF00"),
        );
        let png = render_sld(square(2.0, 2.0, 8.0, 8.0), &rules, WHITE_BACKGROUND);
        assert_eq!(rgba_at(&png, 50, 50), [0, 255, 0, 255]);
    }

    #[test]
    fn a_mark_with_only_a_stroke_is_a_hollow_circle() {
        let png = render_sld(
            Geometry::Point {
                coordinates: [5.0, 5.0],
            },
            "<Rule><PointSymbolizer><Graphic><Mark><WellKnownName>circle</WellKnownName><Stroke>\
             <CssParameter name=\"stroke\">#0000FF</CssParameter>\
             <CssParameter name=\"stroke-width\">4</CssParameter>\
             </Stroke></Mark><Size>40</Size></Graphic></PointSymbolizer></Rule>",
            WHITE_BACKGROUND,
        );
        assert_eq!(rgba_at(&png, 50, 50), WHITE_PIXEL);
        assert_eq!(rgba_at(&png, 70, 50), [0, 0, 255, 255]);
    }

    #[test]
    fn every_part_of_a_geometry_collection_is_drawn() {
        let collection = Geometry::GeometryCollection {
            geometries: vec![
                square(1.0, 1.0, 4.0, 4.0),
                Geometry::GeometryCollection {
                    geometries: vec![square(6.0, 6.0, 9.0, 9.0)],
                },
            ],
        };
        let png = render_sld(collection, &polygon_rule("", "#FF0000"), WHITE_BACKGROUND);
        assert_eq!(rgba_at(&png, 25, 75), [255, 0, 0, 255]);
        assert_eq!(rgba_at(&png, 75, 25), [255, 0, 0, 255]);
        assert_eq!(rgba_at(&png, 50, 50), WHITE_PIXEL);
    }

    const RED_PIXEL: [u8; 4] = [255, 0, 0, 255];
    const BLUE_PIXEL: [u8; 4] = [0, 0, 255, 255];

    fn blue_stroke(parameters: &[(&str, &str)]) -> String {
        let parameters: String = [("stroke", "#0000FF"), ("stroke-width", "4")]
            .iter()
            .chain(parameters)
            .map(|(name, value)| format!("<CssParameter name=\"{name}\">{value}</CssParameter>"))
            .collect();
        format!("<Stroke>{parameters}</Stroke>")
    }

    fn line_with(parameters: &[(&str, &str)]) -> String {
        format!(
            "<Rule><LineSymbolizer>{}</LineSymbolizer></Rule>",
            blue_stroke(parameters)
        )
    }

    fn point_with(graphic: &str) -> String {
        format!("<Rule><PointSymbolizer><Graphic>{graphic}</Graphic></PointSymbolizer></Rule>")
    }

    fn center() -> Geometry {
        Geometry::Point {
            coordinates: [5.0, 5.0],
        }
    }

    #[test]
    fn dashes_continue_through_a_vertex() {
        let line = Geometry::LineString {
            coordinates: vec![[1.0, 5.0], [4.5, 5.0], [4.5, 1.0]],
        };
        assert_pixels(
            line,
            &line_with(&[("stroke-dasharray", "10 10")]),
            &[
                (15, 50, BLUE_PIXEL),
                (25, 50, WHITE_PIXEL),
                (35, 50, BLUE_PIXEL),
                (45, 52, WHITE_PIXEL),
                (45, 60, BLUE_PIXEL),
                (45, 70, WHITE_PIXEL),
                (45, 80, BLUE_PIXEL),
            ],
        );
    }

    #[test]
    fn dash_patterns_follow_the_specification() {
        for (pattern, offset, at_5, at_15, at_25) in [
            ("10,10", "10", WHITE_PIXEL, BLUE_PIXEL, WHITE_PIXEL),
            ("10 10", "-10", WHITE_PIXEL, BLUE_PIXEL, WHITE_PIXEL),
            ("10", "0", BLUE_PIXEL, WHITE_PIXEL, BLUE_PIXEL),
            ("10 10 20", "0", BLUE_PIXEL, WHITE_PIXEL, BLUE_PIXEL),
            ("0 0", "0", BLUE_PIXEL, BLUE_PIXEL, BLUE_PIXEL),
            ("0.001 0.001", "0", BLUE_PIXEL, BLUE_PIXEL, BLUE_PIXEL),
        ] {
            let line = Geometry::LineString {
                coordinates: vec![[0.0, 5.0], [10.0, 5.0]],
            };
            assert_pixels(
                line,
                &line_with(&[("stroke-dasharray", pattern), ("stroke-dashoffset", offset)]),
                &[(5, 50, at_5), (15, 50, at_15), (25, 50, at_25)],
            );
        }
    }

    #[test]
    fn dashes_of_a_line_starting_far_outside_the_image_are_drawn() {
        let line = Geometry::LineString {
            coordinates: vec![[-1.0e7, 5.0], [1.0e7, 5.0]],
        };
        assert_pixels(
            line,
            &line_with(&[("stroke-dasharray", "10 10")]),
            &[
                (5, 50, BLUE_PIXEL),
                (15, 50, WHITE_PIXEL),
                (85, 50, BLUE_PIXEL),
                (95, 50, WHITE_PIXEL),
            ],
        );
    }

    #[test]
    fn polygon_outlines_are_dashed_and_the_fill_is_whole() {
        let rules = format!(
            "<Rule><PolygonSymbolizer><Fill><CssParameter name=\"fill\">#FF0000</CssParameter>\
             </Fill>{}</PolygonSymbolizer></Rule>",
            blue_stroke(&[("stroke-dasharray", "20 20")])
        );
        assert_pixels(
            square(2.0, 2.0, 8.0, 8.0),
            &rules,
            &[
                (30, 80, BLUE_PIXEL),
                (50, 78, RED_PIXEL),
                (50, 81, WHITE_PIXEL),
                (70, 80, BLUE_PIXEL),
                (78, 70, RED_PIXEL),
                (80, 50, BLUE_PIXEL),
                (50, 50, RED_PIXEL),
            ],
        );
    }

    #[test]
    fn mark_outlines_are_dashed() {
        let mark = format!(
            "<Mark>{}</Mark><Size>40</Size>",
            blue_stroke(&[("stroke-dasharray", "10 10")])
        );
        assert_pixels(
            center(),
            &point_with(&mark),
            &[
                (35, 70, BLUE_PIXEL),
                (45, 70, WHITE_PIXEL),
                (55, 70, BLUE_PIXEL),
                (50, 50, WHITE_PIXEL),
            ],
        );
    }

    #[test]
    fn marks_have_the_shape_of_their_well_known_name() {
        for (name, inside, outside) in [
            ("square", [(15, 15), (85, 85)], [(5, 50), (50, 95)]),
            ("circle", [(50, 15), (85, 50)], [(15, 15), (85, 85)]),
            ("triangle", [(50, 40), (25, 87)], [(25, 40), (50, 20)]),
            ("star", [(50, 20), (20, 46)], [(15, 15), (50, 85)]),
            ("cross", [(50, 15), (15, 50)], [(25, 25), (75, 75)]),
            ("x", [(25, 25), (75, 75)], [(50, 20), (20, 50)]),
        ] {
            let mark = format!(
                "<Mark><WellKnownName>{name}</WellKnownName><Fill>\
                 <CssParameter name=\"fill\">#FF0000</CssParameter></Fill></Mark><Size>80</Size>"
            );
            let expected = [
                inside.map(|(x, y)| (x, y, RED_PIXEL)),
                outside.map(|(x, y)| (x, y, WHITE_PIXEL)),
            ];
            assert_pixels(center(), &point_with(&mark), expected.as_flattened());
        }
    }

    #[test]
    fn a_mark_without_a_name_is_a_square() {
        for graphic in ["<Mark/><Size>80</Size>", "<Size>80</Size>"] {
            assert_pixels(
                center(),
                &point_with(graphic),
                &[(15, 15, RED_PIXEL), (85, 85, RED_PIXEL)],
            );
        }
    }

    #[test]
    fn rotation_is_clockwise_in_degrees() {
        for (degrees, base_corner, opposite) in
            [("90", (13, 25), (87, 25)), ("-90", (87, 25), (13, 25))]
        {
            let graphic = format!(
                "<Mark><WellKnownName>triangle</WellKnownName></Mark><Size>80</Size>\
                 <Rotation>{degrees}</Rotation>"
            );
            assert_pixels(
                center(),
                &point_with(&graphic),
                &[
                    (base_corner.0, base_corner.1, RED_PIXEL),
                    (opposite.0, opposite.1, WHITE_PIXEL),
                ],
            );
        }
    }

    #[test]
    fn the_corner_of_a_rotated_mark_is_inside_the_overhang() {
        let graphic = "<Mark/><Size>20</Size><Rotation>45</Rotation>";
        let (_, layer) = sld_map(center(), &point_with(graphic), WHITE_BACKGROUND);
        let overhang = symbol_overhang_pixels(&layer.style);
        assert!(overhang >= 14.14, "{overhang}");
    }

    #[cfg(feature = "vello")]
    #[test]
    fn labels_have_no_dot_or_line_under_them() {
        let line = Geometry::LineString {
            coordinates: vec![[1.0, 5.0], [9.0, 5.0]],
        };
        let rules = "<Rule><TextSymbolizer><Label><PropertyName>type</PropertyName></Label>\
                     <Fill><CssParameter name=\"fill\">#FF0000</CssParameter></Fill>\
                     </TextSymbolizer></Rule>";
        for geometry in [center(), line] {
            let (request, layer) = sld_map(geometry, rules, WHITE_BACKGROUND);
            let png = gpu::try_render_gpu(&request, &[layer]).unwrap();
            assert!(!png_has_rgba(&png, [0, 0, 0, 255]));
        }
    }
}
