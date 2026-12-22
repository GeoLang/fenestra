//! Fenestra — OGC services gateway.
//!
//! Protocol implementations for WMS, WFS, WMTS, WCS, OGC API Features,
//! and MVT vector tiles.
//! Provides request parsing, capability document generation,
//! server-side map rendering, and response formatting.

pub mod capabilities;
mod config;
pub mod crs;
mod error;
pub mod mvt;
pub mod ogcapi;
pub mod renderer;
pub mod sld;
pub mod symbology;
pub mod tiles;
pub mod wcs;
mod wfs;
pub mod wms;
mod wmts;
pub mod xml;

pub use capabilities::ServiceMetadata;
pub use config::{LayerConfig, ServiceConfig};
pub use error::Error;
pub use ogcapi::{
    BboxFilter, CollectionInfo, ConformanceDeclaration, Feature, FeatureCollection, Geometry,
    LandingPage, Link, features_bbox, paginate_features,
};
pub use sld::{
    ComparisonOp, Fill, Filter, Graphic, LineSymbolizer, Mark, NamedLayer, PointSymbolizer,
    PolygonSymbolizer, Rule, Stroke, Style, StyledLayerDescriptor, Symbolizer, TextSymbolizer,
    WellKnownName, parse_sld,
};
pub use symbology::{
    Category, Symbology, SymbologyConversion, SymbologyRule, Unsupported, sld_to_symbology,
};
pub use wcs::{
    CoverageDescription, RangeField, SubsetAxis, SubsetSpec, WcsGetCoverageRequest,
    describe_coverage_xml, ows_exception_xml, parse_subset, wcs_capabilities_xml,
};
pub use wfs::{
    DESCRIBE_FEATURE_TYPE_FORMAT, FeatureTypeSchema, GEOJSON_OUTPUT_FORMAT, WfsGetFeatureRequest,
    WfsResponse, describe_feature_type_xml, wfs_hits_xml,
};
pub use wms::{TRANSPARENT_BACKGROUND, WHITE_BACKGROUND, WmsGetMapRequest, WmsResponse};
pub use wmts::{WmtsGetTileRequest, WmtsResponse, wmts_capabilities_xml};
