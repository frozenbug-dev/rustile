# rustile

`rustile` turns OpenStreetMap data into vector map tiles. It reads an OSM PBF extract (or the planet), renders it with the [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 schema, and writes a single archive of tiles ready to serve:

- **Tile formats:** [MapLibre Tiles](https://github.com/maplibre/maplibre-tile-spec) (MLT, the default) or Mapbox Vector Tiles (MVT)
- **Archive formats:** [PMTiles](https://docs.protomaps.com/pmtiles/) (one static file) or MBTiles (SQLite)

It is a single Rust binary, in the spirit of [Planetiler](https://github.com/onthegomap/planetiler).

> **Status:** experimental. Monaco, Romania, Europe and the whole planet build and render correctly; the planet takes 21 minutes on 16 cores with 64 GB of RAM ([results and screenshots](docs/planet/README.md)).

## Goals

1. **Fast, with predictable memory.** Features are rendered in parallel, encoded compactly, sorted on disk with a bounded memory budget, and encoded into tiles while the sorted runs are still being read.
2. **MLT first.** MVT is offered as a secondary option. The encoder can be tuned for MapLibre GL JS, MapLibre Native, size or build-to-build diffs (`--mlt-target`, which picks one of [`mlt-core`'s encoder profiles](https://docs.rs/mlt-core/0.26.0/mlt_core/encoder/enum.Profile.html)).
3. **Shortbread + extras.** By default the tiles use the Shortbread schema, with some opinionated additions.
   - Oceans are pulled from OSM water polygons and Natural Earth for zooms z0-z5.
   - Two extra layers, `physical_labels` and `bathymetry`, add continent, sea and mountain labels and ocean depth bands.
   - With `--land-cover`, a `land_cover` layer adds satellite land cover at z0–10.
   - With `--timezones`, a `timezones` layer adds one polygon per IANA time zone, for looking up the time zone of a place.
   - With `--streets`, eleven more layers at z15 draw roads lane by lane: surfaces, intersections, sidewalks, parking, cycle and bus lanes, markings, crossings and turn arrows.
   - With `--indoor`, five more layers at z15 hold the interiors of buildings, floor by floor: rooms, walls, indoor paths, doors and shops.

## Documentation

The [Fumadocs site](docs/README.md) includes [CLI and Docker setup](docs/content/setup.mdx), a first build, server setup, MapLibre examples and a reference for [all 52 layers](docs/content/layers/index.mdx). Run `cd docs && npm ci && npm run dev` with Node.js 24 or newer.

## Compared to Planetiler

Planetiler is the mature, planet-proven tool this project learns from. rustile is narrower (one schema, profiles written in Rust) and aims to be faster.

| | rustile | Planetiler |
|---|---|---|
| Language, runtime | Rust, one static binary | Java, JVM |
| Schemas | Shortbread v1.0 (plus 4 extra layers, 11 street layers with `--streets` and 5 indoor layers with `--indoor`) | OpenMapTiles, Shortbread and others via YAML or Java profiles |
| Custom profiles | A Rust trait, compiled in | YAML or Java, no recompile for YAML |
| Tile formats | MLT (default), MVT | MVT (default), MLT (from 0.10+) |
| Archives | PMTiles, MBTiles | PMTiles, MBTiles, files, and more |
| Merging at low zooms | Yes, for Shortbread's line and area layers | Not in its `shortbread.yml` |
| Planet builds | 21 min on 16 cores and 64 GB ([details](docs/planet/README.md)) | Routine |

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
- Disk and memory: temporary disk of about 3–4× the PBF size. A Romania build (335 MB PBF) peaks around 1.4–1.6 GiB of RAM. The planet (96 GB PBF) needs about 330 GB of free disk besides the PBF (250 GB of temporary data, then a 70 GB archive) and took 21 minutes in 64 GB of RAM; the heap peaks around 20 GB, and the rest goes to the page cache for the 55 GB node file, so less memory is slower (untested). Use an SSD, preferably NVMe.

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

**An OSM extract** (required). [Geofabrik](https://download.geofabrik.de) has extracts by continent, country and region. The full planet is at [planet.openstreetmap.org](https://planet.openstreetmap.org/pbf/) (about 90 GB).

```sh
curl -fLO https://download.geofabrik.de/europe/romania-latest.osm.pbf
```

**The ocean** (optional). rustile does not assemble the sea from OSM coastlines, so without these the `ocean` layer is empty from z6 up (and at every zoom without `--natural-earth`). Lakes and rivers come from OSM and are not affected. Two shapefile sets from [osmdata.openstreetmap.de](https://osmdata.openstreetmap.de/data/water-polygons.html): the simplified one for z0–9 (24 MB) and the full one for z10+ (935 MB).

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

**Land cover** (optional). OSM land use is patchy across the world and Shortbread only starts it at z7, so low zooms look bare. The [VersaTiles land cover](https://github.com/versatiles-org/landcover-vectors) fills the `land_cover` layer at z0–10 from ESA WorldCover satellite data. The full archive is 4.4 GB; [versatiles](https://github.com/versatiles-org/versatiles-rs) can fetch just the world at z0–8 and your own area at z9–10, about 400 MB for Romania:

```sh
url=https://download.versatiles.org/landcover-vector/landcover-vector.versatiles
versatiles convert --compress gzip "[,vpl](from_stacked [
  from_container filename='$url' | filter level_max=8,
  from_container filename='$url' | filter level_min=9 bbox=[20.2,43.6,29.8,48.3]
])" land-cover.pmtiles
```

Then pass `--land-cover land-cover.pmtiles` to the build.

**Time zones** (optional). The [timezone-boundary-builder](https://github.com/evansiroky/timezone-boundary-builder) polygons, oceans included (85 MB), fill the `timezones` layer:

```sh
curl -fLO https://github.com/evansiroky/timezone-boundary-builder/releases/latest/download/timezones-with-oceans.shapefile.zip
unzip -q -j timezones-with-oceans.shapefile.zip -d timezones && rm timezones-with-oceans.shapefile.zip
```

Then pass `--timezones timezones` to the build.

**Importance** (optional). [Nominatim's file](https://nominatim.org/release-docs/latest/customize/Importance/) (322 MB) rates 3.6 million Wikidata items by the links between their Wikipedia articles. It ranks POIs and places that have a `wikidata` tag, and brings well-known POIs into the tiles before z14. The server refuses `curl`:

```sh
wget https://nominatim.org/data/wikimedia-importance.csv.gz
```

Then pass `--importance wikimedia-importance.csv.gz` to the build. Nominatim states no licence for the file.

### 3. Build tiles

Written as a single static PMTiles file (use `.mbtiles` for MBTiles):

```sh
rustile build --osm romania-latest.osm.pbf -o romania.pmtiles \
  --water-polygons water-polygons-split-3857 \
  --simplified-water-polygons simplified-water-polygons-split-3857 \
  --natural-earth natural-earth
```

A build prints progress every 10 seconds. If a long build fails after rendering, rerunning the same command resumes from its checkpoint instead of starting over.

### 4. Serve the tiles

Any server that reads PMTiles or MBTiles works. For example [Martin](https://martin.maplibre.org), which serves every archive in a directory, named after the file (`romania.pmtiles` → `romania`), and picks up new and changed archives without a restart:

```sh
docker run --rm -p 3000:3000 -v "$PWD:/data" ghcr.io/maplibre/martin:2.1.0 /data
```

Martin 2.1.0 or newer is needed to serve MLT from MBTiles. A PMTiles file can also be put on any static file host or object storage and read directly by MapLibre with the [PMTiles protocol](https://docs.protomaps.com/pmtiles/maplibre).

### 5. Check the output

```sh
rustile inspect romania.pmtiles
rustile diff romania.pmtiles other-tool.pmtiles
```

`inspect` prints tile counts and sizes per zoom, features and bytes per layer, and the largest tiles. `diff` compares two archives layer by layer (see below).

## CLI reference

```
rustile build    Build a tile archive from an OSM PBF file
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
| `-o, --output <ARCHIVE>` | required | `.pmtiles` (one static file) or `.mbtiles` (SQLite). Written to `<output>.part`, then renamed. |
| `--water-polygons <PATH>` | none | osmdata `water-polygons-split-3857` (directory or `.shp`): the ocean at z10+. |
| `--simplified-water-polygons <PATH>` | none | osmdata `simplified-water-polygons-split-3857`: the ocean at z0–9. |
| `--natural-earth <DIR>` | none | Directory of Natural Earth shapefiles: the world's ocean, lakes, country borders and labels at z0–5, plus the `physical_labels` and `bathymetry` layers. With it, z0–5 covers the whole world. |
| `--land-cover <ARCHIVE>` | none | VersaTiles land cover, as `.pmtiles` or `.mbtiles` with MVT tiles: the `land_cover` layer, for the whole world at z0–5 and within the bounds at z6–10. An archive that stops before z10 has its deepest tiles cut up to fill the rest. The output's `attribution` metadata then carries the archive's credits. |
| `--timezones <PATH>` | none | [timezone-boundary-builder](https://github.com/evansiroky/timezone-boundary-builder) polygons (`timezones-with-oceans` shapefile, directory or `.shp`): the `timezones` layer. Clipped to the bounds. |
| `--importance <FILE>` | none | Nominatim's Wikipedia importance file, gzipped or not: fills `importance` in `place_labels`, raises it in `pois`, and shows named POIs from z10 (60 and up), z11 (50), z12 (45) or z13 (40). Reading it takes a few seconds. |
| `--bounds <W,S,E,N>` | PBF header bbox | Map bounds `min_lon,min_lat,max_lon,max_lat`. Without a header bbox, the bounding box of the nodes. Shapes such as the ocean are clipped to it, and no tiles are written outside it. |

**Tiles**

| Option | Default | Description |
|---|---|---|
| `--format <mlt\|mvt>` | `mlt` | Tile format. MLT is stored as is (it compresses internally); MVT is gzipped. |
| `--mlt-target <TARGET>` | `web` | What the MLT encoding is tuned for: `web` (MapLibre GL JS), `native` (MapLibre Native, tessellated polygons), `min-size` (fewest raw bytes), `diffable` (small binary diffs between builds), `fast` (quickest encoding). Each is an [`mlt-core` encoder profile](https://docs.rs/mlt-core/0.26.0/mlt_core/encoder/enum.Profile.html), where the codecs each one uses are listed. Ignored for MVT. |
| `--mlt-shared-dict` | off | Allow MLT shared string dictionaries. Needs MapLibre GL JS 6; no smaller on Shortbread. |
| `--min-zoom <Z>` | `0`, or `15` for standalone layers | Lowest zoom to write. |
| `--max-zoom <Z>` | `14`, or `15` for street or indoor builds | Highest zoom to write. |
| `--streets` | off | Add detailed street geometry to the Shortbread tiles at z15. Requires a maximum zoom of 15. |
| `--indoor` | off | Add the [indoor layers](#indoor-layers---indoor) to the Shortbread tiles at z15. Requires a maximum zoom of 15, which about doubles the archive (Romania: 334 to 655 MiB); the indoor layers themselves add 0.3 MiB. |
| `--streets-only` | off | Write only the eleven detailed street layers at z15. |
| `--indoor-only` | off | Write only the five indoor layers at z15, including building outlines. |
| `--no-merge` | off | Do not merge features at low zooms. Use it to compare feature counts with tools that do not merge. |

**Separate archives**

To rebuild and serve each set of layers independently, use the same OSM extract for three builds. See the [server rebuild guide](docs/server-rebuild.md) for deployment and construction road styling.

```sh
rustile build --osm data/in/romania.osm.pbf -o data/out/romania.pmtiles
rustile build --osm data/in/romania.osm.pbf --streets-only -o data/out/romania-streets-only.pmtiles
rustile build --osm data/in/romania.osm.pbf --indoor-only -o data/out/romania-indoor-only.pmtiles
```

Both standalone modes skip basemap generation and write only z15. They support MLT and MVT in either archive format. Use one standalone flag per build and pass any additional data sources to the basemap build.

In MapLibre, add each archive as a separate vector source. The basemap defaults to z0–14 and overzooms above z14. Point the [street layers](#street-layers---streets) and [indoor layers](#indoor-layers---indoor) at their respective sources. Keep road names (`street_labels`) on the basemap. A separate basemap lacks the `pois.level` attribute added by `--indoor`, so styles that show indoor shops may also show their basemap POIs.

**Detailed streets**

```sh
rustile build --osm data/in/romania.osm.pbf --streets -o data/out/streets.mbtiles
```

The same archive contains the usual Shortbread layers and eleven additional layers at zoom 15, described under [Street layers](#street-layers---streets). The extension supports MLT and MVT in either archive format. Add `--min-zoom 15` to build just the detailed zoom.

The [Martin style](viewer/streets.json) draws the extra layers and street names from a combined source named `streets`. [viewer/colorful-streets.json](viewer/colorful-streets.json) is a complete map: [VersaTiles colorful](https://github.com/versatiles-org/versatiles-style) for the Shortbread layers, with the detailed streets taking over from z16 (rebuild it with [viewer/colorful-streets.py](viewer/colorful-streets.py) after changing `streets.json`). Its fonts and icons load from tiles.versatiles.org. To render the example above from the repository root, run the following command and open [Basarab in Bucharest](http://127.0.0.1:3000/style/streets/static/26.06914,44.45043,18.05/800x550.png).

```sh
docker run --rm -p 127.0.0.1:3000:3000 -v "$PWD/data/out:/data:ro" -v "$PWD/viewer:/styles:ro" \
  ghcr.io/maplibre/martin:2.1.0-full --config /styles/martin.yaml
```

For an interactive 3D preview, see the [Grade viewer](viewer/structures/README.md). It uses the same tiles, with estimated bridge heights and tunnel entrances generated from connected roads and paths.

The extension keeps the street network in memory during the build. It has been tested on Monaco and Romania. Resource use on larger extracts is still unverified.

**Performance**

| Option | Default | Description |
|---|---|---|
| `--nodes <auto\|sorted\|packed\|dense>` | `auto` | Node store: `sorted` keeps sorted arrays on the heap (16 bytes per node, for small extracts); `packed` delta-codes groups of 64 ids into a memory-mapped file written once (about 5 bytes per node, for large extracts and the planet); `dense` memory-maps an array indexed by node id (8 bytes per possible id, a sparse file of about 110 GB). `auto` picks `packed` for inputs above 10 GB, else `sorted`. |
| `--store <spill\|fjall>` | `spill` | How rendered features are sorted on disk: an external merge sort, or a temporary fjall LSM tree. |
| `--sort-budget <MiB>` | input size | Memory for sorting (`spill` store): by default the size of the OSM input, between 256 MiB and an eighth of the RAM (at most 3 GiB). Peak use is about twice this. A larger budget writes less to disk. |
| `--tmp-dir <DIR>` | `<output>.tmp` | Where temporary data goes: the build works in `rustile-<output name>` inside it, deleted after a successful build. |
| `--progress <SECONDS>` | `10` | Seconds between progress logs of the long phases (percent, rate, time left); `0` turns them off. |

**Checkpoints.** When reading and rendering took over a minute, the rendered features are checkpointed in the temporary directory before encoding. If the build then fails or is killed, rerunning it with the same inputs, settings and binary skips straight to encoding. Otherwise the old temporary directory is deleted.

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

From z14, `buildings` keeps `dummy=1` and adds optional `height`, `min_height` and `roof_height` in metres, numeric `levels` and `min_level` from `building:levels` and `building:min_level`, and `roof_shape` from `roof:shape`. Heights include the roof. Missing measurements stay absent. Rebuild the basemap without extra flags to use the [MapLibre 3D example](docs/content/layers/land.mdx#buildings). The floor picker still uses the separate list of mapped floors in `indoor_buildings.levels`.

Roads appear earlier than in Shortbread. Motorways start at z4, trunk roads at z5, primary roads at z6, secondary roads at z7 and tertiary roads at z8. Residential areas start at z8, residential and unclassified roads at z11, and living streets at z12. Road labels keep their usual zooms. Custom styles need to allow these lower zooms to show the extra detail.

The `streets` layer includes OSM ways tagged `highway=construction` as `kind=construction`. The optional `construction` column carries the intended road class, including any `_link` suffix. Motorway, trunk and primary works start at z9, secondary and tertiary at z12, and other or unspecified classes at z13. The viewer draws orange dashes even at lane-level zooms. These ways have no detailed lanes. Proposed roads are omitted, and open roads with a `construction` tag keep their normal style. Rebuild the basemap to pick up this change.

Beyond the Shortbread values, `pois` also carries `leisure` = `park`, `garden` (named ones), `nature_reserve`, `playground` and `dog_park`, and `tourism` = `museum`, `gallery`, `aquarium` and `attraction`. Named national parks and protected areas (`protect_class` 1 to 5) are `nature_reserve` too. Named parks and reserves start once they are about 64 px wide, from z8 at the earliest.

`pois` and `place_labels` have one more column, `importance`, from 0 to 100. In `pois` it is the higher of two ratings: the Wikipedia one (`--importance`), and one for areas of a hectare or more, from 5 to 39 by size. It is absent when there is neither. Features are sorted by it, so the most important labels are placed first; to rank across tiles as well, set `"symbol-sort-key": ["-", 0, ["coalesce", ["get", "importance"], 0]]`. In `place_labels` it needs `--importance`, and only lifts places that are far better known than their population suggests.

### rustile's own layers

Filled from Natural Earth (`--natural-earth`), so they are empty without it:

| Layer | Geometry | Columns | Contents |
|---|---|---|---|
| `physical_labels` | points | `kind`, `name`, `name_en`, `name_de`, `rank` | Continents, oceans, seas, bays, straits, mountain ranges, deserts and islands. |
| `bathymetry` | polygons | `depth` | Ocean depth bands at z0–8, with `depth` from 200 to 10,000 m. |

Filled from the VersaTiles land cover (`--land-cover`), so it is empty without it:

| Layer | Geometry | Columns | Contents |
|---|---|---|---|
| `land_cover` | polygons | `kind` | Land cover at z0–10. `kind` is `forest`, `grassland`, `scrub`, `heath`, `farmland`, `marsh`, `swamp`, `bare_rock` (which includes sand), `residential`, `glacier` or `water`. Draw it below `land`, and drop it from z11, where OSM has the detail. Show the credit: © ESA WorldCover project 2021, CC BY 4.0. |

Filled from [timezone-boundary-builder](https://github.com/evansiroky/timezone-boundary-builder) (`--timezones`), so it is empty without it:

| Layer | Geometry | Columns | Contents |
|---|---|---|---|
| `timezones` | polygons | `tzid` | One polygon per IANA time zone at every zoom, such as `Europe/Bucharest`, or `Etc/GMT-2` at sea. |

To find the time zone of a place, query the `timezones` polygon under it, for example with MapLibre's `queryRenderedFeatures` or by decoding the tile. Do it at z10 or higher: like any polygon, a zone smaller than about 1 px is dropped.

Ski pistes and golf courses, in every build:

| Layer | Geometry | From | Columns | Contents |
|---|---|---|---|---|
| `piste_areas` | polygons | z12 | `kind`, `difficulty` | Pistes mapped with their width, larger ones first. |
| `piste_lines` | lines | z12 | `kind`, `difficulty`, `name`, `ref` | Pistes mapped as a line, which runs downhill. Many pistes have both an area and a line. |
| `golf_areas` | polygons | z14 | `kind` | In drawing order: `rough`, `driving_range`, `fairway`, `tee`, `green`, `water_hazard` (lateral ones too) and `bunker`. The course itself is `golf_course` in `land`. |
| `golf_holes` | lines | z14 | `ref`, `name`, `par` | The line of play, from the tee to the green. `ref` is the number of the hole. |
| `golf_labels` | points | z14 | `ref`, `name`, `par` | The middle of every hole with a number or a name, for a label that does not repeat in each tile. |
| `golf_pins` | points | z14 | `ref` | The flags. |

The `kind` of a piste is the OSM `piste:type`: `downhill`, `nordic`, `skitour`, `hike`, `sled`, `sleigh`, `ice_skate`, `snow_park`, `playground` or `connection`. `difficulty` is `novice`, `easy`, `intermediate`, `advanced`, `expert`, `freeride` or `extreme`, and absent when it is not mapped. A piste line without a name, `ref` or difficulty of its own takes that of its route relation.

The lifts are in `aerialways`, which beyond Shortbread has `name`, `name_en` and `name_de`, and the kinds `mixed_lift` and `magic_carpet`.

### Indoor layers (`--indoor`)

Five layers at z15 only, from OSM's [Simple Indoor Tagging](https://wiki.openstreetmap.org/wiki/Simple_Indoor_Tagging), with a tile extent of 8192 like the street layers. They hold what is tagged with `indoor` (except `indoor=no`) or `level`, plus `highway=corridor`. Few buildings are mapped inside: Romania has about 1,000 areas.

| Layer | Geometry | Columns | Contents |
|---|---|---|---|
| `indoor_areas` | polygons | `kind`, `room`, `name`, `ref`, `level`, `building` | `kind` is `level` (the outline of a floor, drawn first), `room`, `area`, `corridor` or `wall`. `room` is the OSM value, such as `toilets` or `stairs`. |
| `indoor_lines` | lines | `kind`, `conveying`, `level`, `building` | `kind` is `wall`, `footway`, `corridor`, `steps`, `escalator` or `moving_walkway`. `conveying` is the OSM value: the direction of the last two. |
| `indoor_points` | points | `kind`, `subkind`, `name`, `name_en`, `name_de`, `ref`, `level`, `building` | `kind` is `door`, `entrance`, `elevator`, or the OSM key of a place: `shop`, `amenity`, `office`, `healthcare`, `tourism`, `leisure` or `craft`. `subkind` is its value, such as `books`. |
| `indoor_labels` | points | `kind`, `room`, `name`, `name_en`, `name_de`, `ref`, `level`, `building` | Names and refs of `indoor_areas`, except of those that have a point in `indoor_points`. |
| `indoor_buildings` | polygons | `building`, `name`, `name_en`, `name_de`, `levels` | The outline of every building that a feature of the other layers is in. `levels` are the floors those features are on, ascending, such as `-1;0;1`. |

`building` says which building a feature is in, so that a map can switch the floor of one building and leave its neighbours alone: `"filter": ["all", ["==", ["get", "building"], 39714195], ["==", ["get", "level"], 1]]`. It is the same number in `indoor_buildings`: twice the OSM id of a way, or twice the id of a relation plus one. OSM does not link rooms to buildings, so rustile matches them by location. Of buildings inside of each other, the largest counts. About one feature in seven in Romania is in no building (steps, footpaths, platforms) and has no `building`; keep showing those by `level` alone.

A feature that spans several floors (`level=0;1`, `level=0-3` or `repeat_on`) is repeated on each of them, so one floor is `"filter": ["==", ["get", "level"], 0]`. `level` is a number and can be a fraction, such as 0.5 for a mezzanine. Without a tag it is 0; features whose `level` cannot be read are left out.

The Shortbread layers keep everything they have without the flag: indoor paths stay in `streets`, and indoor shops in `pois`. At z15, a feature in `pois` that `indoor_points` repeats has a `level` too: the lowest of its floors. Where a map draws `indoor_points`, `"filter": ["!", ["has", "level"]]` on `pois` leaves out the duplicates. Not every indoor shop is in `pois`, which only has the Shortbread values. The viewer has a floor picker for these layers: click a building, or move it to the middle of the map.

### Street layers (`--streets`)

Eleven layers at z15 only, added after the Shortbread layers when the build runs with `--streets`. They use a tile extent of 8192 (about 0.1 m per unit) instead of 4096, are not simplified, and road centrelines are straightened by 0.25 m before lanes are built, so edges stay straight when overzoomed to z20 and beyond. They are listed in drawing order, which is also their order in each tile. Within a layer, features are sorted by their OSM `layer`, so bridges draw above the roads they cross. Widths come from OSM tags (`width`, `width:lanes`, `lanes`, `sidewalk`, `cycleway`, `parking:*`, `busway`, ...), with defaults by road class where they are missing. [viewer/streets.json](viewer/streets.json) is a complete style for them.

At one-way forks, rustile uses OSM `type=connectivity` relations with a single via node when the direct lane connections agree with the lane counts and physical order. Movements that require a lane change do not determine the position of a divider. With missing or ambiguous connections, the renderer uses lane counts and road geometry. Where the mapped connections divide the lanes into separate groups, the branches run side by side until there is room for them to separate. At a shared merge the through lanes can continue into the middle of the wider road. Where two roads merge for a short stretch and split again, matching lanes stay side by side through both junctions. At junctions with four or more arms, lane dividers stop where shallow one-way approaches overlap.

Lane dividers stop where neighboring approaches share the same asphalt. A parking or cycle lane ending at a widening keeps its own edge separate from the new driving lane. Matching turn pockets can continue past a private entrance, even when the entrance splits the road into two OSM ways.

Elevated surfaces, edges and markings can carry a `profile` string linking them to the samples for one span. A junction can instead carry a fixed `height` in metres shared by all adjoining cuts. Both fields are optional.

Every layer except `lane_arrows`, `bridge_profiles` and `tunnel_portals` has these columns:

| Column | Type | Meaning |
|---|---|---|
| `kind` | string | What the feature is; the values per layer are below. |
| `layer` | integer | OSM `layer`, clamped to −5..5. |
| `structure` | string | `bridge`, `tunnel` or `covered`; absent at ground level. Roads with a negative `layer` and no `tunnel=no` or `cutting` count as tunnels. A `tunnel=yes` segment up to 80 m long with zero or missing `layer` is treated as `covered` at ground level if it crosses raised bridge centerlines and their decks cover more than half its length. |
| `structure_type` | string | The value of `bridge=*` or `tunnel=*` when it is not `yes`, such as `viaduct` or `building_passage`. |
| `surface` | string | The OSM `surface` value, such as `asphalt`, `sett` or `gravel`; absent when untagged. Only on the area layers (`pedestrian_areas`, `bridge_areas`, `street_surfaces`, `intersections`, `street_parts`). Strips take their way's value, and an intersection keeps it only when every road meeting there has the same one. |

| Layer | Geometry | `kind` values | Contents |
|---|---|---|---|
| `pedestrian_areas` | polygons | `pedestrian`, `footway`, `path`, `steps`, `sidewalk` | Pedestrian plazas (closed ways with `area=yes` or `area:highway`, and multipolygons, holes kept) and separately mapped footways, paths and sidewalks, buffered to their width with round ends so meeting paths join. Paths are clipped against carriageways at the same level. Shared walking and cycling paths use a pedestrian base with a green `cycle_track` strip on the right half looking along the way. This visual split also applies to unsegregated paths. The total width defaults to 3 m when unmapped. |
| `bridge_areas` | polygons | `deck` | Bridge outlines mapped as `man_made=bridge`. |
| `street_surfaces` | polygons | `road`, `parking` | `road`: the full cross-section of each road between junctions: carriageway, parking, cycle lanes and sidewalks. `parking`: parking lots (`amenity=parking`) with rounded outer corners, except underground, multi-storey, rooftop and building ones. |
| `intersections` | polygons | `carriageway`, `sidewalk` | Junction areas joining the road arms, with rounded corners and the sidewalk around them. Where a two-way road divides into matching one-way carriageways, the lanes stay side by side until there is room for a median, unless one of them has a sidewalk, parking or a shoulder on its inner edge. |
| `street_parts` | polygons | `driving`, `turn`, `bus`, `parking`, `cycle_lane`, `cycle_track`, `sidewalk`, `shoulder` | Single strips of a road's cross-section, also continued through intersections. On an explicitly two-way road with two lanes, a lone directional count of two conflicts with the total. Without direction-specific turn tags or a centre lane, we assign one lane each way. An explicit zero in the opposite direction takes precedence. Cycle lanes and tracks join a compatible strip straight across and round a shared curb; several can merge into one. A turn lane opens beside the through lanes even when OSM splits the turn lane across several ways. Where turn lanes of different widths open on both sides, the dividers between through lanes stay in place. Motorways get a lane of about 150 m before an exit and after an entry when OSM has only the slip road; bus lanes join only straight across, to a bus lane on the same side, without dashed borders. |
| `lane_markings` | lines and polygons | `center`, `lane`, `edge`, `stop`, `bus`, `cycle`, `parking`, `parking_space`, `crossing`, `cycle_crossing`, `step` | Pedestrian crossings (`crossing`) are filled zebra stripe polygons clipped to the carriageway, leaving curbs and traffic islands clear. At staggered junctions where a one-way street continues straight, we omit isolated centre lines shorter than a metre between the two side streets. Other kinds are lines, including lane dividers, stop bars and parking bay outlines. When a driving lane opens beside parking, the parking line follows the bays. At a fork where a middle lane ends, dividers stop short if they would cross into the gap. Where a road divides around a median and lane counts change, dividers continue only on the side with matching lane counts and stop clear of opposing traffic. If both carriageways widen, the join follows the straight lanes beyond the initial bend where space permits. Roads tagged `lane_markings=no` omit lane dividers and centerlines, including on tunnel approaches. Crossings come from `highway=crossing` nodes on the road (not `unmarked`, `no` or `informal`); the stripes follow the footways through the node when they show a clear direction, and run straight across the road otherwise. The bars always lie along the road, and a crossing mapped too close to a main road moves back onto its side street. Dashed `cycle_crossing` borders follow marked `cycleway=crossing` paths and inferred connections between compatible bike lanes or tracks. `highway=steps` get `step` lines across their width every 0.4 m, an illustrative spacing since OSM rarely gives the number of steps. |
| `structure_edges` | lines | `edge` | Outer edges of bridges and tunnels, for parapets or dashed tunnel outlines. |
| `lane_arrows` | points | — | Turn arrows on lanes with `turn:lanes`, near the end of the lane. Columns: `layer`, `structure`, `turn` (values from `sharp_left` to `sharp_right` joined with `;`, e.g. `left;through`) and `bearing` (direction of travel, degrees clockwise from north). |
| `signals` | points | `traffic_signals` | Nodes tagged `highway=traffic_signals` or `highway=stop`. |
| `bridge_profiles` | points | — | Elevated road, walking and cycling centre samples up to 5 m apart. Columns include OSM `layer`, estimated deck `height` above ground, slab `depth` and road `width` in metres, and `bearing` in degrees clockwise from north. The string `profile` identifies the span, `station` orders its samples from zero `path` marks independent walking and cycling spans, and `sidewalk` those mapped as separate sidewalks (`footway=sidewalk`), which a renderer can lay at the height of the road beside them. These estimates are for illustration only. |
| `tunnel_portals` | points | — | Samples of an open ramp from a tunnel mouth toward the surface. Group by `portal` (string), deduplicate by `station` (zero-based integer) and use `count` to check completeness. `run` and `depth` are the estimated length and depth in metres. `layer` is the tunnel's OSM layer. `strips` lists the cross-section left to right facing out of the tunnel, separated by vertical bars. Each entry contains comma-separated kind, width in metres and the marking on its right (`dash`, `solid` or empty). |

## Development

### Setup

See the [contributing guide](docs/content/contributing.mdx) for the development workflow. [mise](https://mise.jdx.dev) installs the toolchain (Rust, taplo, cargo-deny) and runs the project's tasks; `mise install` sets it up. The tasks also need `curl` and `unzip` to download data, and Docker to serve tiles and run the benchmark.

```sh
cargo build --release   # the binary is target/release/rustile
mise run check          # rustfmt, clippy, taplo, cargo-deny, then the tests
mise run fix            # apply clippy's fixes and format
```

### Workflow

The tasks keep inputs in `data/in/` and archives in `data/out/`, and run rustile through `cargo run --release`, which builds it first.

```sh
mise run data:romania        # or data:monaco (small, for trying things), data:planet (~90 GB)
mise run data:water          # the ocean
mise run data:natural-earth  # the world at z0–5
mise run data:land-cover     # satellite land cover at z0–10
mise run data:timezones      # the timezones layer
mise run data:importance     # ranks POIs and places
mise run build:romania       # Romania as MLT PMTiles in data/out/
mise run serve               # Martin on :3000 and the viewer on :8080
```

`mise run serve` starts `compose.yaml`: [Martin](https://martin.maplibre.org) serves every archive in `data/out/` on <http://localhost:3000>, and the viewer is at <http://localhost:8080>. Pick a basemap from the list, or open [Romania](http://localhost:8080/?source=romania). The viewer automatically loads matching standalone archives named `romania-streets-only` and `romania-indoor-only`. Combined archives still work. Use the Streets and Indoor menus to choose different sources or turn either off. Changing the basemap resets both menus to their defaults.

Enable **3D buildings** to tilt the map and show buildings from z14. [Open Monaco in 3D](http://localhost:8080/?source=monaco&3d=1#17/43.737/7.421/0/55). MapLibre GL JS 6.23.1 rounds the corners and shades the base of each wall with ambient occlusion. The viewer uses mapped heights where available, otherwise 3 m per level plus any mapped roof height. Where both are missing, the viewer assumes one 3 m storey above the base. Switch back to 2D for the indoor floor picker. Older archives with only footprints use this fallback for every building.

To share a specific combination, use [a URL with all three source names](http://localhost:8080/?source=romania&streets=romania-streets-only&indoor=romania-indoor-only#18/44.45043/26.06914). An empty parameter such as `&indoor=` turns that overlay off. Detailed streets replace road lines at z16. Labels stay on the basemap. The floor picker works from z15. At z16 and above, the viewer covers basemap POI dots inside buildings with mapped interiors so only points for the selected floor show there.

| Task | What it does |
|---|---|
| `data:monaco`, `data:romania`, `data:planet` | Download an OSM extract into `data/in/` |
| `data:water` | Download the OSM water polygons (ocean) |
| `data:natural-earth` | Download the Natural Earth shapefiles (z0–5) |
| `data:land-cover` | Download the VersaTiles land cover: the world at z0–8, and z9–10 within `LAND_COVER_BOUNDS` (`W,S,E,N`, default Romania) |
| `data:timezones` | Download the time zone polygons (`timezones` layer) |
| `data:importance` | Download Nominatim's Wikipedia importance file (ranks POIs and places) |
| `build:monaco` | Build Monaco as MLT and MVT PMTiles |
| `build:romania` | Build Romania as MLT PMTiles |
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
| `rustile-archive` | PMTiles and MBTiles writing and reading |
| `rustile-sources` | Shapefile sources: water polygons, Natural Earth, time zones |
| `rustile-shortbread` | The Shortbread profile |
| `rustile-streets` | Lane-level street geometry for `--streets`: cross-sections, junctions, markings, crossings |
| `rustile-cli` | The `rustile` binary: build (with the optional `--streets` stage), inspect, diff |

## License

[MIT](LICENSE).
