# rustile — plan

A Planetiler-style vector tile generator written in Rust, MLT-first.

## Decisions

| Topic | Decision |
|---|---|
| MLT encoding | [`mlt-core`](https://docs.rs/mlt-core) (0.26) via its streaming `LayerWriter`; wire format **v1** only (v2 is unstable and unreadable by renderers) |
| MVT | Also emitted, via `LayerWriter::write_mvt`, as a baseline for diffing and benchmarking |
| Schema | [Shortbread](https://shortbread-tiles.org/schema/1.0/) v1.0 |
| Profiles | Rust trait only. No YAML or Lua |
| Priority | Throughput and memory first; incremental updates from OSM diffs second, designed for but not built first |
| Data ladder | Monaco → Romania → (later) planet |
| Archive | PMTiles first; MBTiles or a directory output later (needed for updates) |
| Viewing | Martin in `compose.yaml` serving `data/out/` |

### Why rustile exists, given Planetiler already writes MLT (v0.10+)

- **MLT-first pipeline.** Features go straight from the profile into columnar layer writers. MLT is not an afterthought converted from MVT.
- **Encoder profiles chosen per renderer.** `mlt-core`'s `Profile::Web` skips tessellation (GL JS ignores triangles) and skips FastPFOR and FSST, which lose bytes after HTTP compression. `Profile::Native` tessellates. `MinSize` and `Diffable` are also available. We expose these as targets.
- **Shortbread knows its schema up front**, so column types are fixed per layer. Later we can feed cross-tile statistics into the encoder: shared dictionaries and stable encodings (to be upstreamed to `mlt-core` where it makes sense).
- **A single static binary**: no JVM, predictable RAM, built to be fast.
- **An incremental-update path** (milestone M6), which Planetiler does not have.

## Architecture

```
Sources ─► Reader ─► Profile ─► Geometry ─► Feature sort ─► Tile assembly ─► Archive
OSM PBF    parallel  Shortbread  project,    external sort   per tile+layer:   PMTiles
water poly blocks    (Rust       simplify,   by packed key   post-process,
NatEarth             trait)      clip, quant (tile,layer,    LayerWriter→MLT,
                                             sort key)       compress, dedupe
```

### OSM reading (two passes)
1. **Pass 1:** stream the PBF in parallel blocks. Store node locations in a `NodeStore`: a sorted array for extracts, a memory-mapped dense array indexed by node id for the planet. Record way ids needed by multipolygon relations and the relation info the profile asks for.
2. **Pass 2:** build ways and multipolygons, then call `Profile::process(&SourceFeature, &mut FeatureCollector)`.

### Feature encoding and sorting
- The profile emits features with a layer, a min and max zoom, attributes (typed per the layer schema), a sort key, and geometry options (buffer, min size, simplify tolerance).
- For each zoom, the geometry pipeline projects to Web Mercator, simplifies, then clips with a scanline tiler. The tiler splits each feature into per-tile pieces, quantizes them to the extent, and fills fully covered tiles quickly.
- Each piece is serialized compactly (geometry varints plus attribute ids) under a `u64` key packing (tile id on a Hilbert curve, layer, sort key). We store the pieces in memory chunks, sort them in parallel, spill them to disk, and k-way merge. Keeping the source element id on each piece leaves the update path (M6) open.

### Tile assembly
- Tiles are grouped from the merged stream, then each layer runs through post-processing (line and polygon merging per Shortbread). Its features go into a reused `LayerWriter`, which emits `encode(EncoderConfig)` for MLT or `write_mvt` for MVT.
- Tiles are compressed (gzip by default) and deduplicated by hash, which helps with ocean and land fill tiles. They are written in Hilbert order to PMTiles.

### Crates

| Crate | Role |
|---|---|
| `rustile-core` | Feature model, `Profile` trait, tile math, config, stats |
| `rustile-geom` | Projection, simplification, scanline tiler, validity fixes (`geo`, `i_overlay`) |
| `rustile-osm` | PBF reader, `NodeStore`, multipolygon assembly |
| `rustile-sort` | External sort and merge of encoded features |
| `rustile-mlt` | `mlt-core` integration, encoder config, schema → columns |
| `rustile-archive` | PMTiles (`pmtiles` crate), later MBTiles and directory output |
| `rustile-cli` | `rustile` binary (`clap`) |
| `rustile-shortbread` (M2) | The Shortbread profile |

## Milestones

### M0 — scaffold ✅
- [x] Workspace and crates
- [x] Smoke test for `mlt-core` `LayerWriter`
- [x] `compose.yaml` running Martin, plus mise tasks to download data
- [x] fmt and lint tooling: rustfmt, clippy (pedantic, workspace lints), taplo, cargo-deny via `mise run fmt|lint|fix|check`
- [x] CI running `mise run check` (GitHub Actions; downloads Monaco for the end-to-end test)
- [ ] Bench harness (`hyperfine` and peak RSS), moved to M3

### M1 — Monaco end to end ✅
- [x] Parallel two-pass PBF reader (`osmpbf` blobs on rayon), sorted in-memory node store
- [x] Shortbread subset from nodes and ways: `land`, `water_polygons`, `water_lines`, `streets`, `buildings`, `pois`, `place_labels`, with per-attribute min zooms
- [x] Projection, Douglas–Peucker simplification, per-tile clipping (Liang–Barsky lines, Sutherland–Hodgman polygons), quantization, ring winding
- [x] In-memory sort by packed `(tile id, layer, sort key)` key, `LayerWriter` → MLT or MVT, PMTiles with deduplication
- [x] `rustile inspect` decodes every tile; a test checks that the MLT and MVT builds of Monaco decode to the same features
- [x] Martin (pinned 1.16.1) and `viewer/` (MapLibre GL JS 5.24.0) in `compose.yaml`
- Monaco: about 30 ms for the whole build. MLT 0.18 MiB raw against MVT 0.47 MiB raw (0.21 MiB gzipped)
- Checked in the browser (MapLibre GL JS 5.24.0 through Martin): the MLT and MVT archives render the same image, with the same features decoded per layer
- Learned: `mlt-core` 0.26's shared string dictionaries write non-nullable struct fields, which GL JS 5.24 rejects ("Currently only optional string fields are implemented for a struct"). They are off by default (`--mlt-shared-dict` turns them on). GL JS 6.19 decodes them (checked in M4), but they gain nothing on Romania, so they stay off.
- Learned: Martin rejects gzipped MLT, so MLT tiles are stored uncompressed (as the `pmtiles` writer does by default). Archive size comparisons should use the gzipped MVT size.

### M2 — Shortbread correctness (mostly done)
- ✅ Full Shortbread v1.0 profile: 26 layers, in `rustile-shortbread` (`areas.rs`, `lines.rs`, `points.rs`)
- ✅ Multipolygon assembly: rings joined by node id, nested by containment. Boundary relations give `boundaries` lines (parent relation tags) and `boundary_labels`
- ✅ Ocean from OSMData water polygons (EPSG:3857 shapefiles, `rustile-sources`): simplified polygons for z0–9, full polygons for z10+, clipped to the extract bounds
- ✅ Simplification, clip buffer, min-size filter, point-on-surface for area labels
- ✅ `rustile inspect` prints stats per zoom and per layer, plus the largest tiles
- ✅ Viewer style covers ocean, sites, boundaries, piers, dams, ferries, aerialways and labels
- ✅ Line and polygon merging below z14, chosen per layer by `Profile::merge`. Features with equal attributes are grouped per tile.
  - Lines are joined head to tail, never reversed (oneway streets, river flow), only where exactly two ends meet, then re-simplified.
  - Polygons are unioned with `i_overlay` (non-zero fill), which drops shared edges.
  - Romania: the archive drops from 409.9 to 386.1 MB, and z7–z13 totals drop 10–17%. The largest tile, 7/72/45, goes from 510 to 431 KiB: `land` falls from 2,707 features / 249k vertices to 1 / 211k. The build still takes about 7 s.
  - Planetiler's shortbread.yml does no merging. Its 7/72/45 is 659 KiB (MVT).
  - `Profile::merge` also returns the tolerance in pixels. Merged polygons are simplified ring by ring after the union, and rings under 1 px² are dropped. Shortbread uses 1 px for `land` and `sites` below z13 (tilemaker's Shortbread config uses about the same) and 0.1 px elsewhere.
  - Merged layers skip the render-time size filter; after merging, connected line networks (lines sharing a vertex) shorter than the minimum and rings under it squared are dropped instead. Judging single lines was not enough: a piece between two junctions (where slip roads meet) cannot be joined and was dropped on its own. Before, every OSM way under 1 px was dropped first, which left gaps in roads at low zooms (a road is split into many short ways at bridges and tag changes).
  - With that, the Romania archive drops from 386.1 to 346.9 MB. z7 goes from 1385 to 254 KiB, z8 from 2668 to 698 KiB, z12 from 41.2 to 29.0 MB. The largest low-zoom tile is now 57 KiB (z10); every larger tile is a z14 tile of buildings and addresses. The build time is unchanged.
- ✅ Natural Earth for z0–5 (`--natural-earth data/in/natural-earth`, `mise run data:natural-earth`)
  - 110m → z0–1, 50m → z2–3, 10m → z4–5, read in EPSG:4326 by `rustile_sources::read_shapes`.
  - Fills Shortbread layers only: `ocean`, `water_polygons` (lakes, z0–3), `boundaries` (admin 2
    land lines; disputed / indefinite / line of control → `disputed`), `boundary_labels`
    (countries, at NE's label point). OSM's world-wide features (ocean, country borders and
    labels) then start at z6. There is no "continents" layer in Shortbread: land is the
    background wherever there is no ocean.
  - With it, every tile at z0–5 is written for the whole world (not only the extract's bounds),
    and the archive bounds are the world.
  - Two layers of our own beyond Shortbread (ignored by Shortbread styles):
    - `physical_labels` (points: `kind`, `name`, `name_en`, `name_de`, `rank`): continents,
      oceans, seas, gulfs, bays, straits, mountain ranges, deserts, islands, ... from the 10m
      geography region and marine polygons, between NE's `min_label` and `max_label` zooms.
    - `bathymetry` (polygons: `depth` 200…10000 m), stacked bands from NE 10m, z0–8, merged per
      tile with 1 px tolerance; sort key = depth so deeper bands draw on top.
  - Romania: +0.5 s to read (295k features, mostly bathymetry), z0–5 4.6 MB (was 1.3 MB without
    the two new layers); bathymetry 2.3 MB, physical labels 155 KB in all.
- ✅ Diff harness against Planetiler's Shortbread output: `rustile diff A B` (and `mise run diff:romania`). Matching tiles feature by feature is not possible (clipping and merging differ), so it summarises each layer and compares the summaries: zoom range, features and vertices per zoom, geometry types, columns, and values with their counts and first zoom. Build with `--no-merge` for comparable counts.
  - Fixed: features reaching past the bounds got tiles there (the Constanța–Poti ferry put about 740 z14 tiles in the Black Sea). Tiles outside the bounds are now skipped, as Planetiler does.
  - Where we follow the spec and Planetiler's `shortbread.yml` does not: aerialway kind `rope-tow`, the `buildings.dummy` column, land zoom levels (farmland and residential from z10; park, grass and meadow from z11), `school` and `sports_centre` in `sites`, `path` from z13 in `streets` and z14 in `street_labels`, `river` as a water kind, empty strings for absent `surface`, `bicycle` and `horse`, and the `public_transport` kinds (Planetiler adds shelters, taxis and more).
  - Judgement calls, where the spec is silent:
    - `highway=service` polygons need `area=yes`. Planetiler also takes closed service ways, which are mostly parking-aisle loops.
    - Closed `waterway=dam` and `man_made=pier` ways are polygons only. Planetiler also emits them as lines.
    - The ocean uses simplified water polygons below z10. Planetiler uses full detail everywhere.
    - Water labels start once the water body is about 32 px across. Planetiler puts nearly all of them at z14.
    - `boundary_labels.way_area` is Web Mercator hectares, like `water_polygons.way_area` (the spec says Mercator for water and only "ha" for boundaries). Planetiler's is about half ours at Romania's latitude, i.e. true area.
  - Resolved: 7% more `boundaries` lines than Planetiler (1.30x at admin level 2). Planetiler's
    `shortbread.yml` takes boundaries from way tags; we take them from relations, as the spec
    says. In Romania 188 ways of country relations carry no boundary tags: the Danube and Prut
    river borders (`waterway=river` ways) and maritime borders. Planetiler misses those; admin
    level 4 matches (25 untagged ways).
  - ✅ Clipping now splits polygons that the tile border cuts into parts. Sutherland–Hodgman
    joins them with zero-width bridges along the border; at the last tile, rings with two edges
    over the same stretch of the border go through `i_overlay` and come out as separate parts.
    `land` and `buildings` multipolygon counts now match Planetiler (`land` was 1,030 vs 105k).
    Romania: size and time unchanged within noise.
  - Remaining layer gaps against Planetiler (Romania, z14), checked against how each is mapped:
    - Fixed: multipolygon relations with `highway=pedestrian|service` are areas without
      `area=yes` (95 relations were dropped); closed `man_made=breakwater|groyne` ways without
      `area=yes` are ring-shaped lines, not polygons (33 ways). Pedestrian areas now match.
    - Planetiler's side, kept as is: its `geometry: line` also turns closed ways into lines, so
      closed dams (126 ways) and piers (97) are both a polygon and a line there (`dam_lines`
      0.76x, `pier_lines` 0.84x), and ring breakwaters are also polygons (`pier_polygons`
      breakwater 0.87x); it fills closed `highway=service` loops without `area=yes` (1,412
      ways) as `street_polygons` (service 57 vs 1,676). The spec says only "mapped as lines" /
      "mapped as polygons", so we follow OSM's area conventions.

Romania results (Apple M5, `--format mlt`, web target, with ocean):

| | MLT | MVT |
|---|---|---|
| Wall time | 12.1 s | 14.9 s |
| Peak RSS | 4.8 GB | — |
| Tiles | 279,700 | 279,700 |
| Archive | 393 MiB (uncompressed) | 369 MiB (gzip) |

Breakdown: pass 1 (nodes and relations) 2.9 s, pass 2 (ways) 3.3 s, relations 0.5 s, water 0.9 s, sort 0.3 s, encode and write 2.5 s.
**Finding:** uncompressed MLT is larger than gzipped MVT. This drives M4: tune per-column encodings, shared dictionaries once GL JS supports them, and possibly brotli once Martin allows compressed MLT.

### M3 — Performance
- ✅ External sort with disk spill (`rustile-sort`, `--store spill`, `--sort-budget` in MiB)
- ✅ Benchmark harness: `mise run bench:romania` (`bench/compare.sh`) runs rustile and Planetiler in the same Docker VM and writes results to `data/bench/`
- ✅ mimalloc as the global allocator
- ✅ Memory-mapped dense node store (`--nodes dense`; `auto` picks it for inputs above 10 GB). Tested only on Monaco so far: on an extract it touches most pages of the sparse file.
- ✅ Relation member ways kept as node ids in a memory-mapped temp file and resolved in pass 3, instead of coordinates on the heap
- ✅ Tile encoding overlaps with reading the sorted runs (a reader thread and a channel of one batch)
- ✅ `MemberIndex` (way → relations) is one sorted array: 16 bytes per membership, no allocation per way
- ⬜ A planet run on a server (`mise run build:planet`, Linux), to validate the projection below
- **Done when** a Romania build beats Planetiler (Shortbread, same machine) on wall time and peak RSS ✅, and we have a projection for the full planet

Baseline, 2026-12-09. Romania, Shortbread with the ocean, the same bounds (`--bounds 20.24181,43.612466,30.27896,48.269483`, Planetiler's bounds from the PBF header). Planetiler 0.10.3-SNAPSHOT (image `latest`, 26.04) runs its bundled `shortbread.yml`. Both run in the Docker VM (4 CPUs, 8 GB) with temp and output files inside the container; peak RSS is sampled from `/proc/<pid>/status` VmHWM.

| | Planetiler MVT | rustile MVT | Planetiler MLT | rustile MLT |
|---|---|---|---|---|
| Wall time | 40.7 s | 21.4 s | 51.9 s | 17–19 s |
| Peak RSS | 2.27 GiB | 7.1 GiB | 2.39 GiB | 6.7–7.0 GiB |
| Tiles | 128,024 | 129,941 | 128,024 | 129,941 |
| Features | 11.29M | 10.83M | 11.29M | 10.83M |
| Archive | 430 MB | 385 MB | 366 MB | 410 MB |

Natively on the Apple M5 (10 cores), rustile takes 11.6 s for MLT and 15.3 s for MVT. macOS reports 4.8 to 5.2 GB peak RSS there, which memory compression understates.

- **Wall time:** rustile is already 2–3× faster.
- **Memory:** rustile uses about 3× more. It keeps every rendered feature on the heap as nested `Vec`s. Planetiler serializes features compactly (840 MB) into memory-mapped temp storage.
- **First fix:** a compact feature encoding (an arena of zigzag and varint geometry per thread, with only `(key, offset)` pairs sorted), freeing the node and way stores before encoding, and spilling to disk above a budget.
- **Parity gap:** Planetiler has 4.01M `streets` features to our 3.57M. Planetiler's MLT is 11% smaller than ours, even with its `mlt_*` encoding options off. Both feed into M2's diff harness and M4.

**Step 1, fjall feature store (2026-12-09).** Rendered features are encoded compactly (`rustile_core::encode_feature`: zigzag varint delta coordinates and tagged attributes) and written to a temporary fjall keyspace under 24-byte keys: packed key, source key, writer id and sequence. Iterating the keyspace yields tiles in order. The node store is now built from the decoded blocks without copying. The output is byte-identical to the in-memory build.

| Same VM, same bounds | Planetiler MVT | rustile MVT | Planetiler MLT | rustile MLT |
|---|---|---|---|---|
| Wall time | 40.7 s | 24.5–25.1 s | 51.9 s | 20.4–21.4 s |
| Peak RSS | 2.27 GiB | 1.37–1.41 GiB | 2.39 GiB | 1.40–1.43 GiB |

- **Native (M5):** 12.7 s; macOS reports 1.67 GB peak RSS.
- **Cost:** pass 2 is slower in the VM (about 10 s against roughly 6 s natively), because of fjall's journal, memtable inserts and leveled compaction. The data on disk is about 710 MiB, LZ4-compressed.
- **Remaining memory:** node store about 670 MB, fjall memtables (writers stall at 4 sealed tables of 64 MiB each), encode batches.
- **FIFO compaction is not usable:** it dropped data in a test, and FIFO would also hit fjall's 30-run L0 write halt at planet scale.
- **Next:**
  - Compare against a custom sort-and-spill (one write and one read, no journal).
  - Memory-mapped node store for the planet.
  - Try mimalloc, to cut fragmentation and allocation cost in the encode phase.

**Step 2, spill sort, mimalloc, header bounds (2026-12-09).**
- **Spill sort:** writers buffer 4 MiB, then append to a shared chunk. A full chunk (256 MiB) is sorted in parallel and written as a run: key, source, length, feature bytes. Reading k-way merges the runs with the last chunk, which stays in memory. Each feature is written once and read once.
- **Results:**
  - Natively, an MLT build takes 8.1 s against fjall's 12.2 s; with mimalloc, 6.3–6.9 s.
  - The output is byte-identical to the in-memory and fjall builds.
  - The budget barely matters: 64 MiB gives 12.2 s and 1.14 GiB; 1 GiB gives 10.8 s and 1.85 GiB, in the VM.
- **Default bounds:** they now come from the PBF header bbox, as in Planetiler.

`bench/compare.sh romania`, 4 CPU / 8 GB Docker VM:

| | wall time | peak RSS | cgroup peak | archive |
|---|---|---|---|---|
| rustile MLT | 10.5 s | 1.58 GiB | 3.1 GiB | 390 MiB |
| Planetiler MLT | 54.0 s | 2.32 GiB | 4.3 GiB | 348 MiB |
| rustile MVT | 14.6 s | 1.51 GiB | 3.1 GiB | 367 MiB |
| Planetiler MVT | 38.3 s | 2.15 GiB | 4.1 GiB | 410 MiB |

fjall stays available as `--store fjall`. The M6 update state uses fjall.

**Step 3, the planet path (2026-12-09).** Dense node store, member ways on disk, encoding overlapped with reading. Romania stays byte-identical. Native M5: 5.2–6.6 s. Same VM as above:

| | wall time | peak RSS | archive |
|---|---|---|---|
| rustile MLT | 10.2 s | 1.39 GiB | 390 MiB |
| Planetiler MLT | 52.7 s | 2.23 GiB | 348 MiB |
| rustile MVT | 15.6 s | 1.52 GiB | 367 MiB |
| Planetiler MVT | 38.3 s | 2.22 GiB | 410 MiB |

**Planet projection.** Not run yet: this machine has 32 GB of free disk.
- **Input:** the planet PBF is about 90 GB, roughly 270× Romania: about 10B nodes, 1.1B ways, 13M relations.
- **Temp disk:**
  - Sorted features: about 700 MiB × 270 ≈ 190 GB, in about 740 runs of 256 MiB. The k-way merge uses 1 MiB of buffer per run.
  - Dense node store: about 110 GB of sparse file, mostly touched.
  - Member way ids: a few GB.
  - Total: about 300 GB plus the archive.
- **RAM:**
  - Heap: about 8–12 GB, mostly kept relations, the member way index and `MemberIndex`, plus 2 × 256 MiB of sort chunks and the encode batches.
  - The node store should fit in the page cache for pass 2's random lookups. That means about 128 GB of RAM for full speed; less works but page faults slow pass 2.
- **Time:** Romania's 10 s on 4 vCPUs × 270 ≈ 45 min of 4-vCPU work. That is about 6–10 min of CPU on 32 vCPUs. Add the reads (2 × 90 GB) and the spill traffic (2 × 190 GB) on NVMe: **an estimated 15–25 min on 32 vCPUs, 128 GB RAM and NVMe.**

### M4 — MLT optimization
- ✅ Encoder profiles exposed (`--mlt-target web|native|min-size|diffable|fast`)
- ✅ `rustile inspect` reports gzip size per zoom (what an HTTP server sends) and MLT bytes per layer
- ✅ Merging also at z14, with the max-zoom tolerance (0.0625 px) and min size. z14 goes from 210.4 to 199.4 MB raw (166.7 to 158.8 MB gzip). Geometry is unchanged; only feature identity is lost.
- ✅ Size comparison against Planetiler's `--tile-format=mlt` (Romania):

  | | rustile (web) | Planetiler MLT |
  |---|---|---|
  | z14 raw / gzip | 199.4 / 158.8 MB | 237.3 / 183.1 MB |
  | all raw / gzip | 328.0 / 266.1 MB | 450.9 / 357.5 MB |

- Experiments that did not pay (Romania, all zooms, gzip):
  - Targets: `native` 288.4 MB and `min-size` 286.3 MB lose to `web` 273.9 MB once gzipped (`min-size` is smallest raw, at 325 MB). `fast` is byte-identical to `web`.
  - Feature order inside a layer (by attributes, by Morton position, or both): under 1%, and it breaks draw order.
  - `vertex_sort`: gzip grows by 0.9%, and it may reverse lines.
  - Shared dictionaries: 0.1% larger. GL JS 6.19 decodes them; 5.24 did not.
- Where the bytes are: vertex streams. A dense z14 tile spends 51.5 of 54.5 KB of `buildings` on vertices, at about 2 bytes per vertex. The v1 wire format has no cheaper vertex encoding for the web target, so further gains need v2 (`unstable-v2`) or fewer vertices.
- Feature counts that differed from Planetiler (`ferries`, `sites`, `water_polygons_labels`) are explained by the diff harness (M2).

### M5 — Planet
- ⬜ Planet run and tuning
- ✅ Progress logs every `--progress` seconds (default 10) for the passes (bytes of the PBF), the
  relations pass and encoding (features): percent, rate, time left
- ✅ Checkpoint and resume: when reading and rendering took over a minute, the spill store writes
  its last chunk, syncs the runs and records them with a fingerprint (binary, inputs with size
  and mtime, zooms, bounds, merge settings) in `<work>/features/manifest`. A failed or killed
  build rerun with the same fingerprint skips straight to encoding (Romania: 4.0 s instead of
  8 s); otherwise the old work directory is deleted. Encoding itself is not resumable.
- ✅ The work directory is always our own (`<output>.tmp`, or `rustile-<output name>` inside
  `--tmp-dir`): `--tmp-dir /tmp` used to delete `/tmp` itself after the build
- ✅ Inputs and settings are checked before reading, and all problems are reported together
  (missing files and Natural Earth shapefiles, zoom range, bounds, output directory)
- ✅ `--sort-budget` defaults to an eighth of the physical memory, 256 MiB to 3 GiB: fewer runs
  to merge on the planet. On Romania 256 MiB vs 3 GiB is within noise for time and peak RSS.

### M6 — Incremental updates from OSM diffs (working on extracts)
- ✅ `build --persist <dir>` keeps the OSM data and the rendered features in a fjall database:
  nodes, ways, kept relations, reverse indexes (node→ways, way→relations), every tile's
  features (packed key, source, encoded feature) and element→tiles. It also records the build
  settings and the replication URL and sequence from the PBF header. Nodes and features are
  bulk-loaded; the rest is written in batches. Needs `--nodes sorted` (the default).
  Romania: 34 s instead of 9 s, state 3.4 GB.
- ✅ `rustile update --state <dir> --archive <file>` downloads the next replication diffs
  (curl, at most `--max-diffs`, default 30), or applies `--osc` files. It then:
  1. finds the elements to render again: changed nodes, ways and relations, the ways of
     changed nodes, the relations of those ways, and the members of changed relations;
  2. deletes their features and applies the changes to the stored data;
  3. renders them again with the build's own `process_*` functions from a small in-memory
     node store;
  4. encodes the dirty tiles from the stored features and writes a new archive. Unchanged tiles
     are copied raw from the old one; the new archive then replaces the old one.
- ✅ Verified exactly: Romania built at sequence 4992 and updated with diff 4993 (14.7k nodes,
  2.5k ways, 87 relations, 4.2k dirty tiles) is byte-identical, tile for tile, to a fresh build
  of the PBF patched with `osmium apply-changes` (bounds given explicitly, since osmium drops
  the header bbox). Re-applying a diff is idempotent.
- ✅ Romania update: 3 s (read 0.2 s, apply 0.3 s, render 0.9 s, encode 1.1 s, archive 0.3 s).
  At first it took 42 s: bulk-loaded tables sit in the last LSM level, where fjall neither pins
  nor caches filters, so every point lookup read a multi-MB bloom filter. The keyspaces now
  use `expect_point_read_hits` (no last-level filters), which cut the render phase from 33 s
  to 0.9 s. Copying raw tile bytes instead of a per-tile reader lookup cut the archive phase
  from 8 s to 0.3 s.
- ⬜ Persist build speed: the ways pass (way rows plus node→way index) is batched writes; it
  could be bulk-loaded like the nodes, from a sorted run
- ✅ MBTiles output (`-o x.mbtiles`), updated in place. It uses the deduplicated layout
  Planetiler writes and Martin reads: `tiles_shallow` (z/x/TMS y → content id), `tiles_data`
  and a `tiles` view. Only tiles up to 1 KiB are deduplicated (the fill tiles; hashing every
  tile would not fit in memory on the planet). `rustile_shared` lists the contents used more
  than once, so an update knows which old contents it may delete. `update` replaces the changed
  tiles in one transaction, with no rewrite.
  - Romania: same build time as PMTiles (36 s with `--persist`), 385 MB vs 324 MB (SQLite
    pages). The tiles are identical to the PMTiles build. The 4993 update writes 4.2k tiles in
    ~0.3 s and is byte-identical to a fresh build of the patched PBF.
  - Both formats are written to `<output>.part` and renamed, so Martin never sees a partial
    file.
  - Martin needs 2.1.0+ for MLT in MBTiles: 1.16's content sniffer misread MLT's layer length
    varint and served our tiles as MVT (PMTiles was fine: its header declares the type).
  - Martin reloads a changed `.mbtiles` and clears its tile cache within a second. On one Linux
    host, SQLite locks make requests wait out the commit: 0 errors in 9.3k requests during
    three updates (writer and Martin in containers on a Docker volume). With the writer on
    macOS and Martin in Docker Desktop, locks do not cross the VM, and about 0.5% of requests
    fail with 503 during the ~0.1 s commit. The update keeps all changes in a 1 GiB page cache
    until the commit, so the file is only touched then.
- ✅ `inspect` and `diff` read MBTiles too (any layout, through the `tiles` view), in any mix
  with PMTiles. On Romania both commands give identical results for the two formats; inspect
  takes 8.5 s on MBTiles and 11.5 s on PMTiles (a reader lookup per tile).
- ⬜ Planet: state size (nodes alone are ~9 B × 12 bytes before compression), and MBTiles write
  speed at hundreds of millions of rows (tiles arrive in Hilbert order, not row order)
- Caveats:
  - low zooms with heavy merging (water, landuse) are re-encoded from stored pieces, so they are
    exact, but a change to a large polygon dirties many tiles;
  - with `--osc` the recorded sequence is not advanced (it is not known), and re-applying
    later diffs is harmless.

## Risks and open questions
- `mlt-core` moves fast (0.x). Pin the version, wrap it in `rustile-mlt`, and track releases.
- Martin's own web UI may not render MLT. We keep `viewer/index.html` (MapLibre GL JS 6.19.0, loaded as an ES module) that points at Martin. GL JS 6 logs an error for each style layer whose source layer is missing from the archive's TileJSON (Monaco has no `ocean`, for example); the map still renders.
- Polygon robustness at scale. `i_overlay` versus custom clipping is to be benchmarked in M2.
- Equivalence with Planetiler's Shortbread output: Planetiler has a Shortbread profile (`planetiler-shortbread`), which serves as the reference.
