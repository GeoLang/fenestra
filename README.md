# Fenestra

[![CI](https://github.com/GeoLang/fenestra/actions/workflows/ci.yml/badge.svg)](https://github.com/GeoLang/fenestra/actions)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](LICENSE)

OGC services gateway for the GeoLang GIS stack, the GeoLang counterpart to GeoServer. It serves Ptolemy datasets over WMS, WFS, WMTS, OGC API Features and MVT vector tiles, and GeoTIFF files over WCS.

[Documentation](https://geolang.github.io/fenestra/) · [GitHub](https://github.com/GeoLang/fenestra)

## Features

- **WMS 1.3.0.** GetCapabilities, GetMap and GetFeatureInfo. Maps are rendered to PNG in EPSG:4326, CRS:84 or EPSG:3857, and any other CRS gets 400. With `VERSION=1.3.0` an EPSG:4326 `BBOX` is latitude first, and without it or with 1.1.1 it is longitude first. CRS:84 is always longitude first. Output is always PNG, and `FORMAT` and `STYLES` are parsed and ignored. There are no stored styles, so a styled GetMap has the SLD itself in `SLD_BODY`. An `SLD=<url>` parameter gets 400, and so does a `WIDTH` or `HEIGHT` of 0 or over 4096. The NamedLayer whose name matches the requested layer is used, otherwise the first one. An `SLD_BODY` that is not readable XML, has no Rule to draw, has text where a number belongs, has an unknown `WellKnownName`, has a color with a non-ASCII character, or has a `font-size`, `stroke-width` or point `Size` over 500 pixels gets 400. The background is `BGCOLOR` (`0xRRGGBB`, white by default), or transparent with `TRANSPARENT=TRUE`.
- **GetFeatureInfo.** `I` and `J` in 1.3.0, `X` and `Y` in 1.1.1, with the `BBOX` read as GetMap reads it. The answer is GeoJSON in longitude and latitude, each feature with a `layer` member, or `text/plain` with `INFO_FORMAT=text/plain`. A point or line is found up to 5 pixels from the pixel, or up to the edge of its symbol when that is larger, and a polygon only where the pixel is inside it. The nearest feature is first, and the last drawn of those at the same distance. With an `SLD_BODY`, only features a rule draws are found. `FEATURE_COUNT` is per layer, 1 by default and at most 100. Errors are WMS service exceptions, and a layer the caller may not read gets `LayerNotDefined`, as an absent one does.
- **WFS 2.0.0 KVP.** GetCapabilities, DescribeFeatureType, and GetFeature with bbox filtering, `COUNT`/`STARTINDEX` paging and `RESULTTYPE=hits`. A `BBOX` ending in `urn:ogc:def:crs:EPSG::4326` is latitude first, and one with no CRS or with `EPSG:4326` is longitude first. Features come back as GeoJSON. An `OUTPUTFORMAT` other than `application/json` or its aliases, or an `SRSNAME` other than EPSG:4326, gets an OWS ExceptionReport. DescribeFeatureType reads property names and types off the first feature of each collection, so a collection with mixed properties is described by that one feature.
- **WMTS 1.0.0.** GetCapabilities and GetTile, KVP and RESTful, on WebMercatorQuad. Capabilities list levels 0 to 18, and GetTile serves up to 24. A `TILEMATRIX` that is not a level, or a row or column outside it, gets 400. Tiles go through the WMS render path unstyled, on a transparent background.
- **WCS 2.0.1, KVP, with the Scaling and CRS extensions.** GetCapabilities, DescribeCoverage, and GetCoverage returned as GeoTIFF. Each GeoTIFF file in `COVERAGE_DIR` is one coverage, and its id is the file stem. The first band is served as float64, with the nodata value of the file, or NaN when it has none. A file without a CRS geokey is declared EPSG:4326, and one whose CRS has no EPSG code gets 500.
  - `SCALEFACTOR`, `SCALEAXES`, `SCALESIZE` and `SCALEEXTENT` set the size of the answer over the same extent, one of them per request. A factor above 1 gives more cells.
  - `OUTPUTCRS` reprojects and `SUBSETTINGCRS` is the CRS of the `SUBSET` values, and of the answer when there is no `OUTPUTCRS`. Capabilities list the CRSs, every two-dimensional geographic and projected CRS of the EPSG registry without a westing axis, 7,899 of them, so the document is about 750 KB. With both a scaling and `OUTPUTCRS`, the scaling applies to the reprojected grid.
  - Cells are resampled by nearest neighbour, so no value is computed from nodata, and cells outside the coverage are nodata. `INTERPOLATION` gets 400. A scaled or reprojected answer has at most 16,777,216 cells, and a larger one gets 400.
- **OGC API Features.** Landing page, conformance, collections, queryables, items with bbox, `datetime` and CQL2 filtering and pagination, single features at `items/{featureId}`, and the OpenAPI 3.0 document at `/ogc/api`. An items page links `self`, `collection` and whichever of `next` and `prev` exist, each carrying the request's `limit`, `bbox`, `datetime` and `filter`. The single-item route pages through Ptolemy's GeoJSON export 10,000 rows at a time, so a missing id costs one request per 10,000 features. Read only.
- **CQL2 filters.** `filter` with `filter-lang=cql2-text`, the default, or `cql2-json`. Ptolemy evaluates the filter, and `bbox`, `datetime` and `filter` must all match.
  - Supported: `AND`, `OR`, `NOT`, `=`, `<>`, `<`, `>`, `<=`, `>=`, `LIKE`, `BETWEEN`, `IN`, `IS NULL`, and `S_INTERSECTS`, `S_WITHIN` and `S_CONTAINS` on the `geometry` property, in longitude and latitude. The property is the left operand and a literal the right one.
  - Everything else gets 400: `DATE()` and `TIMESTAMP()`, functions, arithmetic, `CASEI`, and temporal and array predicates. So the conformance document lists the Part 3 filter classes and no CQL2 class, since Basic CQL2 requires date and timestamp literals.
  - Queryables are the fields of the dataset's schema in Ptolemy, or the properties of its first feature when there is no schema. A property that is not listed can be used too, and is null on features without it.
  - `datetime` is matched against the valid time of features. With a `filter` as well, Fenestra fetches both answers from Ptolemy and keeps the features in both.
- **Vector tiles.** `/ogc/collections/{id}/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}` returns MVT with one layer named by the collection id, features in web mercator at a 4096 extent. Tiles are unclipped and unsimplified: a feature that touches the tile is encoded whole. A GeometryCollection becomes one feature per part. Polygon rings are rewound to the winding the MVT spec requires, whatever winding the source data has. Properties that are not a string, number or boolean are dropped, and so is any feature id that is not a number.
- **Capabilities documents.** WMS, WFS, WMTS and WCS each declare their namespace and `xsi:schemaLocation` and build every OnlineResource from `FENESTRA_PUBLIC_URL`. Each layer carries the extent of its own features, or the world extent when it has none. When Ptolemy cannot be read they answer 502. WFS lists its operations and the conformance classes the server implements in `ows:OperationsMetadata`. GDAL's WFS, WMS and WMTS drivers read them: `ogrinfo -ro -so "WFS:http://localhost:8080/wfs"`, `gdalinfo "WMS:http://localhost:8080/wms?"` and `gdalinfo "WMTS:http://localhost:8080/wmts?request=GetCapabilities"`.
- **Rendering.** CPU rendering with tiny-skia. A GPU backend (Vello/wgpu) sits behind the `vello` feature of `fenestra-core`, is off in the `fenestra` binary and is experimental.
- **SLD/SE styling.** Parses NamedLayer, Rules, filters (property comparisons, ranges, `ElseFilter`), scale denominators, and the Point, Line, Polygon and Text symbolizers with Fill, Stroke, Graphic and Mark. Every rule that matches a feature draws, every symbolizer in document order, one FeatureTypeStyle after the other. Scale denominators count an EPSG:4326 degree as 111,319.49 m. A polygon with no Fill or no Stroke is drawn without that part. `stroke-dasharray` and `stroke-dashoffset` are drawn on lines, polygon outlines and mark outlines, in pixels. Marks are `square` (the default), `circle`, `triangle`, `star`, `cross` or `x`, with the outlines GeoServer uses, and `Rotation` is clockwise in degrees. Any other `WellKnownName` gets 400. `ExternalGraphic` is ignored. Labels use the bundled Caladea font, and `font-family` is parsed and unused.
- **SLD to symbology.** `POST /sld/symbology` converts a style into the viewer's graduated, categorized or rule-based symbology and lists every SLD construct that shape cannot carry instead of approximating it.

Fenestra is not tuned for production. Every WMS request, WMTS tile, GetFeature and capabilities document re-fetches its features from Ptolemy with no cache, 10,000 per request. A request with a bbox fetches what intersects it, and any other fetches the whole layer. There is no feature cap, rate limit or upstream timeout.

A layer name or collection id is the id of a Ptolemy dataset, and its title is the dataset's name. Dataset names repeat across creators, so a request by name gets no data. WFS type names are the id after `dataset-`, because XML names cannot start with a digit, and `TYPENAMES` takes the id with or without it. The NamedLayer of an SLD document is matched to the id too. Ptolemy matches the bbox, so Fenestra needs a Ptolemy from 2026-12-17 or later, where items pages are in feature id order. Features come from the dataset's `main` branch, or its first branch when there is no `main`. Elevations are dropped, and an empty point is served with a null geometry. Fenestra runs as part of viewtopia's `docker-compose.platform.yml`, and tagged releases publish `ghcr.io/geolang/fenestra`.

## Private datasets

Fenestra sends the credential of each request on to Ptolemy, and Ptolemy decides what that caller may read. A request without one gets the public datasets. Fenestra has no credential of its own. Capabilities, DescribeFeatureType and the collection list include only what the caller may read, and a private dataset the caller may not read gets the same answer as an id that does not exist.

The credential is a platform JWT or a Ptolemy API key (`ptk_...`), in the `Authorization` header as either of:

- `Authorization: Bearer <credential>`
- HTTP Basic, with any user name and the credential as the password

A credential in the query string or in any other header is ignored. An `Authorization` header that cannot be read, or whose credential is expired, revoked or badly signed, gets 401, on public datasets too. Each request with a credential costs one more request to Ptolemy for that check, and answers 502 when Ptolemy cannot be reached. Answers to a request with a credential have `Cache-Control: private, no-store`.

An API key reads the private datasets granted to its subject, `apikey:<row id>`, and a key with the `admin` role reads every dataset. See [Ptolemy's access control](https://github.com/GeoLang/ptolemy/blob/master/docs/reference.md#access-control).

In QGIS, create an authentication configuration and select it on the WMS, WMTS, WFS or OGC API Features connection. Use method Basic authentication with any user name and the key as the password, or method API Header with `Authorization` set to `Bearer <key>`.

Coverages served over WCS are files in `COVERAGE_DIR`, not Ptolemy datasets, so they have no per-caller access. `FENESTRA_JWT_SECRET` closes the whole server, WCS included, to requests without a platform JWT that has a role. API keys are refused when it is set.

## Usage

Start a local [Ptolemy](https://github.com/GeoLang/ptolemy#quick-start)
with a dataset. Point Fenestra at it from the Fenestra checkout:

```sh
PTOLEMY_URL=http://127.0.0.1:3000 cargo run --release -p fenestra-cli -- serve --host 127.0.0.1 --port 8080
```

In another terminal, list the public datasets, then query one by its `id`:

```sh
curl -fsS http://127.0.0.1:8080/ogc/collections
curl -fsS 'http://127.0.0.1:8080/wfs?SERVICE=WFS&REQUEST=GetFeature&TYPENAMES=<id>&COUNT=10'
```

With the binary installed, use `fenestra serve` in place of `cargo run`.
`fenestra config` prints the built-in defaults as JSON.

### Endpoints

- `GET /health`: health check
- `GET /healthz`, `GET /readyz`: liveness and readiness probes
- `GET /metrics`: Prometheus metrics
- `GET /wms?SERVICE=WMS&REQUEST=GetCapabilities`
- `GET /wms?SERVICE=WMS&REQUEST=GetMap&LAYERS=...&BBOX=...&WIDTH=256&HEIGHT=256&FORMAT=image/png`
- `GET /wms?SERVICE=WMS&REQUEST=GetMap&LAYERS=...&SLD_BODY=<url-encoded SLD>`: the map in the style of that document
- `GET /wms?SERVICE=WMS&VERSION=1.3.0&REQUEST=GetFeatureInfo&LAYERS=...&QUERY_LAYERS=...&CRS=...&BBOX=...&WIDTH=256&HEIGHT=256&I=128&J=128&INFO_FORMAT=application/json`
- `GET /wfs?SERVICE=WFS&REQUEST=GetCapabilities`
- `GET /wfs?SERVICE=WFS&REQUEST=DescribeFeatureType&TYPENAMES=<id>`: every feature type when `TYPENAMES` is omitted
- `GET /wfs?SERVICE=WFS&REQUEST=GetFeature&TYPENAMES=<id>&COUNT=10&STARTINDEX=20`
- `GET /wfs?SERVICE=WFS&REQUEST=GetFeature&TYPENAMES=<id>&RESULTTYPE=hits`: match count only
- `GET /wmts?SERVICE=WMTS&REQUEST=GetCapabilities`
- `GET /wmts?SERVICE=WMTS&REQUEST=GetTile&LAYER=...&TILEMATRIX=...&TILEROW=0&TILECOL=0`
- `GET /wmts/{layer}/{tileMatrixSet}/{tileMatrix}/{tileRow}/{tileCol}.png`: `.png` is optional, and the tile matrix set segment is not checked
- `GET /wcs?SERVICE=WCS&REQUEST=GetCapabilities`
- `GET /wcs?SERVICE=WCS&REQUEST=DescribeCoverage&COVERAGEID=dem`
- `GET /wcs?SERVICE=WCS&REQUEST=GetCoverage&COVERAGEID=dem&SUBSET=x(10.5,11.5)&SUBSET=y(49,50)`
- `GET /wcs?SERVICE=WCS&REQUEST=GetCoverage&COVERAGEID=dem&SCALESIZE=x(512),y(512)&OUTPUTCRS=http://www.opengis.net/def/crs/EPSG/0/3857`
- `GET /ogc/`: landing page
- `GET /ogc/api`: OpenAPI 3.0 document
- `GET /ogc/conformance`
- `GET /ogc/collections`
- `GET /ogc/collections/{id}`
- `GET /ogc/collections/{id}/queryables`: JSON Schema of the properties a filter can use
- `GET /ogc/collections/{id}/items`: `bbox`, `datetime`, `filter`, `filter-lang`, `filter-crs` (CRS84 only), `limit` (default 10) and `offset`
- `GET /ogc/collections/{id}/items?filter=rent%20%3E%205000%20AND%20city%20LIKE%20'Mon%25'`
- `GET /ogc/collections/{id}/items/{featureId}`
- `GET /ogc/collections/{id}/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}`: MVT, `tileMatrix` up to 24
- `POST /sld/symbology`: SLD document in the body, symbology JSON out. `?layer=` and `?style=` pick one of several in the document

### Environment

| Variable | Default | Purpose |
|---|---|---|
| `PTOLEMY_URL` | `http://ptolemy:3000` | feature source |
| `COVERAGE_DIR` | `coverages` | GeoTIFF coverages for WCS |
| `FENESTRA_JWT_SECRET` | unset (a request needs no token) | with it, every request needs a platform JWT signed with this secret, which must be the same as Ptolemy's `PLATFORM_JWT_SECRET`. At least 32 bytes. The server refuses to start when it is blank or shorter. Health, probes and metrics stay public |
| `FENESTRA_PUBLIC_URL` | `http://<host>:<port>` | externally reachable base URL, path prefix included, for every capabilities document and OGC API link. Set it behind a reverse proxy |

## Crates

- `fenestra-core`: OGC protocol implementations (WMS, WFS, WMTS, WCS, OGC API, SLD), the renderer, and the GeoJSON to MVT feature conversion. Vector tiles are encoded by `jung-mvt` from [jung](https://github.com/GeoLang/jung)
- `fenestra-cli`: the `fenestra` binary and HTTP server
- `fenestra-sld-wasm`: the conversion of `POST /sld/symbology` for the browser. [ViewTopia](https://github.com/GeoLang/viewtopia) reads SLD files with it

## License

AGPL-3.0-or-later, see [LICENSE](LICENSE).

Copyright (C) 2026 Grok Image Compression Inc.
