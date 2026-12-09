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
- Learned: `mlt-core` 0.26's shared string dictionaries write non-nullable struct fields, which GL JS 5.24 rejects ("Currently only optional string fields are implemented for a struct"). They are off by default (`--mlt-shared-dict` turns them on). For M4: retest with newer GL JS, or upstream an option that always writes presence streams.
- Learned: Martin rejects gzipped MLT, so MLT tiles are stored uncompressed (as the `pmtiles` writer does by default). Archive size comparisons should use the gzipped MVT size.

### M2 — Shortbread correctness
- Multipolygons, simplification, clip buffers, min-size filtering, line and polygon merging
- Data sources: OSMData water and land polygons (shapefile), Natural Earth for low zooms
- The full Shortbread v1.0 profile
- **Done when** rustile's output matches Planetiler's Shortbread output on Monaco and Romania, checked with a tile diff tool that decodes both and compares features and attributes

### M3 — Performance
- External sort with disk spill, a memory-mapped node store, a parallel pipeline (rayon plus bounded channels), buffer reuse
- **Done when** a Romania build beats Planetiler (Shortbread, same machine) on wall time and peak RSS, and we have a projection for the full planet

### M4 — MLT optimization
- Encoder profiles exposed (`--mlt-target web|native|min-size|diffable`)
- Per-layer schema hints, then experiments with cross-tile statistics and shared dictionaries
- A size and speed comparison against Planetiler's `--tile-format=mlt`

### M5 — Planet
- Planet run, tuning, robustness (resumability, progress reporting)

### M6 — Incremental updates from OSM diffs
- An optional `--persist` build keeps a node store, way→nodes, relation members, reverse indexes (node→ways, way→relations), and a feature store keyed by tile (embedded KV such as `fjall` or `redb`, or custom segment files)
- `rustile update`: apply `.osc.gz` replication diffs → find affected elements and their dependents → rerun the profile → re-render the dirty tiles → write to an archive that supports updates (MBTiles or directory). PMTiles needs a rewrite or append strategy.
- Zoom-level caveat: low zooms with heavy merging (water, landuse) should be rebuilt on a slower schedule

## Risks and open questions
- `mlt-core` moves fast (0.x). Pin the version, wrap it in `rustile-mlt`, and track releases.
- Martin's own web UI may not render MLT. We keep `viewer/index.html` (MapLibre GL JS 5.24.0) that points at Martin. GL JS 6.x is ESM-only; move the viewer to it later.
- Polygon robustness at scale. `i_overlay` versus custom clipping is to be benchmarked in M2.
- Equivalence with Planetiler's Shortbread output: Planetiler has a Shortbread profile (`planetiler-shortbread`), which serves as the reference.
