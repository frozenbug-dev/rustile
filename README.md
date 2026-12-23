# rustile

`rustile` turns OpenStreetMap data into vector map tiles. It reads an OSM PBF extract (or the planet), renders it with the [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 schema, and writes a single archive of tiles ready to serve:

- **Tile formats:** [MapLibre Tiles](https://github.com/maplibre/maplibre-tile-spec) (MLT, the default) or Mapbox Vector Tiles (MVT)
- **Archive formats:** [PMTiles](https://docs.protomaps.com/pmtiles/) (one static file) or MBTiles (SQLite)
- **Keeping tiles current:** a build can keep its state, so `rustile update` applies OSM replication diffs and rewrites only the tiles that changed

It is a single Rust binary, in the spirit of [Planetiler](https://github.com/onthegomap/planetiler).

> **Status:** experimental. Monaco and Romania build, update and render correctly; a full planet run has not been done yet.

## Goals

1. **Fast, with predictable memory.** Features are rendered in parallel, encoded compactly, sorted on disk with a bounded memory budget, and encoded into tiles while the sorted runs are still being read.
2. **MLT first.** MVT is offered as a secondary option. The encoder can be tuned for MapLibre GL JS, MapLibre Native, size or build-to-build diffs (`--mlt-target`, which picks one of [`mlt-core`'s encoder profiles](https://docs.rs/mlt-core/0.26.0/mlt_core/encoder/enum.Profile.html)).
3. **Shortbread + extras.** By default the tiles use the Shortbread schema, with some opinionated additions.
   - Oceans are pulled from OSM water polygons and Natural Earth for zooms z0-z5.
   - Two extra layers, `physical_labels` and `bathymetry`, add continent, sea and mountain labels and ocean depth bands.
4. **Incremental updates.** Supply OSM changesets to update your tiles incrementally. Applying a day of changes to Romania takes about 3 seconds instead of a full rebuild, and the result is byte-identical to building the updated extract from scratch.

## Compared to Planetiler

Planetiler is the mature, planet-proven tool this project learns from. rustile is narrower (one schema, profiles written in Rust) and aims to be faster and to update tiles in place.

| | rustile | Planetiler |
|---|---|---|
| Language, runtime | Rust, one static binary | Java, JVM |
| Schemas | Shortbread v1.0 (plus 2 extra layers) | OpenMapTiles, Shortbread and others via YAML or Java profiles |
| Custom profiles | A Rust trait, compiled in | YAML or Java, no recompile for YAML |
| Tile formats | MLT (default), MVT | MVT (default), MLT (from 0.10+) |
| Archives | PMTiles, MBTiles | PMTiles, MBTiles, files, and more |
| Updates from OSM diffs | Yes: `--persist` and `rustile update` | No: rebuild |
| Merging at low zooms | Yes, for Shortbread's line and area layers | Not in its `shortbread.yml` |
| Planet builds | Not run yet | Routine |

**Speed and memory** (Romania, with the ocean, the same bounds, both in the same Docker VM with 4 CPUs and 8 GB; Planetiler 0.10.3-SNAPSHOT with its bundled `shortbread.yml`; measured 2026-12-09 with `mise run bench:romania`):

| | wall time | peak memory |
|---|---|---|
| rustile, MLT | 10.2 s | 1.39 GiB |
| Planetiler, MLT | 52.7 s | 2.23 GiB |
| rustile, MVT | 15.6 s | 1.52 GiB |
| Planetiler, MVT | 38.3 s | 2.22 GiB |

**Size.** Served with gzip, rustile's MLT tiles for Romania total 266 MB against Planetiler's 357 MB. The archive files are not comparable directly: rustile stores MLT uncompressed (Martin rejects gzipped MLT), Planetiler gzips it.

**Output differences.** `rustile` aims to be slightly more opinionated than Planetiler, while still supporting Shortbread as well as possible. Expect slight differences in the output. Please do create an issue if you think something is entirely wrong.

## Usage

### Requirements

- Docker, or Rust 1.90 or newer to build the binary yourself.
- Disk and memory: temporary disk of about 3–4× the PBF size. A Romania build (335 MB PBF) peaks around 1.4–1.6 GiB of RAM. Planet build requirements TBD.

### 1. Get rustile

The Docker image [`quay.io/frozenbug/rustile`](https://quay.io/repository/frozenbug/rustile) is built for `linux/amd64` and `linux/arm64`. It holds only the static binary (about 5 MB compressed) and runs as fast as a native Linux build. It works in `/data`, so mount your working directory there and run as your own user so the outputs belong to you. An alias makes it read like a local command:

```sh
alias rustile='docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" quay.io/frozenbug/rustile'
rustile --version
```

With this alias, paths must be inside the current directory. Tags: `latest` and `sha-<commit>` follow `master`; releases are tagged by version.

Or install the binary with Cargo:

```sh
cargo install --locked --git https://github.com/frozenbug-dev/rustile rustile-cli
```

### 2. Download the data

rustile does not download its inputs. You need an OSM extract, and optionally the ocean and low-zoom world data.

**An OSM extract** (required). [Geofabrik](https://download.geofabrik.de) extracts are the easiest choice, because their header records the replication server that `rustile update` follows. The full planet is at [planet.openstreetmap.org](https://planet.openstreetmap.org/pbf/) (about 90 GB).

```sh
curl -fLO https://download.geofabrik.de/europe/romania-latest.osm.pbf
```

**The ocean** (optional). Without these there is no ocean. Two shapefile sets from [osmdata.openstreetmap.de](https://osmdata.openstreetmap.de/data/water-polygons.html): the simplified one for z0–9 (24 MB) and the full one for z10+ (935 MB).

```sh
for f in simplified-water-polygons-split-3857 water-polygons-split-3857; do
  curl -fLO https://osmdata.openstreetmap.de/download/$f.zip && unzip -q $f.zip && rm $f.zip
done
```

**The world at z0–5** (optional). [Natural Earth](https://www.naturalearthdata.com) shapefiles (75 MB) give zooms 0–5 the whole world's ocean, lakes, borders and labels, and fill the `physical_labels` and `bathymetry` layers. Without them, z0–5 only shows what the extract contains. rustile reads these files from one directory:

```sh
mkdir -p natural-earth && cd natural-earth
for f in 110m/physical/ne_110m_ocean 50m/physical/ne_50m_ocean 10m/physical/ne_10m_ocean \
  110m/physical/ne_110m_lakes 50m/physical/ne_50m_lakes \
  110m/cultural/ne_110m_admin_0_boundary_lines_land 50m/cultural/ne_50m_admin_0_boundary_lines_land \
  10m/cultural/ne_10m_admin_0_boundary_lines_land 50m/cultural/ne_50m_admin_0_countries \
  10m/physical/ne_10m_geography_regions_polys 10m/physical/ne_10m_geography_marine_polys \
  10m/physical/ne_10m_bathymetry_all; do
  curl -fLO https://naciscdn.org/naturalearth/$f.zip && unzip -q -o $(basename $f).zip && rm $(basename $f).zip
done
cd ..
```

### 3. Build tiles

A one-off build, written as a single static PMTiles file:

```sh
rustile build --osm romania-latest.osm.pbf -o romania.pmtiles \
  --water-polygons water-polygons-split-3857 \
  --simplified-water-polygons simplified-water-polygons-split-3857 \
  --natural-earth natural-earth
```

A build you will keep updating: write MBTiles, and keep the state with `--persist`:

```sh
rustile build --osm romania-latest.osm.pbf -o romania.mbtiles \
  --water-polygons water-polygons-split-3857 \
  --simplified-water-polygons simplified-water-polygons-split-3857 \
  --natural-earth natural-earth \
  --persist state/romania
```

Keeping the state makes the build slower (Romania: about 35 s instead of 9 s on an Apple M5) and takes disk (3.4 GB for Romania).

A build prints progress every 10 seconds. If a long build fails after rendering, rerunning the same command resumes from its checkpoint instead of starting over.

### 4. Serve the tiles

Any server that reads PMTiles or MBTiles works. For example [Martin](https://martin.maplibre.org), which serves every archive in a directory, named after the file (`romania.mbtiles` → `romania`), and picks up new and changed archives without a restart:

```sh
docker run --rm -p 3000:3000 -v "$PWD:/data" ghcr.io/maplibre/martin:2.1.0 /data
```

Martin 2.1.0 or newer is needed to serve MLT from MBTiles. A PMTiles file can also be put on any static file host or object storage and read directly by MapLibre with the [PMTiles protocol](https://docs.protomaps.com/pmtiles/maplibre).

### 5. Keep the tiles up to date

```sh
rustile update --state state/romania --archive romania.mbtiles
```

It reads the replication server and sequence number that the PBF header recorded (Geofabrik extracts have them), downloads the diffs published since (at most 30 per run), and applies them:

- **MBTiles:** only the changed tiles are replaced, in one transaction, and Martin serves them within a second.
- **PMTiles:** the whole file is rewritten, copying the unchanged tiles. Romania takes 0.3 s, but on a large archive this costs a full rewrite each time.

Run it on a schedule, for example from cron; when nothing is new it says "up to date" and exits. To apply change files yourself, pass them with `--osc`.

On Docker Desktop (macOS, Windows), file locks do not reach a server running inside the VM, so a few requests can fail during the ~0.1 s commit of an update. On a single Linux host they wait for the commit instead.

### 6. Check the output

```sh
rustile inspect romania.mbtiles
rustile diff romania.pmtiles other-tool.pmtiles
```

`inspect` prints tile counts and sizes per zoom, features and bytes per layer, and the largest tiles. `diff` compares two archives layer by layer (see below).

## CLI reference

```
rustile build    Build a tile archive from an OSM PBF file
rustile update   Apply OSM changes to an archive built with --persist
rustile inspect  Print statistics of an archive
rustile diff     Compare two archives layer by layer
```

Logs go to stderr at the `info` level; set `RUST_LOG` to change it (for example `RUST_LOG=debug`, or `RUST_LOG=info,fjall=warn`).

### `rustile build`

```
rustile build --osm <PBF> -o <ARCHIVE> [options]
```

**Input and output**

| Option | Default | Description |
|---|---|---|
| `--osm <PBF>` | required | OSM PBF file: an extract or the planet. |
| `-o, --output <ARCHIVE>` | required | `.pmtiles` (one static file) or `.mbtiles` (SQLite, updated in place by `rustile update`). Written to `<output>.part`, then renamed. |
| `--water-polygons <PATH>` | none | osmdata `water-polygons-split-3857` (directory or `.shp`): the ocean at z10+. |
| `--simplified-water-polygons <PATH>` | none | osmdata `simplified-water-polygons-split-3857`: the ocean at z0–9. |
| `--natural-earth <DIR>` | none | Directory of Natural Earth shapefiles: the world's ocean, lakes, country borders and labels at z0–5, plus the `physical_labels` and `bathymetry` layers. With it, z0–5 covers the whole world. |
| `--timezones <PATH>` | none | [timezone-boundary-builder](https://github.com/evansiroky/timezone-boundary-builder) polygons (`timezones-with-oceans` shapefile, directory or `.shp`): the `timezones` layer. Clipped to the bounds. |
| `--bounds <W,S,E,N>` | PBF header bbox | Map bounds `min_lon,min_lat,max_lon,max_lat`. Without a header bbox, the bounding box of the nodes. Shapes such as the ocean are clipped to it, and no tiles are written outside it. |

**Tiles**

| Option | Default | Description |
|---|---|---|
| `--format <mlt\|mvt>` | `mlt` | Tile format. MLT is stored as is (it compresses internally); MVT is gzipped. |
| `--mlt-target <TARGET>` | `web` | What the MLT encoding is tuned for: `web` (MapLibre GL JS), `native` (MapLibre Native, tessellated polygons), `min-size` (fewest raw bytes), `diffable` (small binary diffs between builds), `fast` (quickest encoding). Each is an [`mlt-core` encoder profile](https://docs.rs/mlt-core/0.26.0/mlt_core/encoder/enum.Profile.html), where the codecs each one uses are listed. Ignored for MVT. |
| `--mlt-shared-dict` | off | Allow MLT shared string dictionaries. Needs MapLibre GL JS 6; no smaller on Shortbread. |
| `--min-zoom <Z>` | `0` | Lowest zoom to write. |
| `--max-zoom <Z>` | `14` | Highest zoom to write. |
| `--no-merge` | off | Do not merge features at low zooms. Use it to compare feature counts with tools that do not merge. |

**Performance**

| Option | Default | Description |
|---|---|---|
| `--nodes <auto\|sorted\|dense>` | `auto` | Node store: `sorted` keeps sorted arrays on the heap (16 bytes per node, for extracts); `dense` memory-maps an array indexed by node id (8 bytes per id, a sparse file, for the planet). `auto` picks `dense` for inputs above 10 GB. |
| `--store <spill\|fjall>` | `spill` | How rendered features are sorted on disk: an external merge sort, or a temporary fjall LSM tree. |
| `--sort-budget <MiB>` | RAM / 8 | Memory for sorting (`spill` store), between 256 MiB and 3 GiB by default. Peak use is about twice this. |
| `--tmp-dir <DIR>` | `<output>.tmp` | Where temporary data goes: the build works in `rustile-<output name>` inside it, deleted after a successful build. |
| `--progress <SECONDS>` | `10` | Seconds between progress logs of the long phases (percent, rate, time left); `0` turns them off. |

**Updates**

| Option | Default | Description |
|---|---|---|
| `--persist <DIR>` | off | Keep the state that `rustile update` needs in this directory: the OSM data, reverse indexes and every tile's rendered features. Needs the sorted node store (`--nodes sorted`, which `auto` picks for extracts). |

**Checkpoints.** When reading and rendering took over a minute, the rendered features are checkpointed in the temporary directory before encoding. If the build then fails or is killed, rerunning it with the same inputs, settings and binary skips straight to encoding. Otherwise the old temporary directory is deleted.

### `rustile update`

```
rustile update --state <DIR> --archive <ARCHIVE> [--osc <FILE>...] [--max-diffs <N>]
```

Applies OSM changes to an archive built with `--persist`. It renders again only the changed elements and those that depend on them (the ways of a moved node, the relations of a changed way, the members of a changed relation), and re-encodes only the tiles they touch.

| Option | Default | Description |
|---|---|---|
| `--state <DIR>` | required | The `--persist` directory of the build. |
| `--archive <ARCHIVE>` | required | The archive that build wrote. `.mbtiles` is updated in place, in one transaction; `.pmtiles` is rewritten. |
| `--osc <FILE>...` | none | Change files (`.osc` or `.osc.gz`) to apply, in order. Without any, the next diffs are downloaded from the replication server recorded in the PBF header. |
| `--max-diffs <N>` | `30` | The most replication diffs to apply in one run. |

The state records the replication sequence it is at; each run continues from there and stops at the latest published diff. Change files given with `--osc` do not advance it (their sequence is unknown), and applying a diff twice is harmless. Downloaded diffs are kept in `<state>/changes/`.

### `rustile inspect`

```
rustile inspect <ARCHIVE>
```

Decodes every tile of a `.pmtiles` or `.mbtiles` archive (MLT or MVT, from rustile or another tool) and prints:

- per zoom: tile count, total and gzipped size, largest tile;
- per layer: feature count and, for MLT, encoded bytes;
- the five largest tiles, with features and vertices per layer.

### `rustile diff`

```
rustile diff <A> <B> [--zoom <Z>]
```

Compares archive `A` (the one to check) with `B` (the reference), layer by layer. Both may be `.pmtiles` or `.mbtiles`, MLT or MVT, from rustile or another tool such as Planetiler. Matching features one by one is not possible when clipping and merging differ, so it summarizes each layer and compares the summaries: zoom range, features and vertices per zoom, geometry types, columns, and values with their counts and first zoom. Differences within 5% or 10 features are not shown.

| Option | Default | Description |
|---|---|---|
| `--zoom <Z>` | `14` | Zoom at which values and geometry types are counted. |

Build with `--no-merge` when the reference does not merge features (Planetiler's `shortbread.yml` does not), or the feature counts will not be comparable.

## Layers

The 26 Shortbread v1.0 layers: `addresses`, `aerialways`, `boundaries`, `boundary_labels`, `bridges`, `buildings`, `dam_lines`, `dam_polygons`, `ferries`, `land`, `ocean`, `pier_lines`, `pier_polygons`, `place_labels`, `pois`, `public_transport`, `sites`, `street_labels`, `street_labels_points`, `street_polygons`, `streets`, `streets_polygons_labels`, `water_lines`, `water_lines_labels`, `water_polygons`, `water_polygons_labels`.

Two of rustile's own, filled from Natural Earth (`--natural-earth`):

- `physical_labels`: points with `kind`, `name`, `name_en`, `name_de` and `rank`, for continents, oceans, seas, bays, straits, mountain ranges, deserts and islands.
- `bathymetry`: ocean depth bands, with `depth` from 200 to 10,000 m, at z0–8.

One more, filled from [timezone-boundary-builder](https://github.com/evansiroky/timezone-boundary-builder) (`--timezones`, `mise run data:timezones`):

- `timezones`: one polygon per IANA time zone, with `tzid` (such as `Europe/Bucharest`, or `Etc/GMT-2` at sea), at every zoom. To find the time zone of a place, query the polygon under it, for example with MapLibre's `queryRenderedFeatures` or by decoding the tile at the max zoom. Small zones are dropped below about 1 px like any polygon, so look up at a high zoom (z10 and up is safe for all but the tiniest enclaves).

## Development

### Setup

[mise](https://mise.jdx.dev) installs the toolchain (Rust, taplo, cargo-deny) and runs the project's tasks; `mise install` sets it up. The tasks also need `curl` and `unzip` to download data, and Docker to serve tiles and run the benchmark.

```sh
cargo build --release   # the binary is target/release/rustile
mise run check          # rustfmt, clippy, taplo, cargo-deny, then the tests
mise run fix            # apply clippy's fixes and format
```

### Workflow

The tasks keep inputs in `data/in/`, archives in `data/out/` and build state in `data/state/`, and run rustile through `cargo run --release`, which builds it first.

```sh
mise run data:romania        # or data:monaco (small, for trying things), data:planet (~90 GB)
mise run data:water          # the ocean
mise run data:natural-earth  # the world at z0–5
mise run data:timezones      # the timezones layer
mise run build:romania       # Romania as MBTiles, with its state kept in data/state/romania
mise run serve               # Martin on :3000 and the viewer on :8080
mise run update:romania      # apply the latest Geofabrik diffs to that build
```

`mise run serve` starts `compose.yaml`: [Martin](https://martin.maplibre.org) serves every archive in `data/out/` on <http://localhost:3000>, and the viewer is at <http://localhost:8080>. Pick an archive from the list, or open `http://localhost:8080/?source=romania-live`.

| Task | What it does |
|---|---|
| `data:monaco`, `data:romania`, `data:planet` | Download an OSM extract into `data/in/` |
| `data:water` | Download the OSM water polygons (ocean) |
| `data:natural-earth` | Download the Natural Earth shapefiles (z0–5) |
| `data:timezones` | Download the time zone polygons (`timezones` layer) |
| `build:monaco` | Build Monaco as MLT and MVT PMTiles |
| `build:romania` | Build Romania as MBTiles, keeping its state for updates |
| `update:romania` | Apply the latest Geofabrik diffs to that build |
| `build:planet` | Build the planet as MLT PMTiles |
| `serve` | Start Martin (:3000) and the viewer (:8080) |
| `bench:romania` | Benchmark rustile against Planetiler in Docker |
| `diff:romania` | Diff an unmerged rustile build against Planetiler's |
| `fmt`, `lint`, `fix`, `check` | Format; lint (rustfmt, clippy, taplo, cargo-deny); auto-fix; lint and test |

### Docker image

```sh
docker buildx build --platform linux/amd64,linux/arm64 -t rustile .
```

The `Dockerfile` cross-compiles static musl binaries with `cargo zigbuild` on the build machine's own architecture, so neither platform needs emulation, and copies the binary into an empty (`scratch`) image. The `Docker image` workflow tests the image on every push and pull request, and pushes it to Quay from `master` and from `v*` tags.

### Crates

| Crate | Role |
|---|---|
| `rustile-core` | Feature model, the `Profile` trait, tile math |
| `rustile-geom` | Projection, simplification, clipping, merging |
| `rustile-osm` | PBF reading, node stores, multipolygon assembly |
| `rustile-sort` | External sort of rendered features |
| `rustile-mlt` | MLT and MVT encoding (`mlt-core`) |
| `rustile-archive` | PMTiles and MBTiles writing, reading and in-place updates |
| `rustile-sources` | Shapefile sources: water polygons, Natural Earth, time zones |
| `rustile-shortbread` | The Shortbread profile |
| `rustile-cli` | The `rustile` binary: build, update, inspect, diff |

## License

[MIT](LICENSE).
