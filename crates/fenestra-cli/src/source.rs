//! Feature data source abstraction plus a Ptolemy-backed implementation.
//!
//! A layer or collection id is a Ptolemy dataset id. The default branch is
//! `main` when present, otherwise the first branch.

use crate::caller::Caller;
use async_trait::async_trait;
use fenestra_core::{BboxFilter, Feature, Geometry};
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

// ptolemy answers a higher limit with this many rows and no error
const PTOLEMY_PAGE: usize = 10_000;

#[derive(Debug, Clone, Default)]
pub struct FeatureQuery {
    pub bbox: Option<BboxFilter>,
    pub limit: Option<usize>,
}

/// Metadata about an available collection (a Ptolemy dataset).
#[derive(Debug, Clone)]
pub struct Collection {
    pub id: String,
    pub title: String,
    pub geometry_type: String,
}

#[derive(Debug)]
pub enum SourceError {
    NotFound(String),
    Upstream(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::NotFound(s) => write!(f, "not found: {s}"),
            SourceError::Upstream(s) => write!(f, "upstream error: {s}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// A source of geospatial features keyed by collection id.
///
/// Implementations return features in EPSG:4326 (lon/lat); reprojection for
/// rendering happens in the request handlers.
#[async_trait]
pub trait FeatureSource: Send + Sync {
    async fn accepts_token_of(&self, caller: &Caller) -> Result<bool, SourceError>;

    /// List the collections the caller may read.
    async fn collections(&self, caller: &Caller) -> Result<Vec<Collection>, SourceError>;

    /// Fetch every feature of a layer that intersects the query's bbox, up to
    /// its limit.
    async fn features(
        &self,
        caller: &Caller,
        layer: &str,
        query: &FeatureQuery,
    ) -> Result<Vec<Feature>, SourceError>;

    /// Fetch one feature of a layer by its id. The default scans the layer.
    async fn feature(
        &self,
        caller: &Caller,
        layer: &str,
        id: &str,
    ) -> Result<Option<Feature>, SourceError> {
        Ok(self
            .features(caller, layer, &FeatureQuery::default())
            .await?
            .into_iter()
            .find(|f| f.id.as_deref() == Some(id)))
    }
}

#[derive(Deserialize)]
struct DatasetDto {
    id: String,
    name: String,
    #[serde(default)]
    geometry_type: String,
}

#[derive(Deserialize)]
struct BranchDto {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct FeaturePageDto {
    features: Vec<FeatureDto>,
}

#[derive(Deserialize)]
struct FeatureDto {
    id: Option<String>,
    geometry: Option<Value>,
    properties: Value,
}

fn drop_extra_ordinates(geometry: &mut Value) {
    match geometry {
        Value::Array(position) if position.first().is_some_and(Value::is_number) => {
            position.truncate(2);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_extra_ordinates),
        Value::Object(members) => members.values_mut().for_each(drop_extra_ordinates),
        _ => {}
    }
}

impl From<FeatureDto> for Feature {
    fn from(dto: FeatureDto) -> Self {
        let geometry = dto.geometry.and_then(|mut geometry| {
            drop_extra_ordinates(&mut geometry);
            // postgis writes an empty point as a Point with no coordinates
            Geometry::deserialize(geometry)
                .inspect_err(|e| tracing::warn!(feature = ?dto.id, "no readable geometry: {e}"))
                .ok()
        });
        Feature {
            feature_type: "Feature".to_string(),
            id: dto.id,
            geometry,
            properties: dto.properties,
            links: Vec::new(),
        }
    }
}

fn unexpected_status(status: StatusCode) -> SourceError {
    SourceError::Upstream(format!("ptolemy answered {status}"))
}

async fn read_json<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, SourceError> {
    if !response.status().is_success() {
        return Err(unexpected_status(response.status()));
    }
    response
        .json()
        .await
        .map_err(|e| SourceError::Upstream(e.to_string()))
}

fn parse_dataset_id(layer: &str) -> Result<Uuid, SourceError> {
    layer
        .parse()
        .map_err(|_| SourceError::NotFound(format!("dataset {layer}")))
}

/// Feature source backed by a running Ptolemy instance.
pub struct PtolemyFeatureSource {
    base: String,
    client: reqwest::Client,
}

impl PtolemyFeatureSource {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            // reqwest sends Authorization again to a redirect on the same host and port
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("reqwest client"),
        }
    }

    /// Build from `PTOLEMY_URL`, defaulting to the in-network address.
    pub fn from_env() -> Self {
        let base =
            std::env::var("PTOLEMY_URL").unwrap_or_else(|_| "http://ptolemy:3000".to_string());
        Self::new(base)
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        caller: &Caller,
    ) -> Result<reqwest::Response, SourceError> {
        let request = match caller {
            Caller::Anonymous => request,
            Caller::Bearer(bearer) => request.header(AUTHORIZATION, bearer),
        };
        request
            .send()
            .await
            .map_err(|e| SourceError::Upstream(e.to_string()))
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        caller: &Caller,
        url: &str,
    ) -> Result<T, SourceError> {
        read_json(self.send(self.client.get(url), caller).await?).await
    }

    async fn datasets(&self, caller: &Caller) -> Result<Vec<DatasetDto>, SourceError> {
        self.get_json(caller, &format!("{}/api/v1/datasets", self.base))
            .await
    }

    async fn branch_id(&self, caller: &Caller, dataset_id: Uuid) -> Result<String, SourceError> {
        let url = format!("{}/api/v1/datasets/{dataset_id}/branches", self.base);
        let response = self.send(self.client.get(url), caller).await?;
        // ptolemy answers 404 to a dataset the caller may not read too
        if response.status() == StatusCode::NOT_FOUND {
            return Err(SourceError::NotFound(format!("dataset {dataset_id}")));
        }
        let branches: Vec<BranchDto> = read_json(response).await?;
        branches
            .iter()
            .find(|b| b.name == "main")
            .or_else(|| branches.first())
            .map(|b| b.id.clone())
            .ok_or_else(|| SourceError::NotFound(format!("branch for dataset {dataset_id}")))
    }

    async fn feature_page(&self, caller: &Caller, url: &str) -> Result<Vec<Feature>, SourceError> {
        let page: FeaturePageDto = self.get_json(caller, url).await?;
        Ok(page.features.into_iter().map(Feature::from).collect())
    }
}

#[async_trait]
impl FeatureSource for PtolemyFeatureSource {
    async fn accepts_token_of(&self, caller: &Caller) -> Result<bool, SourceError> {
        // ptolemy ignores an invalid JWT on public routes, /projects answers 401, or 403 to a valid tool token
        let url = format!("{}/api/v1/projects", self.base);
        let response = self.send(self.client.head(url), caller).await?;
        match response.status() {
            StatusCode::OK | StatusCode::FORBIDDEN => Ok(true),
            StatusCode::UNAUTHORIZED => Ok(false),
            status => Err(unexpected_status(status)),
        }
    }

    async fn collections(&self, caller: &Caller) -> Result<Vec<Collection>, SourceError> {
        Ok(self
            .datasets(caller)
            .await?
            .into_iter()
            .map(|d| Collection {
                id: d.id,
                title: d.name,
                geometry_type: d.geometry_type,
            })
            .collect())
    }

    async fn features(
        &self,
        caller: &Caller,
        layer: &str,
        query: &FeatureQuery,
    ) -> Result<Vec<Feature>, SourceError> {
        let dataset_id = parse_dataset_id(layer)?;
        let branch_id = self.branch_id(caller, dataset_id).await?;
        let mut url = format!(
            "{}/api/v1/ogc/collections/{dataset_id}/items?branch={branch_id}",
            self.base
        );
        if let Some(bbox) = &query.bbox {
            url.push_str(&format!(
                "&bbox={},{},{},{}",
                bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y
            ));
        }
        let mut features = Vec::new();
        loop {
            let page_limit = query.limit.map_or(PTOLEMY_PAGE, |limit| {
                PTOLEMY_PAGE.min(limit - features.len())
            });
            let page = self
                .feature_page(
                    caller,
                    &format!("{url}&limit={page_limit}&offset={}", features.len()),
                )
                .await?;
            let is_last = page.len() < PTOLEMY_PAGE;
            features.extend(page);
            if is_last || query.limit == Some(features.len()) {
                return Ok(features);
            }
        }
    }

    // the export endpoint has no id filter, so the lookup walks the branch a
    // page at a time
    async fn feature(
        &self,
        caller: &Caller,
        layer: &str,
        id: &str,
    ) -> Result<Option<Feature>, SourceError> {
        let dataset_id = parse_dataset_id(layer)?;
        let branch_id = self.branch_id(caller, dataset_id).await?;
        let mut offset = 0;
        loop {
            let url = format!(
                "{}/api/v1/branches/{branch_id}/export/geojson?limit={PTOLEMY_PAGE}&offset={offset}",
                self.base
            );
            let page = self.feature_page(caller, &url).await?;
            if let Some(found) = page.iter().find(|f| f.id.as_deref() == Some(id)) {
                return Ok(Some(found.clone()));
            }
            if page.len() < PTOLEMY_PAGE {
                return Ok(None);
            }
            offset += page.len();
        }
    }
}
