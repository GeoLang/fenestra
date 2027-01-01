# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added

- 2026-12-31: `fenestra-sld-wasm`, the SLD to symbology conversion for the browser. ViewTopia reads SLD files with it.

### Changed

- 2026-12-31: errors about a request give the reason only, without `invalid request:` before it.

### Fixed

- 2026-12-31: a `PropertyIsBetween` whose bound is `inf` or `NaN` is listed as not carried. It gave a class break without a number.

## [0.5.0] - 2026-12-24

### Added

- 2026-12-23: WMS GetFeatureInfo for 1.3.0 and 1.1.1, as GeoJSON or text.
- 2026-12-23: `datetime`, `filter`, `filter-lang` and `filter-crs` on OGC API items,
  and `/ogc/collections/{id}/queryables`. Ptolemy evaluates the filters.
- 2026-12-23: the WCS scaling and CRS extensions, resampled by nearest neighbour.

### Fixed

- 2026-12-23: an SLD color with a non-ASCII character gets 400. It crashed the request.

### Security

- 2026-12-23: an SLD `font-size`, `stroke-width` or point `Size` over 500 pixels gets 400.

### Changed

- 2026-12-23: WCS answers carry the nodata value of the file. A coverage whose CRS has
  no EPSG code answers 500, where it had a wrong code.
- 2026-12-23: layers and collections are identified by Ptolemy dataset id, with the
  dataset name as their title. Two datasets with one name are both served. Requests
  by dataset name no longer work.
- 2026-12-23: WFS type names are `dataset-<id>`, because an XML name cannot start
  with a digit.

## [0.4.0] - 2026-12-22

### Added

- 2026-12-22: private Ptolemy datasets are served to callers who may read them,
  over WMS, WFS, WMTS, OGC API Features and MVT. The JWT or API key of a request
  is sent on to Ptolemy, as a bearer token or as the password of HTTP Basic. An
  `Authorization` header with a bad credential answers 401, on public data too.

## [0.3.0] - 2026-12-22

### Security

- 2026-12-22: the server refuses to start when `FENESTRA_JWT_SECRET` is set but
  blank or under 32 bytes. `docker-compose.yml` reads the variable and falls back
  to a development secret of 35 bytes, its old one had 23.
- 2026-12-17: WMS GetMap answers 400 to an `SLD=<url>` parameter, where it
  fetched any address from inside the server's network. Send the document in
  `SLD_BODY`.
- 2026-12-17: WMS GetMap answers 400 when `WIDTH` or `HEIGHT` is over 4096.

### Fixed

- 2026-12-21: SLD dash patterns, mark shapes and mark rotation are drawn, where
  every line was solid and every mark a circle. An unknown `WellKnownName` or a
  negative dash length answers 400, and a mark without a name is a square.
- 2026-12-17: layers with more than 10,000 features are served whole. Maps,
  tiles, WFS, items and layer extents used the first 10,000 by id, and
  `numberMatched` was 10000. Needs a Ptolemy from 2026-12-17 or later.
- 2026-12-17: a polygon or line with no vertex inside the view is drawn and
  returned. It disappeared when zoomed in. A point symbol just outside a WMS
  image or WMTS tile is no longer cut at the edge.
- 2026-12-17: WMS 1.3.0 reads an EPSG:4326 `BBOX` latitude first, where a client
  that follows the standard got a blank image. The WFS `BBOX` is read in the CRS
  it names, which was ignored. A WMS or WFS CRS other than 4326, CRS84 or 3857
  answers 400, and so does a WFS `BBOX` that is not four numbers.
- 2026-12-17: styled maps leave polygon holes empty, apply `fill-opacity` and
  `stroke-opacity`, and draw no fill or outline the SLD does not have. Holes
  were filled, opacity was ignored, and a fill-only polygon had a black outline.
- 2026-12-17: every SLD rule that matches a feature is drawn, so a style with
  one rule for the fill and one for the label shows both. Scale limits work in
  EPSG:4326, where `MinScaleDenominator` rules never drew. `R&amp;D` in a filter
  matches `R&D`, and rules inside XML comments are skipped.
- 2026-12-17: an `SLD_BODY` that cannot be read, an items `bbox` that is not
  four numbers, and a `TILEMATRIX`, `TILEROW` or `TILECOL` outside the grid
  answer 400. They were ignored, and a bad `TILEMATRIX` gave the whole world
  tile. Capabilities answer 502 when Ptolemy cannot be read, in place of a list
  of empty layers.
- 2026-12-17: WMTS tiles and WMS maps with `TRANSPARENT=TRUE` no longer hide the
  map under them with white. `BGCOLOR` is read. WFS and OGC API collections no
  longer list EPSG:3857, which neither could return.
- 2026-12-17: one feature with elevations, a GeometryCollection or an empty
  point no longer makes every request for its layer answer 502.

### Changed

- 2026-12-01: CPU labels are drawn with `jung-core`'s `FontFace` in place of
  `fontdue`, whose font reader `ttf-parser` RUSTSEC-2026-0192 marks
  unmaintained. Label glyph pixels differ slightly from before.
  `jung-core`, `jung-style` and `jung-vello` follow jung `master` instead of
  tag `v0.1.0`, and `jung-core` is no longer behind the `vello` feature.
- 2026-12-01: the WFS `resultType=hits` `timeStamp` is made with `jiff` in
  place of `chrono`, which RUSTSEC-2026-0543 flags. The text is unchanged,
  `+00:00` with 0, 3, 6 or 9 fraction digits.
- 2026-11-26: vector tiles are encoded by `jung-mvt`, a git dependency on jung
  `master`. `fenestra-core::mvt` keeps only the GeoJSON conversions, as the
  free functions `mvt_geometry`, `mvt_feature` and `mvt_value`. `encode_tile`,
  the `Mvt*` types, `DEFAULT_EXTENT` and `MVT_MEDIA_TYPE` come from `jung_mvt`.
- 2026-11-04: JWT checks come from the shared `platform-auth` crate. `FENESTRA_JWT_SECRET` is read once at startup instead of on every request. Requests now get 401 for a token with an empty `sub`, a `token_use`, `agora_use` or `geolang_use` claim with any value including JSON null, a non-string `aud`, or a `name` that is a number, boolean, array or object, and for every token when the secret is set but empty or only whitespace.
- 2026-11-04: `ci.yml` and `release.yml` call the reusable workflows in `GeoLang/.github`.
- 2026-09-02: `terrano-core` pinned at git tag `v0.2.0`, up from `v0.1.0`. The WCS coverage path still reads single-band float64 through `read_geotiff`.

### Removed

- 2026-09-02: the `fenestra-core::processes` module. It held OGC API Processes
  request, job and process description types plus two built-in process
  descriptions, and no endpoint or crate ever called them.
- 2026-09-02: the `fenestra-inspire`, `fenestra-geofence`, `fenestra-printing`
  and `fenestra-cascade` crates, all stubs that the server never depended on,
  and with them the `fenestra-core::plugin` module whose `Plugin` trait and
  registry they were the only implementors of.

### Fixed

- 2026-12-01: the GPU backend draws TextSymbolizer labels in the bundled
  Caladea. It drew no text before.
- 2026-12-01: a WMS image whose width is not a multiple of 64 renders on the
  GPU, where wgpu refused the readback copy because each row was not padded to
  256 bytes.
- 2026-11-26: vector tile polygons follow the MVT winding rule, exterior rings
  with positive area and holes with negative area in tile coordinates. Rings
  were written in the source winding, so RFC 7946 GeoJSON came out reversed and
  spec-strict readers, `jung-mvt`'s decoder among them, read each hole as a
  separate polygon. MultiPolygon parts also stay separate polygons now instead
  of being flattened into one ring list. Properties are written in key order,
  so the same features always give the same tile bytes.
- 2026-11-26: integer feature properties in vector tiles are written as
  `sint_value`. They were zigzag-encoded into `int_value`, so MVT readers
  showed 4 as 8 and -1 as 1.
- 2026-11-05: a `FENESTRA_JWT_SECRET` that is set but not valid UTF-8 stops the
  server at startup with an error naming the variable. It used to count as
  unset, which turned auth off.
- 2026-08-28: SLD GetMap draws TextSymbolizer labels and every symbolizer in a
  rule, in document order.

- 2026-08-21: GetMap and GetFeature helpers return `Response` directly.
  Clippy `result_large_err` failed CI after they were extracted as
  `Result<T, Response>`.

- README SLD rendering limits: filters and scale bounds are applied.
- Honest docs (2026-08-14): the README no longer lists MVT encoding as a server
  feature, it is an unwired `fenestra-core` module and is now noted as such. The
  docs page drops the unmeasured "∞ concurrent req" and "<1ms capability gen"
  stats and gains the WMTS, WCS, rendering, SLD and OGC API Features cards it
  was missing.

### Added

- 2026-08-30: OGC API Features reaches the core conformance class it declares.
  `GET /ogc/collections/{id}/items/{featureId}` returns one feature, `/ogc/api`
  serves the OpenAPI 3.0 document the landing page already advertised as
  `service-desc`, and collection, items and feature responses carry `links`
  (`self`, `collection`, and the `next`/`prev` pages that exist, each keeping
  the request's `limit` and `bbox`). Items and features are served as
  `application/geo+json`.
- 2026-08-30: vector tiles.
  `GET /ogc/collections/{id}/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}`
  encodes a collection's features through the `fenestra-core` MVT encoder,
  which until now no endpoint called.
- 2026-08-25: client-consumable capabilities. WMS, WFS, WMTS and WCS declare
  their namespace and `xsi:schemaLocation`, every OnlineResource comes from
  `FENESTRA_PUBLIC_URL`, and each layer carries the extent of its own features
  in the form its document requires. WFS gains `ows:OperationsMetadata`,
  per-FeatureType `DefaultCRS`/`OtherCRS`, DescribeFeatureType, `STARTINDEX`
  and `RESULTTYPE=hits`. WMTS layers gain the Style, Format and
  `ows:WGS84BoundingBox` clients need. GDAL 3.11 reads all three.
- SLD filter parsing: property comparisons, `PropertyIsBetween` and `ElseFilter`.
- `POST /sld/symbology`, converting an SLD style into the viewer's symbology JSON and reporting every construct that shape cannot carry.

## [0.1.0] - 2026-05-30

### Added

- Initial release.
