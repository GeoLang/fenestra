use projicio_core::registry::{self, CrsKind};
use projicio_core::{Coord3d, Transform};
use std::sync::LazyLock;
use terrano_core::GeoKeyDirectory;

pub static SUPPORTED_EPSG_CODES: LazyLock<Vec<u16>> = LazyLock::new(|| {
    registry::crs_definitions()
        .iter()
        .filter_map(|definition| {
            // geotiff keeps codes from 32767 up for user-defined and private crs
            let code = u16::try_from(definition.code)
                .ok()
                .filter(|code| *code < 32767)?;
            let kind = registry::metadata(definition.code)?.kind;
            let axes =
                &registry::coordinate_system(definition.kind.coordinate_system_code()?)?.axes;
            // projicio keeps a westing axis, and geotiff columns run east
            let is_east_north_grid = axes.len() == 2
                && !axes
                    .iter()
                    .any(|axis| axis.orientation.eq_ignore_ascii_case("west"));
            (kind != CrsKind::Other && is_east_north_grid).then_some(code)
        })
        .collect()
});

pub fn supported_epsg_code(crs: &str) -> Option<u16> {
    let crs = crs.to_ascii_lowercase();
    let code = [
        "http://www.opengis.net/def/crs/epsg/0/",
        "https://www.opengis.net/def/crs/epsg/0/",
        "urn:ogc:def:crs:epsg::",
        "epsg:",
    ]
    .iter()
    .find_map(|prefix| crs.strip_prefix(prefix))?;
    let code: u16 = code.parse().ok()?;
    SUPPORTED_EPSG_CODES.contains(&code).then_some(code)
}

pub fn is_geographic(epsg: u16) -> bool {
    registry::metadata(u32::from(epsg)).is_some_and(|metadata| metadata.kind == CrsKind::Geographic)
}

pub fn geo_keys(epsg: u16) -> GeoKeyDirectory {
    if is_geographic(epsg) {
        GeoKeyDirectory::geographic(epsg)
    } else {
        GeoKeyDirectory::projected(epsg)
    }
}

pub fn transform(from: u16, to: u16) -> Result<Transform, projicio_core::Error> {
    Transform::new(&format!("EPSG:{from}"), &format!("EPSG:{to}"))
}

pub fn converted(transform: &Transform, x: f64, y: f64) -> Option<[f64; 2]> {
    let point = transform.convert(Coord3d::new(x, y, 0.0)).ok()?;
    (point.x.is_finite() && point.y.is_finite()).then_some([point.x, point.y])
}

pub fn converted_bounds(transform: &Transform, bounds: [f64; 4]) -> Option<[f64; 4]> {
    const STEPS: u32 = 20;
    let [min_x, min_y, max_x, max_y] = bounds;
    let along =
        |min: f64, max: f64, step: u32| min + (max - min) * f64::from(step) / f64::from(STEPS);
    (0..=STEPS)
        .flat_map(|row| (0..=STEPS).map(move |column| (column, row)))
        .filter_map(|(column, row)| {
            converted(
                transform,
                along(min_x, max_x, column),
                along(min_y, max_y, row),
            )
        })
        .map(|[x, y]| [x, y, x, y])
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
}
