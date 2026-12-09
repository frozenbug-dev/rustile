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

### M2 — Shortbread correctness (mostly done)
- ✅ Full Shortbread v1.0 profile: 26 layers, in `rustile-shortbread` (`areas.rs`, `lines.rs`, `points.rs`)
- ✅ Multipolygon assembly: rings joined by node id, nested by containment. Boundary relations give `boundaries` lines (parent relation tags) and `boundary_labels`
- ✅ Ocean from OSMData water polygons (EPSG:3857 shapefiles, `rustile-sources`): simplified polygons for z0–9, full polygons for z10+, clipped to the extract bounds
- ✅ Simplification, clip buffer, min-size filter, point-on-surface for area labels
- ✅ `rustile inspect` prints stats per zoom and per layer, plus the largest tiles
- ✅ Viewer style covers ocean, sites, boundaries, piers, dams, ferries, aerialways and labels
- ⬜ Line and polygon merging at low zooms. The largest Romania tile is 7/72/45 at 510 KiB, holding 2.7k unmerged `land` polygons
- ⬜ Natural Earth for z0–6
- ⬜ Diff harness against Planetiler's Shortbread output (decode both, compare features and attributes)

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
- ⬜ Memory-mapped node store for the planet: a dense array by node id. Not for extracts, whose ids are spread over the whole id space.
- ⬜ Spill large relation member ways (`MemberWay`) for the planet
- ⬜ Overlap tile encoding with reading the sorted runs (a reader thread and a bounded channel)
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

fjall stays available as `--store fjall`. It may suit the persistent store for M6 diff updates.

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
