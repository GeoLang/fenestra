//! Coverage catalog backed by a directory of GeoTIFF files.
//!
//! Each `.tif`/`.tiff` file is one coverage, id = file stem. Files are read
//! lazily; parsed descriptions are cached. A missing directory yields an
//! empty catalog.

use crate::coverage_crs::{converted, converted_bounds, geo_keys, is_geographic};
use fenestra_core::{CoverageDescription, RangeField};
use projicio_core::Transform;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use terrano_core::{
    CogParams, CogReader, GT_RASTER_TYPE_KEY, GeoKeyDirectory, Nodata, Raster, write_cog,
};

#[derive(Debug)]
pub enum CoverageError {
    NotFound(String),
    Io(String),
    Invalid(String),
    TooLarge(String),
}

impl std::fmt::Display for CoverageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CoverageError::NotFound(s) => write!(f, "coverage not found: {s}"),
            CoverageError::Io(s) => write!(f, "io error: {s}"),
            CoverageError::Invalid(s) => write!(f, "invalid coverage: {s}"),
            CoverageError::TooLarge(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for CoverageError {}

/// Catalog of GeoTIFF coverages in a single directory.
pub struct CoverageCatalog {
    dir: PathBuf,
    descriptions: Mutex<HashMap<String, CoverageDescription>>,
}

impl CoverageCatalog {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            descriptions: Mutex::new(HashMap::new()),
        }
    }

    /// Build from `COVERAGE_DIR`, defaulting to `./coverages`.
    pub fn from_env() -> Self {
        let dir = std::env::var("COVERAGE_DIR").unwrap_or_else(|_| "coverages".to_string());
        Self::new(dir)
    }

    /// Sorted coverage ids (file stems of `.tif`/`.tiff` files).
    pub fn ids(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let ext = path.extension()?.to_str()?.to_ascii_lowercase();
                if ext == "tif" || ext == "tiff" {
                    Some(path.file_stem()?.to_str()?.to_string())
                } else {
                    None
                }
            })
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    fn path_for(&self, id: &str) -> Result<PathBuf, CoverageError> {
        let not_found = || CoverageError::NotFound(id.to_string());
        if id.contains('/') || id.contains('\\') || id.contains("..") {
            return Err(not_found());
        }
        ["tif", "tiff"]
            .iter()
            .map(|ext| self.dir.join(format!("{id}.{ext}")))
            .find(|path| path.is_file())
            .ok_or_else(not_found)
    }

    pub fn read(&self, id: &str) -> Result<Coverage, CoverageError> {
        let path = self.path_for(id)?;
        let bytes = std::fs::read(&path).map_err(|e| CoverageError::Io(e.to_string()))?;
        read_coverage(&bytes)
    }

    /// Describe a coverage, caching the result.
    pub fn describe(&self, id: &str) -> Result<CoverageDescription, CoverageError> {
        if let Some(desc) = self.descriptions.lock().unwrap().get(id) {
            return Ok(desc.clone());
        }
        let coverage = self.read(id)?;
        let desc = CoverageDescription {
            coverage_id: id.to_string(),
            crs: format!("EPSG:{}", coverage.epsg),
            bbox: coverage.bounds,
            grid_size: [
                coverage.raster.width() as u32,
                coverage.raster.height() as u32,
            ],
            range_type: vec![RangeField {
                name: "band1".to_string(),
                data_type: "float64".to_string(),
                uom: None,
                nil_values: vec![coverage.nodata],
            }],
            native_format: "image/tiff".to_string(),
        };
        self.descriptions
            .lock()
            .unwrap()
            .insert(id.to_string(), desc.clone());
        Ok(desc)
    }
}

pub struct Coverage {
    // cells without data are NaN
    pub raster: Raster,
    pub bounds: [f64; 4],
    pub nodata: f64,
    pub epsg: u16,
}

fn read_coverage(bytes: &[u8]) -> Result<Coverage, CoverageError> {
    let invalid = |e: terrano_core::Error| CoverageError::Invalid(e.to_string());
    let reader = CogReader::open(bytes).map_err(invalid)?;
    let meta = reader.meta().map_err(invalid)?;
    let level = &reader.levels()[0];
    let raster = reader
        .read_window_bands(0, 0, 0, level.width, level.height)
        .map_err(invalid)?
        .into_bands()
        .swap_remove(0);
    let bounds = [
        meta.origin_x,
        meta.origin_y - meta.pixel_height * raster.height() as f64,
        meta.origin_x + meta.pixel_width * raster.width() as f64,
        meta.origin_y,
    ];
    Ok(Coverage {
        raster,
        bounds,
        nodata: level.nodata().and_then(Nodata::f64).unwrap_or(f64::NAN),
        epsg: declared_epsg(reader.geo_keys())?,
    })
}

fn declared_epsg(geo_keys: &GeoKeyDirectory) -> Result<u16, CoverageError> {
    if let Some(epsg) = geo_keys.epsg() {
        return Ok(epsg);
    }
    let has_crs = geo_keys.keys.iter().any(|key| key.id != GT_RASTER_TYPE_KEY);
    if has_crs {
        return Err(CoverageError::Invalid(
            "the CRS of the file has no EPSG code".to_string(),
        ));
    }
    Ok(4326)
}

impl Coverage {
    fn cell_size(&self) -> [f64; 2] {
        let [min_x, min_y, max_x, max_y] = self.bounds;
        [
            (max_x - min_x) / self.raster.width() as f64,
            (max_y - min_y) / self.raster.height() as f64,
        ]
    }

    pub fn grid(&self) -> Grid {
        Grid {
            bounds: self.bounds,
            columns: self.raster.width() as f64,
            rows: self.raster.height() as f64,
        }
    }

    pub fn cropped(&self, bbox: [f64; 4]) -> Result<Coverage, CoverageError> {
        let [min_x, min_y, max_x, max_y] = bbox;
        if min_x > max_x || min_y > max_y {
            return Err(CoverageError::Invalid(
                "subset low exceeds high".to_string(),
            ));
        }
        let full = self.bounds;
        if max_x < full[0] || min_x > full[2] || max_y < full[1] || min_y > full[3] {
            return Err(CoverageError::Invalid(
                "subset does not intersect coverage".to_string(),
            ));
        }

        let [cell_width, cell_height] = self.cell_size();
        let width = self.raster.width() as i64;
        let height = self.raster.height() as i64;
        let col0 = (((min_x - full[0]) / cell_width).floor() as i64).clamp(0, width - 1);
        let col1 = (((max_x - full[0]) / cell_width).ceil() as i64).clamp(col0 + 1, width);
        let row0 = (((full[3] - max_y) / cell_height).floor() as i64).clamp(0, height - 1);
        let row1 = (((full[3] - min_y) / cell_height).ceil() as i64).clamp(row0 + 1, height);

        let (col0, row0) = (col0 as usize, row0 as usize);
        let out_width = col1 as usize - col0;
        let out_height = row1 as usize - row0;
        let mut out = Raster::new(out_width, out_height, cell_width, f64::NAN);
        for row in 0..out_height {
            for col in 0..out_width {
                if let Some(value) = self.raster.get(row0 + row, col0 + col) {
                    out.set(row, col, value);
                }
            }
        }
        let left = full[0] + col0 as f64 * cell_width;
        let top = full[3] - row0 as f64 * cell_height;
        Ok(Coverage {
            raster: out,
            bounds: [
                left,
                top - out_height as f64 * cell_height,
                left + out_width as f64 * cell_width,
                top,
            ],
            nodata: self.nodata,
            epsg: self.epsg,
        })
    }

    pub fn resampled(
        &self,
        grid: &Grid,
        epsg: u16,
        to_native: Option<&Transform>,
    ) -> Result<Coverage, CoverageError> {
        if grid.columns * grid.rows > MAX_RESAMPLED_CELLS {
            return Err(CoverageError::TooLarge(format!(
                "the answer has {} by {} cells, and scaling and reprojection return at most \
                 {MAX_RESAMPLED_CELLS}",
                grid.columns, grid.rows
            )));
        }
        let [left, bottom, right, top] = grid.bounds;
        let [columns, rows] = [grid.columns as usize, grid.rows as usize];
        let cell_width = (right - left) / grid.columns;
        let cell_height = (top - bottom) / grid.rows;
        let mut raster = Raster::new(columns, rows, cell_width, f64::NAN);
        for row in 0..rows {
            let y = top - (row as f64 + 0.5) * cell_height;
            for column in 0..columns {
                let x = left + (column as f64 + 0.5) * cell_width;
                let native = match to_native {
                    Some(transform) => converted(transform, x, y),
                    None => Some([x, y]),
                };
                if let Some(value) = native.and_then(|point| self.value_at(point)) {
                    raster.set(row, column, value);
                }
            }
        }
        Ok(Coverage {
            raster,
            bounds: grid.bounds,
            nodata: self.nodata,
            epsg,
        })
    }

    fn value_at(&self, [x, y]: [f64; 2]) -> Option<f64> {
        let [min_x, min_y, max_x, max_y] = self.bounds;
        if x < min_x || x >= max_x || y <= min_y || y > max_y {
            return None;
        }
        let [cell_width, cell_height] = self.cell_size();
        self.raster.get(
            ((max_y - y) / cell_height) as usize,
            ((x - min_x) / cell_width) as usize,
        )
    }

    pub fn to_geotiff(&self) -> Result<Vec<u8>, CoverageError> {
        let [cell_width, cell_height] = self.cell_size();
        let params = CogParams {
            tile_width: self.raster.width() as u32,
            tile_height: self.raster.height() as u32,
            overview_levels: 0,
            geo_keys: geo_keys(self.epsg),
            origin_x: self.bounds[0],
            origin_y: self.bounds[3],
            pixel_width: cell_width,
            pixel_height: cell_height,
            striped: true,
            nodata: Some(Nodata::F64(self.nodata)),
            ..CogParams::default()
        };
        let mut bytes = Vec::new();
        write_cog(&self.raster, &params, &mut bytes)
            .map_err(|e| CoverageError::Invalid(e.to_string()))?;
        Ok(bytes)
    }
}

const MAX_RESAMPLED_CELLS: f64 = 4096.0 * 4096.0;

pub struct Grid {
    pub bounds: [f64; 4],
    pub columns: f64,
    pub rows: f64,
}

impl Grid {
    pub fn reprojected(&self, from_epsg: u16, to_epsg: u16, transform: &Transform) -> Option<Grid> {
        let [min_x, mut min_y, max_x, mut max_y] = self.bounds;
        if to_epsg == 3857 && is_geographic(from_epsg) {
            // web mercator northings grow without limit towards the poles
            min_y = min_y.max(-WEB_MERCATOR_MAX_LATITUDE);
            max_y = max_y.min(WEB_MERCATOR_MAX_LATITUDE);
        }
        let bounds = converted_bounds(transform, [min_x, min_y, max_x, max_y])?;
        let [left, bottom, right, top] = bounds;
        let diagonal = match (
            converted(transform, min_x, max_y),
            converted(transform, max_x, min_y),
        ) {
            (Some(start), Some(end)) if start != end => {
                (end[0] - start[0]).hypot(end[1] - start[1])
            }
            _ => (right - left).hypot(top - bottom),
        };
        let cell_size = diagonal / self.columns.hypot(self.rows);
        let columns = ((right - left) / cell_size).round().max(1.0);
        let rows = ((top - bottom) / cell_size).round().max(1.0);
        Some(Grid {
            bounds: [
                left,
                top - rows * cell_size,
                left + columns * cell_size,
                top,
            ],
            columns,
            rows,
        })
    }
}

const WEB_MERCATOR_MAX_LATITUDE: f64 = 85.051_128_779_806_59;
