# rustile

`rustile` turns OpenStreetMap data into vector map tiles. It reads an OSM PBF extract (or the planet), renders it with the [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 schema, and writes a single archive of tiles ready to serve:

- **Tile formats:** [MapLibre Tiles](https://github.com/maplibre/maplibre-tile-spec) (MLT, the default) or Mapbox Vector Tiles (MVT)
- **Archive formats:** [PMTiles](https://docs.protomaps.com/pmtiles/) (one static file) or MBTiles (SQLite)
- **Keeping tiles current:** a build can keep its state, so `rustile update` applies OSM replication diffs and rewrites only the tiles that changed

It is a single Rust binary, in the spirit of [Planetiler](https://github.com/onthegomap/planetiler).

> **Status:** experimental. Monaco and Romania build, update and render correctly; a full planet run has not been done yet (see [PLAN.md](PLAN.md) for the projection and open work).

## Goals

1. **Fast, with predictable memory.** Features are rendered in parallel, encoded compactly, sorted on disk with a bounded memory budget, and encoded into tiles while the sorted runs are still being read.
2. **MLT first.** MVT is offered as a secondary option. The encoder can be tuned for MapLibre GL JS, MapLibre Native, size or build-to-build diffs (`--mlt-target`).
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

| | wall time | peak RSS |
|---|---|---|
| rustile, MLT | 10.2 s | 1.39 GiB |
| Planetiler, MLT | 52.7 s | 2.23 GiB |
| rustile, MVT | 15.6 s | 1.52 GiB |
| Planetiler, MVT | 38.3 s | 2.22 GiB |

**Size.** Served with gzip, as an HTTP server sends them, rustile's MLT tiles for Romania total 266 MB against Planetiler's 357 MB (z14: 159 MB against 183 MB). The archive files are not comparable directly: rustile stores MLT uncompressed (Martin rejects gzipped MLT), Planetiler gzips it.

**Output differences.** `rustile diff` compares the two layer by layer (`mise run diff:romania`). The remaining differences are deliberate and documented in [PLAN.md](PLAN.md) (milestone M2). The main ones:

- rustile follows the Shortbread spec where Planetiler's `shortbread.yml` differs: some zoom levels, kinds and columns.
- Boundaries come from relations, as the spec says. Planetiler takes them from way tags and so misses borders drawn by untagged ways, such as the Danube and Prut river borders and maritime borders in Romania.
- Closed dams and piers are polygons only, and closed service roads without `area=yes` are lines. Planetiler also emits closed dams and piers as lines, and fills closed service roads as polygons.

## Usage

### Requirements

- Rust 1.90 or newer (edition 2024). With [mise](https://mise.jdx.dev), `mise install` sets up the toolchain and the tools the tasks below use.
- `curl` and `unzip`, to download the input data with the `mise` tasks. `rustile update` downloads replication diffs itself.
- Docker, only to view tiles (Martin and the viewer in `compose.yaml`).
- Disk and memory: temporary disk of about 3–4× the PBF size. A Romania build (335 MB PBF) peaks around 1.4–1.6 GiB of RAM. For the planet, see [PLAN.md](PLAN.md): about 300 GB of temporary disk and, for full speed, 128 GB of RAM.

### 1. Build the binary

```sh
cargo build --release
# the binary is target/release/rustile
```

The `mise run` tasks below run it through `cargo run --release`, which builds it first.

Or use the Docker image instead of building: [`quay.io/frozenbug/rustile`](https://quay.io/repository/frozenbug/rustile), for `linux/amd64` and `linux/arm64`. It holds only the static binary (about 5 MB compressed), runs as fast as a native Linux build, and works in `/data`: mount your files there, and run as your own user so the outputs are yours.

```sh
docker run --rm -v "$PWD/data:/data" --user "$(id -u):$(id -g)" quay.io/frozenbug/rustile \
  build --osm in/romania.osm.pbf -o out/romania.pmtiles \
  --water-polygons in/water-polygons-split-3857 \
  --simplified-water-polygons in/simplified-water-polygons-split-3857
```

Every `rustile` command below works the same way with `docker run ... quay.io/frozenbug/rustile` in place of `rustile`, with paths relative to the mounted directory. Tags: `latest` and `sha-<commit>` follow `master`; releases are tagged by version. To build the image yourself: `docker buildx build --platform linux/amd64,linux/arm64 -t rustile .`

### 2. Download the data

```sh
mise run data:romania        # or data:monaco (small, for trying things), data:planet (~90 GB)
mise run data:water          # OSM water polygons for the ocean (24 MB + 935 MB)
mise run data:natural-earth  # Natural Earth for the world at z0–5 (75 MB)
```

Everything goes to `data/in/`. The water polygons and Natural Earth are optional: without them there is no ocean, and z0–5 only shows what the extract contains.

### 3. Build tiles

A one-off build, written as a single static PMTiles file:

```sh
rustile build --osm data/in/romania.osm.pbf -o data/out/romania.pmtiles \
  --water-polygons data/in/water-polygons-split-3857 \
  --simplified-water-polygons data/in/simplified-water-polygons-split-3857 \
  --natural-earth data/in/natural-earth
```

A build you will keep updating: write MBTiles, and keep the state with `--persist`:

```sh
rustile build --osm data/in/romania.osm.pbf -o data/out/romania-live.mbtiles \
  --water-polygons data/in/water-polygons-split-3857 \
  --simplified-water-polygons data/in/simplified-water-polygons-split-3857 \
  --natural-earth data/in/natural-earth \
  --persist data/state/romania
```

This is `mise run build:romania`. Keeping the state makes the build slower (Romania: about 35 s instead of 9 s on an Apple M5) and takes disk (3.4 GB for Romania).

A build prints progress every 10 seconds. If a long build fails after rendering, rerunning the same command resumes from its checkpoint instead of starting over.

### 4. View the tiles

```sh
mise run serve   # docker compose up
```

- [Martin](https://martin.maplibre.org) serves every archive in `data/out/` on <http://localhost:3000>, named after the file (`romania-live.mbtiles` → `romania-live`). It picks up new and changed archives without a restart.
- The viewer is at <http://localhost:8080>. Pick an archive from the list, or open `http://localhost:8080/?source=romania-live`.

Martin 2.1.0 or newer is needed to serve MLT from MBTiles (`compose.yaml` pins 2.1.0).

### 5. Keep the tiles up to date

```sh
rustile update --state data/state/romania --archive data/out/romania-live.mbtiles
```

This is `mise run update:romania`. It reads the replication server and sequence number that the PBF header recorded (Geofabrik extracts have them), downloads the diffs published since (at most 30 per run), and applies them:

- **MBTiles:** only the changed tiles are replaced, in one transaction, and Martin serves them within a second.
- **PMTiles:** the whole file is rewritten, copying the unchanged tiles. Romania takes 0.3 s, but on a large archive this costs a full rewrite each time.

Run it on a schedule, for example from cron; when nothing is new it says "up to date" and exits. To apply change files yourself, pass them with `--osc`.

On Docker Desktop (macOS, Windows), file locks do not reach Martin inside the VM, so a few requests can fail during the ~0.1 s commit of an update. On a single Linux host they wait for the commit instead.

### 6. Check the output

```sh
rustile inspect data/out/romania-live.mbtiles
rustile diff data/out/romania.pmtiles data/bench/romania-planetiler-mvt.pmtiles
```

`inspect` prints tile counts and sizes per zoom, features and bytes per layer, and the largest tiles. `diff` compares two archives layer by layer (see below).

### mise tasks

| Task | What it does |
|---|---|
| `data:monaco`, `data:romania`, `data:planet` | Download an OSM extract into `data/in/` |
| `data:water` | Download the OSM water polygons (ocean) |
| `data:natural-earth` | Download the Natural Earth shapefiles (z0–5) |
| `build:monaco` | Build Monaco as MLT and MVT PMTiles |
| `build:romania` | Build Romania as MBTiles, keeping its state for updates |
| `update:romania` | Apply the latest Geofabrik diffs to that build |
| `build:planet` | Build the planet as MLT PMTiles |
| `serve` | Start Martin (:3000) and the viewer (:8080) |
| `bench:romania` | Benchmark rustile against Planetiler in Docker |
| `diff:romania` | Diff an unmerged rustile build against Planetiler's |
| `fmt`, `lint`, `fix`, `check` | Format; lint (rustfmt, clippy, taplo, cargo-deny); auto-fix; lint and test |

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
| `--bounds <W,S,E,N>` | PBF header bbox | Map bounds `min_lon,min_lat,max_lon,max_lat`. Without a header bbox, the bounding box of the nodes. Shapes such as the ocean are clipped to it, and no tiles are written outside it. |

**Tiles**

| Option | Default | Description |
|---|---|---|
| `--format <mlt\|mvt>` | `mlt` | Tile format. MLT is stored as is (it compresses internally); MVT is gzipped. |
| `--mlt-target <TARGET>` | `web` | What the MLT encoding is tuned for: `web` (MapLibre GL JS), `native` (MapLibre Native, tessellated polygons), `min-size` (fewest raw bytes), `diffable` (small binary diffs between builds), `fast` (quickest encoding). Ignored for MVT. |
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

## Development

```sh
mise run check   # rustfmt, clippy, taplo, cargo-deny, then the tests
mise run fix     # apply clippy's fixes and format
```

| Crate | Role |
|---|---|
| `rustile-core` | Feature model, the `Profile` trait, tile math |
| `rustile-geom` | Projection, simplification, clipping, merging |
| `rustile-osm` | PBF reading, node stores, multipolygon assembly |
| `rustile-sort` | External sort of rendered features |
| `rustile-mlt` | MLT and MVT encoding (`mlt-core`) |
| `rustile-archive` | PMTiles and MBTiles writing, reading and in-place updates |
| `rustile-sources` | Shapefile sources: water polygons, Natural Earth |
| `rustile-shortbread` | The Shortbread profile |
| `rustile-cli` | The `rustile` binary: build, update, inspect, diff |

[PLAN.md](PLAN.md) records the design decisions, the milestones, every benchmark and the known differences from Planetiler.

## License

[MIT](LICENSE).
