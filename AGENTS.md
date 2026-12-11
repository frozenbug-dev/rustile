# AGENTS.md

Guidance for coding agents (and humans) working on rustile. The README is for users; this file is for whoever changes the code. Open work is tracked in local, git-ignored plan files under `.agents/plans/` (`roadmap.md` for everything, `streets.md` for the street polygons port). They may be missing in a fresh clone.

## What rustile is

A single Rust binary that turns OpenStreetMap PBF data into vector tiles: [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 plus two layers of our own (`physical_labels`, `bathymetry`).

- **Tile formats:** MLT by default (`mlt-core`, wire format v1), or MVT.
- **Archives:** PMTiles or MBTiles.
- **Updates:** a build kept with `--persist` can apply OSM replication diffs, and `rustile update` rewrites only the changed tiles.

It is modelled on Planetiler, which is the reference both for behaviour and for benchmarks. The priorities, in order:

1. throughput and predictable memory;
2. MLT first;
3. exact incremental updates.

## Codebase structure

Cargo workspace, edition 2024, MSRV 1.90 (`rust-version`), `publish = false` everywhere. Shared dependencies are declared once in the root `Cargo.toml` under `[workspace.dependencies]`.

| Crate | Role | Key files |
|---|---|---|
| `rustile-core` | Feature model, `Profile` trait, layer schema, tile math, feature codec | `profile.rs` (the `Profile` trait), `source.rs` (`SourceFeature`, `ElementKind`), `feature.rs` (`FeatureCollector`, `EmittedFeature`, `RenderedFeature`), `schema.rs` (`LayerId`, `ColId`, `LayerSchema`), `tile.rs` (`TileCoord`, Hilbert `tile_id`), `codec.rs` (`encode_feature`) |
| `rustile-geom` | World geometry → tile pieces: simplify, clip, quantize, merge | `lib.rs` (`render`, `WorldGeom`, `RenderOptions`), `clip.rs`, `simplify.rs`, `merge.rs` (`i_overlay` unions, line merging), `measure.rs` |
| `rustile-osm` | PBF reading (`osmpbf` blobs on rayon), node stores, multipolygons | `nodes.rs` (`NodeStore`: sorted, dense or packed), `packed.rs` (the packed layout), `members.rs` (member ways on disk, `MemberIndex`), `multipolygon.rs` |
| `rustile-sort` | Sorts rendered features by packed key, spilling to disk | `lib.rs` (`pack_key`, `FeatureStore`), `spill.rs` (the default), `fjall_store.rs` (`--store fjall`) |
| `rustile-mlt` | MLT and MVT encoding through `mlt-core`'s `LayerWriter` | `lib.rs` (`TileEncoder`) |
| `rustile-archive` | PMTiles and MBTiles writing, reading and in-place updates | `lib.rs`, `mbtiles.rs`, `read.rs` |
| `rustile-sources` | Shapefile sources: osmdata water polygons (EPSG:3857) and Natural Earth (EPSG:4326) | `lib.rs` |
| `rustile-shortbread` | The Shortbread profile | `lib.rs` (layers via the `layer!` macro, `Profile` impl, `merge` rules), `areas.rs`, `lines.rs`, `points.rs`, `tables.rs`, `natural_earth.rs`, `tests.rs` |
| `rustile-cli` | The `rustile` binary: `build`, `update`, `inspect`, `diff` | `main.rs` (clap), `pipeline.rs` (build orchestration, `Renderer`, render constants, checkpoint and resume, fingerprint), `osm_source.rs` (the 3 OSM passes), `merge.rs` (low-zoom merging at encode time), `state.rs` (fjall update state), `update.rs`, `osc.rs` (change files and replication), `inspect.rs`, `diff.rs`, `progress.rs` |

Outside `crates/`:

- `bench/`: `compare.sh`, `measure.sh` and `summary.sh`, which benchmark rustile against Planetiler in Docker.
- `viewer/index.html`: a MapLibre GL JS 6.19 viewer for the archives served by Martin.
- `compose.yaml`: Martin 2.1.0 on `:3000` and the viewer on `:8080`.
- `.github/workflows/`: `ci.yml` (`mise run check`), `bench.yml` (Romania against Planetiler, on pushes to `master`), `docker.yml` (the image).
- `data/`: git-ignored. Holds `in/` (downloads), `out/` (archives served by `mise run serve`), `state/` (update state) and `bench/`.

### How a build flows

```mermaid
flowchart TD
    pbf[(OSM PBF)] --> p1
    shp[(Shapefiles:<br/>water polygons, Natural Earth)] --> shapes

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
    store --> runs["Sorted runs, k-way merged in tile order"]
    runs --> merge["Per tile: merge layers (Profile::merge),<br/>size filter after merging"]
    merge --> encode["TileEncoder: MLT or MVT"]
    encode --> archive[("Archive: PMTiles or MBTiles<br/>written to .part, then renamed")]

    p1 & p2 & p3 -. "--persist" .-> state[("Update state (fjall):<br/>nodes, ways, relations")]
    store -. "--persist" .-> features[("Update state:<br/>tiles, element_tiles")]
```

**The profile:**

- `Profile::process` runs once per element, from many threads, and must be a pure function of that element: its tags, its kept parent relations and its lazily built geometry. Incremental updates depend on this.
- Geometry is built only when the profile emits something, so elements that produce nothing never pay for node lookups.
- Layers and columns are fixed per profile (`LayerSchema`, `ColumnType`). `LayerId` is a position in `Profile::layers()`, and `ColId` is a position in the layer's columns.

**Keys:**

- **Packed key** (`rustile_sort::pack_key`): `tile_id << 32 | layer << 24 | (sort_key + 2^23)`. The layer takes 8 bits and the sort key 24 (clamped).
  - Tile ids are PMTiles Hilbert ids, so sorting by key gives the PMTiles write order.
  - `MAX_ZOOM` is 15, because z15 ids are below 2^31.
- **Source key:** `(id << 2 | kind) << 8 | seq`, with kind Node 0, Way 1, Relation 2, Shape 3. `seq` is the feature's index among its element's features.
  - Shape sources get ranges of 2^32 ids each (`shape_ids(n)`).
  - The update state uses the source key to find and delete an element's features.

**Render constants** (`pipeline.rs`, in tile units, where 1 px = 16 units at extent 4096):

| Constant | Value |
|---|---|
| Buffer | 4 px |
| Tolerance | 0.1 px, or 0.0625 px at the max zoom |
| Minimum size | 1 px, or 0.0625 px at the max zoom |

Merged layers skip the size filter at render time. They are filtered after merging instead.

**Update state** (`state.rs`): one fjall database. Its keyspaces are documented at the top of `state.rs`: `nodes`, `ways`, `node_ways`, `relations`, `way_rels`, `tiles`, `element_tiles` and `meta`. `update.rs` describes the update algorithm in its module doc.

## Rules

### Code

- **Lints are strict.** The workspace has clippy `pedantic` turned on and CI runs `-D warnings`. Some numeric-cast and naming lints are allowed in the root `Cargo.toml`.
  - Also enforced: `unreachable_pub`, `missing_debug_implementations`, `unused_qualifications`, and `unsafe_op_in_unsafe_fn = deny`.
  - Every `unsafe` block needs a `// SAFETY:` comment (`undocumented_unsafe_blocks`).
  - No `dbg!`, `todo!`, `print!` or `eprint!`. Log through `tracing` (`info!` with structured fields such as `elapsed = ?t.elapsed()`). The only exception is the CLI's report output in `inspect` and `diff`, which is built into a string and printed once under `#[expect(clippy::print_stdout)]`.
- **Formatting:** `rustfmt.toml` sets style edition 2024 and max width 100. TOML is formatted with taplo.
- **Visibility:** use `pub(crate)` inside `rustile-cli`; keep crate APIs small.
- **Doc comments say what something is and why, in plain sentences.** Comments explain decisions and pitfalls, not what the code does. Units are always stated: world coordinates (0..1, y south), Web Mercator metres, tile units or pixels of a 256 px tile.
- **Determinism is a feature.** The same input and settings must produce byte-identical archives, regardless of thread count, store backend (`spill`/`fjall`) or node store. Several tests and checks rely on this, and so does the update guarantee. Never let output order depend on hash-map iteration, thread scheduling or an unstable sort of equal keys.
- **Performance changes are measured.** Run Romania before and after (wall time and peak RSS), and confirm the output is byte-identical unless the change is meant to alter it. Record notable numbers in the commit message or the README.
- **Dependencies:** add them to `[workspace.dependencies]`, avoid default features you don't need, and keep `cargo deny check` green. Licenses are allow-listed in `deny.toml`, and sources must be crates.io.

### Shortbread behaviour

- Follow the [Shortbread 1.0 spec](https://shortbread-tiles.org/schema/1.0/) first, then Planetiler's `shortbread.yml` where the spec is silent.
- Known deliberate deviations from Planetiler are listed under Knowledge below. Don't "fix" them to match Planetiler.
- A change to profile output should come with a test in `rustile-shortbread/src/tests.rs` and, if it changes counts, a note from `rustile diff` against Planetiler.

### Commits and docs

- Commit subjects are one plain sentence describing the change. Add the milestone in parentheses when there is one, e.g. `(M6)`. The body holds the details, with numbers when relevant.
- Commit or push only when asked, and branch first if you are on `master`.
- In the README and plan files, each paragraph goes on one line (no hard wrapping).
- When a milestone item is done, remove it from `.agents/plans/roadmap.md` (or the plan it belongs to). If something learned is worth keeping, add it to Knowledge below instead.

## Testing

```sh
mise run check     # fmt check, taplo, clippy -D warnings, cargo deny, cargo test --workspace (what CI runs)
mise run fmt       # format Rust and TOML
mise run fix       # clippy --fix, then fmt
```

- **Unit tests** live next to the code (`#[cfg(test)]`), plus `tests.rs` modules in `rustile-shortbread` (profile behaviour per tag combination) and `rustile-osm`.
- **End-to-end:** `pipeline.rs` `monaco_mlt_and_mvt_agree` builds Monaco as MLT and MVT and checks that both decode to the same features. It **silently passes when `data/in/monaco.osm.pbf` is missing**, so run `mise run data:monaco` once locally. CI downloads it.
- **Manual checks for larger changes:**
  - **Byte identity:** build Romania (`mise run data:romania data:water`) before and after the change, then `cmp` the two `.pmtiles` files. Compare PMTiles, not MBTiles: SQLite files differ in layout even when the tiles are the same.
  - **Look at it:** `mise run build:monaco` or `build:romania`, then `mise run serve`, and open <http://localhost:8080/?source=…>.
  - **Statistics:** `rustile inspect <archive>` gives tiles and bytes per zoom, features and bytes per layer, and the largest tiles.
  - **Against Planetiler:** `mise run bench:romania` builds both, then `mise run diff:romania` compares layer summaries. Use a `--no-merge` build for comparable counts. The `bench.yml` workflow does the same on every push to `master` that touches the code.
  - **Updates must stay exact.** Build an old extract with `--persist`, apply a diff with `rustile update --osc`, and compare the result tile for tile against a fresh build of the same PBF patched with `osmium apply-changes`. Pass `--bounds` explicitly, because osmium drops the header bbox. Re-applying a diff must change nothing.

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

  The version is part of the build fingerprint (checkpoint and resume) and of the update state, so a new version invalidates old checkpoints.
- **Bump the Rust toolchain in the `Dockerfile`'s `rust:<ver>-alpine` image deliberately.** `mise.toml` uses `rust = latest` for development.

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

- **Spill sort is the default.** 4 MiB writer buffers fill 256 MiB chunks, each chunk is sorted in parallel into a run, and the runs are k-way merged. Each feature is written once and read once.
  - `--sort-budget` defaults to 1/8 of RAM, clamped to 256 MiB–3 GiB.
  - fjall is slower for this, because of its journal and compaction.
- **fjall FIFO compaction lost data in a test,** and it would also hit the L0 write halt at planet scale. Don't use it.
- **Bulk-loaded fjall tables sit in the last LSM level,** where fjall neither pins nor caches filters, so point lookups read multi-MB bloom filters. The state keyspaces use `expect_point_read_hits`, which took the update render phase from 33 s to 0.9 s.
  - The exception is `node_overlay` (nodes changed by updates), where nearly every lookup misses: it keeps its filters and pins them on every level (`filter_block_pinning_policy(PinningPolicy::all(true))`). Without filters, a second planet update spent half an hour on lookups. With unpinned filters, once compacted to the last level, every lookup re-read an 8.9 MB filter block: over 30 minutes, then a checksum error. fjall stores keyspace options at creation, so changing them needs a new keyspace name and a migration (see `State::open_db`).
- **fjall ingests a keyspace on one thread.** The big state tables (`ways`, `node_ways`, `way_rels`, `tiles`, `element_tiles`) are split into 8 keyspaces by a hash of the key's first id, each fed by its own external sort (`PartSorter` in `state.rs`) and ingested on its own thread. One keyspace took 487 s for Europe's 4.95 billion `node_ways` keys; 8 keyspaces behind one merge thread 247 s.
- **The state keeps the build's packed node file** (`nodes.packed`, linked from the work directory) instead of writing the nodes into fjall, which took 5 minutes on one thread and about 60 GB for Europe. The `nodes` keyspace only holds nodes changed by updates (empty value: deleted).
- **Updates copy raw tile bytes** from the old archive instead of looking up each tile through a reader: 8 s → 0.3 s.
- **mimalloc** is the global allocator. It took a native Romania MLT build from 8.1 s to 6.3–6.9 s.
- **The packed node store** (`--nodes packed`, chosen by `auto` for inputs above 10 GB) delta-codes each PBF block's nodes into groups of 64 ids, in a file written once in order and then memory-mapped. On Europe it took the build from 11:36 to 6:11 against dense, with byte-identical output: an 18 GB file instead of about 50 GB touched of a 108 GB sparse file, and 0.9M major page faults instead of 47M. It needs a file sorted by id. `--persist` works with sorted or packed, not dense.
  - Frame-of-reference bit packing per group came out worse (about 5 B per node against 4.5 B for delta varints): consecutive ids interleave uploads made far apart at the same time. Storing only the nodes the profile needs saved only 7% on Europe, not worth another pass over the ways.
- **Sort runs leave the page cache once written** (`fdatasync`, then `POSIX_FADV_DONTNEED`). On the planet, runs written at 100 MB/s pushed the memory-mapped node file (55 GB) out of the cache: pass 2 stalled at 68% with 95% of CPU time in the kernel reclaiming pages.
- **The PBF is read with drop-behind** (`DropBehind` in `rustile-osm`: `POSIX_FADV_DONTNEED` every 64 MiB). Each pass reads the file once; its fresh pages otherwise fill the cache as the youngest generation and the node file is evicted first. On the planet capped at 60 GB, the start of the ways in pass 2 had minutes of every thread reclaiming pages; dropping the PBF took the build from 25:41 to 21:00. With `--persist` it does not help yet: pass 2 still has 10–20 minutes of reclaim (47:33 and 57:07 builds, against 48:55 with `MADV_RANDOM`). Not yet diagnosed: the way-load sort runs are already dropped from the cache.
- **Don't `madvise(MADV_RANDOM)` the node file.** With MGLRU (Fedora's default), the kernel does not collect accessed bits from `VM_RAND_READ` mappings, so their pages look unused and are evicted first. Europe went from 13k to 9.6M major faults; the planet build from 25:41 to 37:10.
- **The dense node store** (`--nodes dense`) is a memory-mapped sparse file indexed by node id (8 bytes per possible id). On an extract nearly every page gets touched, so it thrashes the page cache.
- **The work directory is always our own** (`<output>.tmp`, or `rustile-<name>` inside `--tmp-dir`), because it is deleted at the end. An earlier bug deleted `/tmp` itself.
- **Archives are written to `<output>.part` and renamed,** so Martin never sees a partial file.

### Geometry and merging

- **Merging, chosen per layer by `Profile::merge`, applies at z14 and below.**
  - Lines are joined head to tail and never reversed (oneway streets, river flow), only where exactly two ends meet. They are then simplified again.
  - Polygons are unioned with `i_overlay` using the NonZero fill rule, then each ring is simplified. Rings under 1 px² are dropped.
- **Size filtering for merged layers happens after merging and works on connected networks.** Filtering each OSM way before merging left gaps in roads at low zooms.
- **Clipping and borders:** Sutherland–Hodgman leaves zero-width bridges along the tile border. At the last tile, those rings go through `i_overlay` to separate the parts. Without this, `land` multipolygon counts were far off Planetiler's.
- **Tiles outside the bounds are skipped,** as Planetiler does. A long ferry once produced about 740 empty z14 tiles in the Black Sea.

### Shortbread against Planetiler (deliberate)

**Where we follow the spec and Planetiler's `shortbread.yml` does not:**

- aerialway `rope-tow`;
- the `buildings.dummy` column;
- land zooms: farmland and residential from z10, park, grass and meadow from z11;
- `school` and `sports_centre` in `sites`;
- `path` from z13 in `streets` and z14 in `street_labels`;
- `river` as a water kind;
- empty strings for an absent `surface`, `bicycle` or `horse`;
- `public_transport` kinds.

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

### Updates

- **Updates are exact.** Romania plus a one-day diff is byte-identical to a fresh build of the patched PBF, and takes about 3 s. Europe plus 20 hours of official OSM minutely diffs (4.9M nodes, 750k ways, 88k relations, not clipped to Europe) matches a fresh build of the osmium-patched PBF in all 22.5M tiles, and takes 2:42.
- **Look up state keys in sorted order and in parallel** (`lookup_sorted` in `update.rs`). In hash order on one thread, the Europe update above spent over 70 minutes reading and checksumming a block from disk per node.
- **An interrupted update is finished by the next one.** The first commit stores the affected elements, the tiles that lost features and the change files (`pending` in `meta`); the steps after it can be repeated. The test `interrupted_update_is_finished_by_the_next` deletes ways on purpose: tiles that only lose features are the ones a plain rerun would miss.
- **Planet files carry no replication URL.** Follow `https://planet.openstreetmap.org/replication/day` (or `hour`, `minute`) with `rustile update --replication-url ... --sequence N`, where N is the last diff ending at or before the file's timestamp.
- **A change to a large merged polygon dirties many low-zoom tiles.** They are encoded again from the stored pieces.
- **With `--osc`, the recorded replication sequence does not advance.** Re-applying later diffs is harmless.
- **On Docker Desktop, SQLite locks don't cross into the VM.** About 0.5% of Martin's requests fail during the ~0.1 s commit. On one Linux host, they wait instead.

### Benchmarks (Romania, same Docker VM: 4 CPUs, 8 GB)

| | wall time | peak RSS |
|---|---|---|
| rustile MLT | ~10 s | ~1.4 GiB |
| Planetiler MLT | ~53 s | ~2.2 GiB |
| rustile MVT | ~15 s | ~1.5 GiB |
| Planetiler MVT | ~38 s | ~2.2 GiB |

Natively on an Apple M5: about 5–7 s for MLT. The README has the current figures. Update them when performance changes.
