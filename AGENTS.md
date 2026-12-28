# AGENTS.md

This file is for whoever changes the code, human or agent. The README explains how to *use* rustile; this file explains how it works inside and how to work on it.

Open work is tracked in local, git-ignored plan files under `.agents/plans/` (`roadmap.md` for everything, `streets.md` for the street layers). They may be missing in a fresh clone.

## What rustile is

rustile is a vector tile generator written in Rust, in the same family as Planetiler or Tilemaker. It turns OpenStreetMap (OSM) data into map tiles that a web map such as MapLibre can draw. It ships as one binary (`rustile`), and it is used like this:

1. You give it an OSM extract (a `.osm.pbf` file, e.g. Romania from Geofabrik, or the whole planet), plus optional shapefiles for the ocean, the low-zoom world map and time zones.
2. It **builds** one archive file containing every tile, for every zoom level, ready to serve.
3. A tile server (we use Martin) serves that archive, and a map in the browser draws it.

The tiles follow the [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 schema, a published list of layers and attributes (roads, buildings, water, labels…), plus ten layers of our own (`physical_labels`, `bathymetry`, `land_cover`, `timezones`, and `piste_*` and `golf_*` for ski areas and golf courses). With `--streets`, eleven more layers at z15 draw every street lane by lane: lanes, sidewalks, bike and bus lanes, markings, crossings, arrows, bridges and tunnels. With `--indoor`, five more at z15 hold the interiors of buildings, floor by floor.

rustile is modelled on [Planetiler](https://github.com/onthegomap/planetiler), which is the reference for both behaviour and benchmarks. Its sister project [rustroute](../rustroute) is a routing engine on the same OSM data: it draws its routes inside the lanes that rustile's street layers draw, and reads street cross-sections with a copy of rustile's parser.

What matters most, in order:

1. **Speed and predictable memory.** A build has to scale from a city to the planet (the planet takes about 21 minutes on 16 cores and 64 GB) without running out of memory.
2. **MLT first.** MapLibre Tiles is the default tile format; MVT is the fallback.
3. **Correct, deterministic output.** The same input and settings give a byte-identical archive.

## Getting started

You need [mise](https://mise.jdx.dev/); it installs Rust, taplo and cargo-deny at the versions the project expects. Downloading data also needs `curl` and `unzip`, and serving tiles needs Docker.

```sh
mise install                 # install the tools
mise run build:monaco        # download Monaco (tiny) and build it as MLT and MVT into data/out/
mise run serve               # Martin on :3000 and the viewer on :8080
mise run check               # what CI runs: formatting, lints, dependency audit, tests
```

Open <http://localhost:8080/?source=monaco> to see the tiles. Martin picks up new and rebuilt archives in `data/out/` without a restart.

For real work use Romania, which builds in about 10 seconds:

```sh
mise run build:romania       # downloads Romania, the water polygons, Natural Earth and time zones first
```

To build the street layers (what rustroute's viewer draws on):

```sh
cargo build --release
target/release/rustile build --osm data/in/romania.osm.pbf --streets -o data/out/streets.mbtiles
```

The bridge and tunnel viewer for the street layers lives in `viewer/structures` (`mise run structures`, on `:5184`); its README explains how to start the Martin instance it needs.

## Glossary

**Map and tile terms**

- **Tile.** One square piece of the map at one zoom level, addressed as `z/x/y`. At zoom 0 one tile covers the world; each zoom splits every tile into four.
- **Vector tile.** A tile that holds geometry and attributes (not pixels); the browser styles and draws it.
- **MLT, MVT.** The two vector tile formats. MLT (MapLibre Tiles) is newer and column-oriented; MVT (Mapbox Vector Tiles) is the long-standing standard.
- **Archive.** One file holding all tiles. **PMTiles** is a single static file with tiles in Hilbert order; **MBTiles** is an SQLite database.
- **Extent.** The integer grid inside a tile: 4096 units per side for normal layers, 8192 for the street layers. Geometry is rounded (**quantized**) to it.
- **Buffer.** Extra margin drawn around each tile so lines and labels don't break at tile edges.
- **Layer.** A named group of features in a tile, e.g. `streets` or `buildings`. Each has fixed **columns** (attributes).
- **Shortbread.** The published tile schema we implement: which layers exist, which features go in them, at which zooms, with which attributes.
- **Martin.** The tile server that serves our archives over HTTP.

**OSM terms**

- **Node, way, relation.** OSM's building blocks: a point, a line through nodes, and a group of other elements (a multipolygon is a relation).
- **Tags.** Key/value pairs on OSM elements, e.g. `highway=primary`, `building=yes`, `lanes=3`.
- **Multipolygon.** A relation building an area from several ways (outer rings and holes).
- **Element.** A node, way or relation.

**rustile terms**

- **Profile.** The code that decides, per OSM element, which features to emit into which layers with which attributes (the `Profile` trait). The Shortbread profile is the only one.
- **Source feature.** One input element as the profile sees it: tags, kind, parent relations and geometry built on demand.
- **Node store.** Where node coordinates are kept so ways can look them up: sorted, dense or packed (see Knowledge).
- **Pass.** One read through the PBF. A build makes three: nodes and relations, ways, then area relations (`--indoor` adds a fourth, for buildings).
- **World coordinates.** Web Mercator normalised to 0..1 in both axes, y pointing south. Geometry is in world coordinates until it is cut into tiles.
- **Render.** Turning world geometry into tile pieces for one zoom: simplify, clip with the buffer, quantize.
- **Simplify.** Removing points that don't change the shape at that zoom (within a **tolerance**).
- **Merge.** At low zooms, joining features with equal attributes into one (lines end to end, polygons unioned), which makes tiles much smaller.
- **Packed key.** The 64-bit sort key of a rendered feature: tile id, layer and sort key. Sorting by it gives the archive's write order.
- **Spill.** Writing sorted chunks of features to disk when they don't fit the memory budget, then merging them back (an external sort).
- **Cross-section.** A street seen across its width, left to right: sidewalk, parking, bike lane, car lanes, bus lane…, built from tags by `rustile-streets/src/section.rs`.
- **Strip.** One element of a cross-section, e.g. one lane, with its width and offset from the OSM line.
- **Junction.** Where roads meet; the street layers trim road ends there and draw a joined surface with rounded corners.

## How a build works

```mermaid
flowchart TD
    pbf[(OSM PBF)] --> p1
    shp[(Shapefiles:<br/>water polygons, Natural Earth, time zones)] --> shapes

    subgraph read["Read (osm_source.rs, pipeline.rs)"]
        p1["Pass 1: nodes and kept relations<br/>builds the NodeStore"]
        p2["Pass 2: ways<br/>member ways spilled to disk"]
        p3["Pass 3: area relations<br/>multipolygons assembled"]
        shapes["Shape sources"]
        p1 --> p2 --> p3 --> shapes
    end

    p1 & p2 & p3 & shapes --> profile["Profile::process(&SourceFeature, &mut FeatureCollector)<br/>per element, many threads"]
    profile --> render["Renderer: for each zoom, rustile_geom::render<br/>simplify, clip with buffer, quantize to extent 4096"]
    render --> store["FeatureStore (spill or fjall)<br/>key = (tile id, layer, sort key), plus source key"]
    store --> runs["Sorted runs, cut into parts (ranges of tiles)<br/>each part read and merged by one thread"]
    runs --> merge["Per tile: merge layers (Profile::merge),<br/>size filter after merging"]
    merge --> encode["TileEncoder: MLT or MVT"]
    encode --> archive[("Archive: PMTiles or MBTiles<br/>written to .part, then renamed")]
```

**1. Read.** The PBF is read three times, each time decoding blocks in parallel. Pass 1 stores every node's coordinates in the node store and hands tagged nodes to the profile. Pass 2 hands ways to the profile, and writes the node lists of ways that relations will need to disk. Pass 3 assembles area relations (multipolygons) from those ways. Then the shapefile sources (ocean, Natural Earth, time zones) are read.

**2. Profile.** For every element, `Profile::process` decides what to emit. It runs on many threads and must depend only on that element, which keeps the output deterministic. Geometry is only built when the profile emits something, so ignored elements never pay for node lookups.

**3. Render.** Each emitted feature is cut into tiles for every zoom it appears at: simplified, clipped with a buffer, quantized to the tile grid.

**4. Sort.** Every tile piece gets a packed key and goes into the feature store, which sorts in memory and spills sorted runs to disk when the budget is full.

**5. Merge and encode.** The sorted runs are cut into parts, ranges of whole tiles, and each part is read, merged and encoded on its own by a worker thread. For each tile, features with equal attributes are merged (at z14 and below, per layer), tiny features dropped, and the tile encoded as MLT or MVT.

**6. Write.** One thread writes the finished parts in tile order into the archive, written to `<output>.part` and renamed at the end, so Martin never opens a half-written file.

**Streets.** With `--streets`, an extra stage (`rustile-cli/src/streets.rs`) collects road ways and nodes during the same passes, sorts them on disk, splits them per z15 tile, and builds the street layers with `rustile-streets`: cross-sections from tags, strips offset from the centre line, trimmed and joined at junctions, plus markings, crossings, bridges and tunnels. Street geometry is in metres around a local frame and is written at extent 8192 without simplification.

## Where to start for common changes

- *A Shortbread feature is missing, in the wrong layer or at the wrong zoom:* `rustile-shortbread` (`areas.rs`, `lines.rs`, `points.rs`, `tables.rs`), with a test in its `tests.rs`.
- *Low-zoom tiles look broken or too big:* merging rules in `rustile-shortbread/src/lib.rs` (`merge`), and `rustile-geom` (`merge.rs`, `simplify.rs`, `clip.rs`).
- *The build is slow or uses too much memory:* `rustile-osm` (node stores, passes), `rustile-sort` (the external sort) and `rustile-cli/src/pipeline.rs`. Read Knowledge first.
- *Tiles fail to decode or are too large:* `rustile-mlt` and the MLT notes in Knowledge.
- *A street is drawn wrongly (lanes, widths, sidewalks):* `rustile-streets/src/section.rs`. If you change how cross-sections are read, change rustroute's copy too.
- *Lanes join wrongly at junctions:* `rustile-streets/src/junction.rs`. *A turn lane opens on the wrong side, or a motorway entry or exit looks wrong:* `lanes.rs`.
- *Markings, arrows, crossings:* `markings.rs`, `crossings.rs`. *Bridges and tunnels:* `structure.rs`, `bridge.rs`, `tunnel.rs`.

## Codebase structure

```
rustile/
├── crates/
│   ├── rustile-core/        the feature model, the Profile trait and tile math
│   ├── rustile-geom/        geometry: simplify, clip, quantize, merge
│   ├── rustile-osm/         PBF reading, node stores, multipolygons
│   ├── rustile-sort/        the external sort of rendered features
│   ├── rustile-mlt/         MLT and MVT encoding
│   ├── rustile-archive/     PMTiles and MBTiles
│   ├── rustile-sources/     shapefile sources (ocean, Natural Earth, time zones)
│   ├── rustile-shortbread/  the Shortbread profile
│   ├── rustile-streets/     the lane-level street layers
│   └── rustile-cli/         the `rustile` binary and the build pipeline
├── viewer/                  map styles and viewers for the archives
├── bench/                   benchmarks against Planetiler
├── docs/                    planet build results
├── compose.yaml             Martin and the viewer
├── Dockerfile               the static release image
└── data/                    git-ignored: in/ for downloads, out/ for archives, bench/
```

### `rustile-core`: the shared model

- **Feature model**
  - `source.rs`: `SourceFeature` (one element as the profile sees it), `ElementKind`, `RelationRef` and lazily built geometry.
  - `feature.rs`: `FeatureCollector` (what the profile emits into), `EmittedFeature`, `RenderedFeature` (a feature cut into one tile).
  - `value.rs`: attribute values.
- **Profiles and schema**
  - `profile.rs`: the `Profile` trait: layers, `process`, `merge`.
  - `schema.rs`: `LayerId`, `ColId`, `ColumnType`, `LayerSchema`. `LayerId` is a position in `Profile::layers()`, `ColId` a position in the layer's columns.
- **Tiles**
  - `tile.rs`: `TileCoord`, lon/lat to world coordinates, Hilbert `tile_id`.
  - `codec.rs`: the compact binary form of `RenderedFeature` used when spilling to disk.
- `progress.rs`: progress counters shared between worker threads and the reporter.

### `rustile-geom`: geometry

- `lib.rs`: `render` (world geometry → tile pieces for one zoom), `WorldGeom`, `RenderOptions`.
- `simplify.rs`: line and ring simplification.
- `clip.rs`: clipping to the tile rectangle plus buffer.
- `merge.rs`: merging within a tile: lines joined end to end, polygons unioned with `i_overlay`.
- `measure.rs`: lengths, areas, containment, label points.
- `mask.rs`: keeps paint (markings) inside surfaces after both are rounded to the tile grid.

### `rustile-osm`: reading OSM

- `lib.rs`: the parallel PBF reading passes.
- `nodes.rs`: `NodeStore`, node coordinates by id, in three layouts (sorted, dense, packed).
- `packed.rs`: the packed node store, delta-coded groups of 64 ids in a memory-mapped file.
- `members.rs`: node lists of ways that relations need, kept on disk between pass 2 and pass 3 (`MemberIndex`).
- `multipolygon.rs`: assembles rings and holes from member ways, nesting by containment rather than trusting roles.

### `rustile-sort`: the external sort

- `lib.rs`: `pack_key` and the `FeatureStore` interface.
- `spill.rs`: the default backend: in-memory chunks sorted in parallel, written as indexed runs, merged in independent parts.
- `fjall_store.rs`: the `--store fjall` backend on an LSM tree (slower; kept for comparison).

### `rustile-mlt`, `rustile-archive`, `rustile-sources`

- `rustile-mlt/src/lib.rs`: `TileEncoder`, one tile's features to MLT or MVT bytes through `mlt-core`.
- `rustile-archive/src/lib.rs`: archive writers chosen by file extension, written to `.part` and renamed. `mbtiles.rs`: the deduplicated MBTiles layout Planetiler writes and Martin reads. `read.rs`: reads every tile back for `inspect` and `diff`.
- `rustile-sources/src/lib.rs`: shapefiles: osmdata water polygons (EPSG:3857), Natural Earth and timezone-boundary-builder's time zones (both EPSG:4326). `importance.rs`: Nominatim's Wikipedia importance file.

### `rustile-shortbread`: the profile

- `lib.rs`: the layers (declared with the `layer!` macro), the `Profile` implementation and the `merge` rules per layer.
- `areas.rs`: polygon layers and the labels placed on them.
- `lines.rs`: line layers (streets, water lines, boundaries…).
- `points.rs`: point layers (POIs, places, addresses…).
- `sports.rs`: ski pistes and golf courses, the `piste_*` and `golf_*` layers.
- `importance.rs`: how important a POI or place is, from Wikipedia or its area.
- `tables.rs`: tag tables from the Shortbread spec.
- `natural_earth.rs`: the world at z0–5 from Natural Earth, and our `physical_labels` and `bathymetry` layers. (The `timezones` shapes are handled in `lib.rs`, like the ocean.)
- `indoor.rs`: `--indoor`: the five `indoor_*` layers, and how `level` values are read.
- `tests.rs`: profile behaviour per tag combination.

### `rustile-streets`: lane-level streets

All geometry here is in metres around a local frame, with positive offsets to the left.

- **Cross-sections**
  - `section.rs`: reads a way's tags into a cross-section, left to right looking along the way. rustroute has a copy; change both together.
  - `offset.rs`: parallel lines and flat-ended strips at an offset from the centre line.
- **Network and junctions**
  - `network.rs`: joins road segments by OSM node id into a network (a crossing at another level never makes a junction).
  - `divided.rs` aligns the axes of adjoining carriageways at a median or a short merge followed by a split.
  - `junction.rs`: trims road ends at a junction and joins them with smooth corners; carries strips (bike lanes, bus lanes) through.
  - `connectivity.rs` reads direct lane connections at one-way forks.
  - `lanes.rs`: lanes that come and go: which side a turn pocket opens on, and entry and exit lanes at motorway slip roads.
- **Paint and details**
  - `markings.rs`: lane lines, parking bays, lane arrows, stop bars.
  - `crossings.rs`: zebra crossings clipped to the asphalt between kerbs.
  - `parking.rs`: parking lot footprints.
- **Levels and structures**
  - `structure.rs`: vertical order of streets (OSM `layer`, tunnels without a tunnel tag) and the surface that goes with it.
  - `bridge.rs`: illustrative deck elevations for bridges.
  - `tunnel.rs`: open ramps between a tunnel mouth and the surface.
- `codec.rs`: byte encodings of street inputs so the stage can sort them on disk.
- `lib.rs`: `build`, the entry point, and the output types (`StreetPart`, `PartKind`, `StreetShapes`, …).
- `tests.rs`: geometry tests for all of the above.

### `rustile-cli`: the binary and the pipeline

- `main.rs`: the commands, defined with clap: `build`, `inspect`, `diff`.
- `pipeline.rs`: the build pipeline: read → profile → render → sort → encode → write, the `Renderer`, the render constants, checkpoint and resume, and the build fingerprint.
- `osm_source.rs`: the three OSM passes feeding the pipeline.
- `streets.rs`: the `--streets` stage: collects ways and nodes, straightens centre lines, splits per tile, emits the eleven street layers.
- `indoor.rs`: `--indoor`: holds the indoor features back until pass 4 knows which building each is in.
- `land_cover.rs`: `--land-cover`: copies the polygons of the VersaTiles land cover archive into the `land_cover` layer, tile by tile.
- `merge.rs`: low-zoom merging at encode time (`Profile::merge`).
- `inspect.rs`: decodes every tile and prints statistics.
- `diff.rs`: compares two archives layer by layer (e.g. against Planetiler).
- `progress.rs`: progress logs with time estimates.

### Outside the crates

- **`viewer/`**: `index.html` is a MapLibre GL JS 6.23.1 viewer for the archives Martin serves; `streets.json` and `colorful-streets.json` are styles for the street layers, with `arrows/` and `patterns/` sprites and `martin.yaml`; `structures/` is the 3D bridge and tunnel viewer (its own README).
- **`compose.yaml`**: Martin 2.1.0 on `:3000` and the viewer on `:8080`.
- **`bench/`**: `compare.sh`, `measure.sh` and `summary.sh` benchmark rustile against Planetiler in Docker.
- **`docs/planet/`**: planet build results and screenshots.
- **`.github/workflows/`**: `ci.yml` (`mise run check`), `bench.yml` (Romania against Planetiler on pushes to `master`), `docker.yml` (the image).

## Working on the code

### Making a change

1. Make the change, with a test next to the code (profile changes in `rustile-shortbread/src/tests.rs`, street geometry in `rustile-streets/src/tests.rs`).
2. Build Monaco or Romania and look at it in the viewer, before and after.
3. For performance changes, measure Romania before and after and check the output is byte-identical (see [Testing and checking](#testing-and-checking)).
4. `mise run fmt`, then `mise run check`.
5. Update the README if users see the change, and Knowledge below if you learned something worth keeping.
6. Commit or push only when asked, and branch first if you are on `master`.

### Code style

- **Lints are strict, and we fix them instead of silencing them.** Clippy `pedantic` is on for the whole workspace and CI fails on any warning. Also on: `unreachable_pub`, `missing_debug_implementations`, `unused_qualifications`, and `unsafe_op_in_unsafe_fn` is an error. Some numeric-cast and naming lints are allowed in the root `Cargo.toml`. If an `#[allow]` (or `#[expect]`) is truly needed, add a comment saying why.
- **Log with `tracing`, never print.** No `dbg!`, `todo!`, `print!` or `eprint!`. Use structured fields: `info!(elapsed = ?t.elapsed(), "sorted")`. The one exception is the report of `inspect` and `diff`, built into a string and printed once under `#[expect(clippy::print_stdout)]`.
- **Every `unsafe` block needs a `// SAFETY:` comment** (`undocumented_unsafe_blocks`).
- **Formatting** is `cargo fmt` (style edition 2024, width 100) and taplo for TOML. `mise run fmt` does both.
- **Keep APIs small.** Use `pub(crate)` inside `rustile-cli`; make things `pub` only when another crate needs them.
- **Comments explain why, not what.** Say what a thing is and why, in plain sentences, and the pitfall it avoids. Always state the units: world coordinates (0..1, y south), Web Mercator metres, local metres (streets), tile units, or pixels of a 256 px tile.
- **Dependencies.** Add them to `[workspace.dependencies]`, turn off default features you don't need, and keep `cargo deny check` green. Licenses are allow-listed in `deny.toml`, and sources must be crates.io.

### Determinism

The same input and settings must produce a byte-identical archive, whatever the thread count, store backend (`spill` or `fjall`) or node store. Several tests and checks rely on it. Never let output order depend on hash-map iteration, thread scheduling or an unstable sort of equal keys. For the same reason `Profile::process` must be a pure function of its element.

### Performance

- **Memory is bounded by design.** The sort spills to disk within `--sort-budget`; node stores are chosen to fit the input. Never collect a whole pass in memory.
- **Mind the page cache on big inputs.** Planet builds depend on the node store staying cached; see the drop-behind and `madvise` notes in Knowledge before touching file I/O.
- **Pay only for what is emitted.** Geometry is built lazily; keep it that way.
- **Measure performance changes.** Run Romania before and after (wall time and peak memory) and confirm the archive is byte-identical unless the change means to alter it. Record notable numbers in the commit message or the README. Reference figures are under Benchmarks in Knowledge.

### Shortbread behaviour

- Follow the [Shortbread 1.0 spec](https://shortbread-tiles.org/schema/1.0/) first, then Planetiler's `shortbread.yml` where the spec is silent.
- Deliberate deviations from Planetiler are listed in Knowledge. Don't "fix" them to match Planetiler.
- A change to profile output comes with a test in `rustile-shortbread/src/tests.rs` and, if it changes counts, a note from `rustile diff` against Planetiler.

### Commits and docs

- Commit subjects are one plain sentence describing the change. Add the milestone in parentheses when there is one, e.g. `(M7)`. The body holds the details, with numbers when relevant.
- In the README and plan files, each paragraph goes on one line (no hard wrapping).
- When a milestone item is done, remove it from its plan file. If something learned is worth keeping, add it to Knowledge.

## Testing and checking

```sh
mise run check     # fmt check, taplo, clippy -D warnings, cargo deny, cargo test --workspace (what CI runs)
mise run fmt       # format Rust and TOML
mise run fix       # apply clippy's fixes, then format
```

- **Unit tests** live next to the code (`#[cfg(test)]`), plus `tests.rs` modules in `rustile-shortbread` (profile behaviour per tag combination), `rustile-streets` (street geometry) and `rustile-osm`.
- **End-to-end:** `pipeline.rs` `monaco_mlt_and_mvt_agree` builds Monaco as MLT and MVT and checks that both decode to the same features. It **silently passes when `data/in/monaco.osm.pbf` is missing**, so run `mise run data:monaco` once locally. CI downloads it.
- **Byte identity:** build Romania (`mise run data:romania data:water`) before and after the change, then `cmp` the two `.pmtiles` files. Compare PMTiles, not MBTiles: SQLite files differ in layout even when the tiles are the same.
- **Street geometry across a country:** the fixtures only hold the places somebody reported. After changing `rustile-streets`, build Romania as MVT before and after and compare the changed z15 tiles: features per layer and kind (a crossing that vanished shows up here), overlap between the surfaces of roads on one level, and the asphalt and lane lines on both sides of each tile edge. Then look at the largest differences.
- **Look at it:** `mise run build:monaco` or `build:romania`, then `mise run serve`, and open <http://localhost:8080/?source=…>. Street layers are best checked in rustroute's viewer or `viewer/structures`.
- **Statistics:** `rustile inspect <archive>` gives tiles and bytes per zoom, features and bytes per layer, and the largest tiles.
- **Against Planetiler:** `mise run bench:romania` builds both, then `mise run diff:romania` compares layer summaries. Use a `--no-merge` build for comparable counts. The `bench.yml` workflow does the same on every push to `master` that touches the code.

## Working with rustroute

- rustroute's viewer draws routes on top of the street layers, served by a Martin on `:3001` from `data/out/streets.mbtiles`. After rebuilding the street tiles into a new file, swap it in and restart that Martin.
- `rustile-streets/src/section.rs` and rustroute's `section.rs` must read cross-sections the same way. Change both together and regenerate rustroute's `section-vectors.json` from rustile.
- `rustile-streets/src/lanes.rs` (which side a turn lane opens on, motorway entry and exit lanes) has a counterpart in rustroute's `lanes/streets.rs`, or routes leave the drawn lanes. Change both together.
- `divided.rs` (axes moved at medians and short merges) has a counterpart in rustroute's `lanes/divided.rs`, and the lane shares, tapers and trims of `junction.rs` have one in `lanes/joins.rs`. Change those together too.
- How a lane *looks* (widths, joins, markings) is fixed here; which lane a *route* uses is fixed in rustroute.

## Detailed notes by area

### Keys and render constants

- **Packed key** (`rustile_sort::pack_key`): `tile_id << 32 | layer << 24 | (sort_key + 2^23)`. The layer takes 8 bits and the sort key 24 (clamped).
  - Tile ids are PMTiles Hilbert ids, so sorting by key gives the PMTiles write order.
  - `MAX_ZOOM` is 15, because z15 ids are below 2^31.
- **Source key:** `(id << 2 | kind) << 8 | seq`, with kind Node 0, Way 1, Relation 2, Shape 3. `seq` is the feature's index among its element's features.
  - Shape sources get ranges of 2^32 ids each (`shape_ids(n)`): the two water polygon files, then the Natural Earth files in `SOURCES` order, then time zones.
  - Features with equal packed keys are sorted by it, which keeps the output deterministic.
- **Render constants** (`pipeline.rs`, in tile units, where 1 px = 16 units at extent 4096):

  | Constant | Value |
  |---|---|
  | Buffer | 4 px |
  | Tolerance | 0.1 px, or 0.0625 px at the max zoom |
  | Minimum size | 1 px, or 0.0625 px at the max zoom |

  Merged layers skip the size filter at render time. They are filtered after merging instead.
- **The constants scale with the layer's extent** (`LayerSchema::extent`): the indoor layers use 8192.
- **Street layers** use extent 8192 (about 0.1 m per unit at z15), are not simplified, and road centre lines are straightened by 0.25 m before lanes are built.

## Knowledge

Things learned the hard way. Check here before redoing an experiment.

### MLT and encoding

- **Martin rejects gzipped MLT,** so MLT tiles are stored uncompressed. Compare sizes using what an HTTP server would send (`inspect` reports gzip per zoom), not raw archive bytes. MVT tiles are gzipped.
- **Shared string dictionaries (`--mlt-shared-dict`) stay off by default.** `mlt-core` 0.26 writes non-nullable struct fields that GL JS 5.x rejects. GL JS 6.19 decodes them, but they make Romania 0.1% larger.
- **Encoder targets:** `web` (the default) wins once gzipped. `native` and `min-size` are smaller raw but larger with gzip. `fast` is byte-identical to `web`.
- **Ideas that did not pay:**
  - reordering features in a layer (by attributes or Morton order): under 1%, and it breaks draw order;
  - `vertex_sort`: +0.9% with gzip, and it can reverse lines.
- **Vertex streams dominate tile size,** at about 2 bytes per vertex. v1 has no cheaper vertex encoding.
- **Martin needs 2.1.0 or newer to serve MLT from MBTiles.** 1.16 misread the MLT layer length varint and served the tiles as MVT.

### Sorting, storage and memory

- **Spill sort is the default.** 4 MiB writer buffers fill 256 MiB chunks, each chunk is sorted in parallel into a run, and the runs are merged. Each feature is written once and read once.
  - `--sort-budget` defaults to the size of the OSM input, between 256 MiB and 1/8 of RAM (at most 3 GiB). On Romania (320 MiB instead of 3 GiB, 16 cores, NVMe) peak memory went from 3.0 to 2.5 GiB for 0.2 s more, and with `--streets` from 7.5 to 5.2 GiB at the same speed.
  - Measure budgets with the output on a real disk: on tmpfs (`/tmp` on Fedora) spilling looks free.
  - **The merge is parallel.** Each run has a sparse index in memory (a key every 32 KiB), used to cut the merge into parts of at least 1 MiB, or 64 KiB per run. A worker reads its part of every run, sorts the records (the stable sort merges the presorted stretches) and encodes the tiles; one thread writes the parts in order. With one thread merging everything, encoding kept about 20 of 32 threads busy; now about 30. Encoding took 167 s before and 121 s after on Europe, 2.7 s and 1.6 s on Romania.
  - The encode window (`ENCODE_WINDOW_BYTES`) has to be wide: one low-zoom tile takes as long as hundreds of z14 parts, and the window stops moving until it is written.
  - fjall is slower for this, because of its journal and compaction.
- **fjall FIFO compaction lost data in a test,** and it would also hit the L0 write halt at planet scale. Don't use it.
- **mimalloc** is the global allocator. It took a native Romania MLT build from 8.1 s to 6.3–6.9 s.
- **The packed node store** (`--nodes packed`, chosen by `auto` for inputs above 10 GB) delta-codes each PBF block's nodes into groups of 64 ids, in a file written once in order and then memory-mapped. On Europe it took the build from 11:36 to 6:11 against dense, with byte-identical output: an 18 GB file instead of about 50 GB touched of a 108 GB sparse file, and 0.9M major page faults instead of 47M. It needs a file sorted by id.
  - Frame-of-reference bit packing per group came out worse (about 5 B per node against 4.5 B for delta varints): consecutive ids interleave uploads made far apart at the same time. Storing only the nodes the profile needs saved only 7% on Europe, not worth another pass over the ways.
- **Sort runs leave the page cache once written** (`fdatasync`, then `POSIX_FADV_DONTNEED`). On the planet, runs written at 100 MB/s pushed the memory-mapped node file (55 GB) out of the cache: pass 2 stalled at 68% with 95% of CPU time in the kernel reclaiming pages.
- **The PBF is read with drop-behind** (`DropBehind` in `rustile-osm`: `POSIX_FADV_DONTNEED` every 64 MiB). Each pass reads the file once; its fresh pages otherwise fill the cache as the youngest generation and the node file is evicted first. On the planet capped at 60 GB, the start of the ways in pass 2 had minutes of every thread reclaiming pages; dropping the PBF took the build from 25:41 to 21:00.
- **Don't `madvise(MADV_RANDOM)` the node file.** With MGLRU (Fedora's default), the kernel does not collect accessed bits from `VM_RAND_READ` mappings, so their pages look unused and are evicted first. Europe went from 13k to 9.6M major faults; the planet build from 25:41 to 37:10.
- **The dense node store** (`--nodes dense`) is a memory-mapped sparse file indexed by node id (8 bytes per possible id). On an extract nearly every page gets touched, so it thrashes the page cache.
- **The work directory is always our own** (`<output>.tmp`, or `rustile-<name>` inside `--tmp-dir`), because it is deleted at the end. An earlier bug deleted `/tmp` itself.
- **Archives are written to `<output>.part` and renamed,** so Martin never sees a partial file.
- **Shapefile records are read in parallel, bounding box first** (`read_intersecting` in `rustile-sources`). The water polygons are 1.3 GB, of which Romania needs 2 shapes: parsing them all on one thread took 0.8 s, reading the boxes takes 0.02 s. With the Natural Earth files also read side by side, Romania went from 6.1 to 4.7 s on 16 cores at the same sort budget.

### Geometry and merging

- **Merging, chosen per layer by `Profile::merge`, applies at z14 and below.**
  - Lines are joined head to tail and never reversed (oneway streets, river flow), only where exactly two ends meet. They are then simplified again.
  - Polygons are unioned with `i_overlay` using the NonZero fill rule, then each ring is simplified. Rings under 1 px² are dropped.
- **Size filtering for merged layers happens after merging and works on connected networks.** Filtering each OSM way before merging left gaps in roads at low zooms.
- **Clipping and borders:** Sutherland–Hodgman leaves zero-width bridges along the tile border. At the last tile, those rings go through `i_overlay` to separate the parts. Without this, `land` multipolygon counts were far off Planetiler's.
- **Tiles outside the bounds are skipped,** as Planetiler does. A long ferry once produced about 740 empty z14 tiles in the Black Sea.

### Street junctions and crossings

- **Corners look past short segments.** Crossings and tag changes split a side street a few metres from the junction. The corner then continues along the road behind the short piece (`Arm::beyond`), and `clip_sidewalks` removes the sidewalks it covers.
- **Clean polygons before offsetting them.** Slivers from rounding made i_overlay's `outline` take up to 16 s for a single junction (`clean` in `junction.rs`). Offsetting in and out with miter joins also shoots needles out of small notches, so the result is cut to the original shape.
- **A turn pocket can span several ways.** `PocketShifts` links matching cross-sections at simple way boundaries and resolves their offsets together, reversing the sign for reversed ways. A same-count neighbour without the pocket pins the group, as does a merge that supplies all its lanes. That merge needs two carriageways of at least two lanes each: a one-lane side street next to a pocket does not supply it. Explicit `placement` takes precedence. Keep rustroute's `lanes/streets.rs` in sync.
- **A divided road can be wider than the gap between its mapped axes.** `divided.rs` adjusts the branch axes before drawing the network. The original bearings keep the arms in order, and the junction cuts stay on the parallel part so the join curves cannot pinch the lanes again. When looking through a tag change, reuse any axis already fitted at the far end of the median. Otherwise the shape depends on which node id sorts first.
  - Only driving lanes can run side by side. A branch with a sidewalk, parking or shoulder on its inner edge keeps its mapped axis, or that strip is drawn on the other carriageway.
  - Anything found by its OSM node on the road has to move along with the axis. Crossings are (`follow` in `network.rs`), and the footway through the node does not count as a road there.
- **Turn pockets can open on both sides at once.** Unequal widths make the curb shifts a poor guide to which dividers carry on. Match the through dividers by their offsets in metres, reversing the sign because both arms point away from the node.
- **Connectivity describes movements.** Pass 1 keeps via-node movements for `--streets` outside the member-way index. Lane numbers run left to right in travel order, reversed on the incoming trunk of a split when looking out from the node. On Timișoara way 187679768 two incoming lanes lead to lane 4. Use physical order there and the unambiguous two-plus-three grouping at the exit. A driveway on the three-lane exit splits the way before the carriageways clear each other.
- **A slip road's node says little about where lanes split.** Mappers lead the link to the motorway's centre line, so the extra lane also runs on past the node until the link is clear of the motorway (`alongside`).
- **A crossing's direction comes from the paths at its node** only when they run straight through. At a bend, as on a traffic island, the stripes go square across the road.

### Shortbread against Planetiler (deliberate)

**Where we follow the spec and Planetiler's `shortbread.yml` does not:**

- aerialway `rope-tow`;
- the `buildings.dummy` column;
- land zooms: farmland from z10, park, grass and meadow from z11;
- `school` and `sports_centre` in `sites`;
- `path` from z13 in `streets` and z14 in `street_labels`;
- `river` as a water kind;
- empty strings for an absent `surface`, `bicycle` or `horse`;
- `public_transport` kinds.

**Earlier visibility.** Residential land starts at z8. Motorway through tertiary start at z4 through z8, residential and unclassified at z11 and living streets at z12. Keep the fades in `viewer/colorful-streets.py` in sync.

**Roads under construction.** The basemap keeps `highway=construction` as a distinct `streets` kind with its future class in `construction`. The main viewer keeps these lines visible past the switch to lane geometry. On the local Romania extract, `rustile diff` against Planetiler Shortbread counted 10,158 unmerged z14 construction line features in rustile and none in Planetiler.

**Where we add to the spec:** `pois` also has parks, named gardens, nature reserves, playgrounds, dog parks, museums, galleries, aquariums and attractions, because reroute-styles draws an icon for each. Reserves also come from `boundary=national_park` and `boundary=protected_area` with `protect_class` 1 to 5, relations included. The other classes are left out: in Romania most are EU habitat sites (97) that overlap the actual parks.

`aerialways` has names, and the kinds `mixed_lift` and `magic_carpet`: ski areas are hard to read without them.

**Pistes and golf** (`sports.rs`):

- The plain `name` and `ref` of a piste that is also a `highway` are the road's. In Poiana Brașov that is most pistes, whose own names are on `type=route` relations.
- `type=site` relations are whole resorts, so they name no piste.
- Closed `nordic` and `sled` ways are loops unless tagged `area=yes`. Closed `downhill` ways are areas: nothing runs downhill in a circle.
- The golf layers are not merged: merging drops rings under 1 px², which at z14 is about the size of a tee.

**Importance** (`importance.rs`, `--importance`):

- Only `wikidata` tags are looked up. Falling back to `wikipedia` titles would rate about 8% more POIs in Romania, but needs a table of 19 million titles instead of 18 MB.
- The article is often about an organisation: a TAROM office scores like the national stadium, and town halls link to their town. `article_importance` skips such kinds unless they are also a sight.
- Scores of places and POIs don't compare. Villages of any size sit around 41, as high as a national museum, so for places the score only counts from 45.
- Parts of a site often repeat its item (the sanctuaries of Sarmizegetusa all rank like the whole), which one element at a time cannot tell.
- Reading the file takes 2.4 s on one thread, before the build starts (Romania: 3.7 s without it, 6.2 s with it).

**Judgement calls, where the spec is silent:**

- `highway=service` polygons need `area=yes`.
- Closed dams and piers are polygons only.
- The ocean uses the simplified water polygons below z10.
- Water labels start once the water body is about 32 px across.
- `boundary_labels.way_area` is in Web Mercator hectares.
- Boundaries come from relations, not way tags. That is why there are about 7% more `boundaries` lines than Planetiler: river and maritime borders.
- Multipolygon relations tagged `highway=pedestrian|service` are areas without `area=yes`.
- Closed breakwaters and groynes are lines.

**Natural Earth** (`--natural-earth`):

- It fills z0–5 for the whole world: 110m for z0–1, 50m for z2–3, 10m for z4–5.
- The world-wide OSM features (ocean, country borders and labels) then start at z6.
- The archive bounds become the whole world.

**Indoor** (`--indoor`):

- One feature per floor, with a numeric `level`, instead of a `0;1` string that every style would have to parse. In Romania about 6% of `level` tags name several floors. Comma lists and ranges are read too.
- A missing `level` counts as 0, but an unreadable one (`mansarda`) drops the feature.
- `level` alone makes an element indoor, since most shops and stairs in malls and stations lack `indoor`. Doors, entrances and elevators with neither tag are left out: no floor to put them on.
- The indoor layers are declared last and only with the flag, so the tiles of other builds stay byte-identical.
- **The building is found by location, in a pass of its own** (`rustile-cli/src/indoor.rs`): every indoor element is known only after passes 2 and 3. The rendered pieces wait in a file, and pass 4 reads the ways again. One node lookup rules out most buildings, so it takes 0.6 s on Romania (9.3 s in all on an Apple M5).
  - A point on the outline is inside: entrances are nodes of it. The largest building wins, because a tower on top of a mall is often mapped inside of the mall.
  - 14% of the indoor elements of Romania are in no building: footpaths, steps, platforms, benches.
- `building` is an F64 column, like `level`. MapLibre GL JS 6.19 decodes I64 columns of MLT to `BigInt`, which never equals a number in a filter.
- `level` in `pois` marks what `indoor_points` repeats, so that a style can skip it. `pois` cannot replace `indoor_points`: it has one feature for all floors, and lacks about 30% of the indoor places of Romania (`shop=cosmetics`, `electronics`, `perfumery`), which Shortbread doesn't list.

**Land cover** (`--land-cover`):

- The input is a tile pyramid already generalised per zoom, so it bypasses the profile, simplification and merging. It has one feature per `kind` and tile. Each tile fills only its own tile, because the input's buffer (96 units) is wider than ours (64).
- It covers the whole world at z0–5, like Natural Earth, and the bounds at z6–10. On Romania it adds 0.3 s and 28 MB.
- Zooms past the input's last one are cut from its deepest tiles. A client overzooms a source only past the archive's own maximum zoom, so a layer that stopped at z8 would vanish at z9.
- `versatiles`' `from_stacked` joins the credits of its sources, so the two-part download names everyone twice; `with_osm_credit` removes the repeats.

### Incremental updates (removed)

`build --persist` and `rustile update` existed until commit `ef39436` (December 2026) and were removed: the state cost more disk than rebuilding saves. The code is in that commit's `state.rs`, `update.rs` and `osc.rs`. What it achieved and what was learned, in case it comes back:

- **It was exact:** the planet plus days 5193–5197 of `https://planet.openstreetmap.org/replication/day`, applied as updates, matched a fresh build of the osmium-patched planet in all 270,470,706 tiles. Europe plus 20 hours of minutely diffs matched in all 22.5M tiles.
- **The cost:** a planet `--persist` build took 47–57 minutes against 21 without state, and kept a 545 GB state (`node_ways` alone at 13.4 bytes per reference in fjall) with peaks around 1.1 TB of disk. A day of planet changes took 5–8 minutes, against about 40 for osmium plus a rebuild. Only hourly or minutely freshness would justify it.
- **fjall lessons:** bulk-load tables in key order, split over several keyspaces (fjall ingests one keyspace on one thread); use `expect_point_read_hits` where lookups hit, but keep and pin filters (`PinningPolicy::all(true)`) where nearly every lookup misses, or each lookup re-reads a multi-MB filter block; fjall stores keyspace options at creation. Look keys up in sorted order and in parallel: the same Europe update took over 70 minutes in hash order on one thread and 2:42 sorted.
- **Correctness pitfalls:** the profile must stay a pure function of the element; tiles that only lose features are the ones a rerun misses, so an interrupted update needs a journal; planet files name no replication server.

### Benchmarks (Romania, same Docker VM: 4 CPUs, 8 GB)

| | wall time | peak RSS |
|---|---|---|
| rustile MLT | ~10 s | ~1.4 GiB |
| Planetiler MLT | ~53 s | ~2.2 GiB |
| rustile MVT | ~15 s | ~1.5 GiB |
| Planetiler MVT | ~38 s | ~2.2 GiB |

Natively on an Apple M5: about 5–7 s for MLT. The README has the current figures. Update them when performance changes.

## Release

- **There are no crate releases.** Every crate has `publish = false`. Users get either the Docker image or `cargo install --locked --git https://github.com/frozenbug-dev/rustile rustile-cli`.
- **Docker image** (`.github/workflows/docker.yml`): `quay.io/frozenbug/rustile`, built for `linux/amd64` and `linux/arm64`.
  - The image is a static musl binary on `scratch`, cross-compiled with `cargo zigbuild` (see `Dockerfile`).
  - Every pull request and push builds the amd64 image and runs a Monaco build in it.
  - Pushes to `master` publish `latest` and `sha-<short>`.
  - A `vX.Y.Z` tag publishes `X.Y.Z`, `X.Y` and `X`.
- **To release:**
  1. Bump `version` in the root `Cargo.toml` (`[workspace.package]`).
  2. Update `Cargo.lock` with `cargo check`.
  3. Commit, tag `vX.Y.Z` and push the tag.

  The version is part of the build fingerprint (checkpoint and resume), so a new version invalidates old checkpoints.
- **Bump the Rust toolchain in the `Dockerfile`'s `rust:<ver>-alpine` image deliberately.** `mise.toml` uses `rust = latest` for development.
