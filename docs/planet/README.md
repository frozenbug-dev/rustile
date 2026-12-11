# Europe and planet builds

Results of building Europe and the whole planet on one 64 GB machine, December 2026. Incremental updates were also built and checked, then removed: see the last section.

## Machine and inputs

| | |
|---|---|
| CPU | AMD Ryzen 9 7950X3D, 16 cores / 32 threads |
| Memory | 61 GiB RAM, 8 GiB swap; planet runs capped at 60 GB with `systemd-run --user --scope -p MemoryMax=60G -p MemorySwapMax=0` (page cache included) |
| Disk | NVMe, btrfs |
| Europe | Geofabrik `europe-latest.osm.pbf`, 35.7 GB, 3.91 billion nodes (2026-12-09) |
| Planet | `planet-261130.osm.pbf`, 96.2 GB, 11.03 billion nodes, 1.24 billion ways, 2026-11-30T00:59:59Z |
| Settings | MLT (default target), z0–14, water polygons, simplified water polygons, Natural Earth, `--sort-budget 1024` for the planet |

## Results

### Planet

| | |
|---|---|
| Build, capped at 60 GB | **21:00**, 15.6M major page faults |
| Archive | 270,461,884 tiles, 70.3 GB PMTiles (85.4 GB as MBTiles) |
| Peak heap (RSS anon) | about 19 GiB; the rest of the 60 GB is the memory-mapped node file and the page cache |
| Disk at peak, besides the PBF | about 250 GB of temporary data (55 GB node file, 193 GB of sort runs), then the archive |

| Phase | Time |
|---|---|
| Pass 1: nodes and relations (packed node file written) | 2:01 |
| Pass 2: ways | 7:10 |
| Pass 3: relations (multipolygons) | 1:34 |
| Shapes: water polygons, Natural Earth | 0:15 |
| Encoding 3.07 billion features into tiles and writing the archive | 9:48 |

The same build took 37:10 with the `MADV_RANDOM` node file (item 3 below), 25:41 without it, and 21:00 once the PBF was read with drop-behind.

### Europe

| | before this work | now |
|---|---|---|
| Build | 11:36 (dense node store, 47M major page faults) | **6:00**, byte-identical PMTiles, 13k major page faults |

## What changed to get here

In the order they were found, with what each one measured.

1. **Packed node store** (`crates/rustile-osm/src/packed.rs`): node coordinates delta-coded in groups of 64 ids, about 4.5 bytes per node, in a file written once and memory-mapped. Europe: 18 GB instead of 50 GB touched of a 108 GB sparse file; 6:00 instead of 11:36. `auto` picks it above 10 GB.
2. **Spill sort memory bound**: records with no feature bytes were not counted against the budget, so one writer could hold 28 GB. Now bounded by the sort budget.
3. **Spill runs leave the page cache**: the first planet run stalled at 68% of pass 2, with 95% of CPU time in the kernel reclaiming pages, because sort runs written at 100 MB/s pushed the node file out of the cache. Now each run is `fdatasync`ed and dropped with `POSIX_FADV_DONTNEED`, and the planet runs use a 1 GiB sort budget. Reading the node file with `MADV_RANDOM` made things worse, not better: with MGLRU the kernel ignores accessed bits of such mappings and evicts them first (Europe: 13k → 9.6M major faults; planet 25:41 → 37:10). It was removed.
4. **The PBF is read with drop-behind** (`POSIX_FADV_DONTNEED` every 64 MiB behind the reader): each pass reads the 96 GB file once, and its fresh pages otherwise push the node file out of the cache. Planet: 25:41 → 21:00, pass 2 702 s → 430 s.

## Screenshots

From the planet archive (`data/out/planet.mbtiles`, built from the 2026-11-30 planet with days 5193–5197 of changes applied), served by Martin and drawn by `viewer/index.html`. Taken with `bench/screenshots/shoot.sh planet docs/planet/screenshots docs/planet/views.json`.

| | |
|---|---|
| ![World, z1](screenshots/01-world-z1.png) World, z1 | ![Europe, z4](screenshots/02-europe-z4.png) Europe, z4 |
| ![East Asia, z5](screenshots/03-east-asia-z5.png) East Asia, z5 | ![Nile delta, z7](screenshots/04-nile-delta-z7.png) Nile delta, z7 |
| ![Himalaya, z8](screenshots/05-himalaya-z8.png) Himalaya, z8 | ![Alps, z9](screenshots/06-alps-z9.png) Alps, z9 |
| ![San Francisco Bay, z10](screenshots/07-san-francisco-bay-z10.png) San Francisco Bay, z10 | ![Tokyo, z11](screenshots/08-tokyo-z11.png) Tokyo, z11 |
| ![Rio de Janeiro, z12](screenshots/09-rio-de-janeiro-z12.png) Rio de Janeiro, z12 | ![Cape Town, z13](screenshots/10-cape-town-z13.png) Cape Town, z13 |
| ![Manhattan, z14](screenshots/11-manhattan-z14.png) Manhattan, z14 | ![Sydney Harbour, z15](screenshots/12-sydney-harbour-z15.png) Sydney Harbour, z15 (overzoomed) |
| ![Paris, z16](screenshots/13-paris-z16.png) Paris, z16 (overzoomed) | |

## Next steps

- **Pass 2 under memory pressure.** The node file (55 GB) and the heap do not both fit in 64 GB, so pass 2 faults on the node file. Shrinking the heap (kept relations with interned roles, the member-way index as a sorted vector) or storing coordinates at 1e-6 degrees (about 9 GB less, but it changes the output) would help.

## Incremental updates (removed)

`build --persist` kept a state (the OSM data, reverse indexes and every tile's features, in fjall) so that `rustile update` could apply OSM replication diffs and rewrite only the changed tiles. It worked and was exact, but it was removed after commit `ef39436`: for daily freshness, a rebuild costs far less disk for little more time.

| Planet | `--persist` and updates | rebuild |
|---|---|---|
| Build | 47–57 minutes | 21 minutes |
| Kept on disk | 545 GB state + 85 GB MBTiles | 70 GB PMTiles |
| Disk at peak | about 1.1 TB | about 420 GB with the PBF |
| One day of changes | 5–8 minutes (1–6.7M tiles rewritten) | about 40 minutes (osmium, 20, plus a build) |

Exactness: the planet plus days 5193–5197 of `https://planet.openstreetmap.org/replication/day`, applied one day at a time (including an interrupted update finished by the next run), matched a fresh build of the osmium-patched planet in all 270,470,706 tiles. Europe plus 20 hours of minutely diffs matched in all 22,521,700 tiles. AGENTS.md keeps what was learned, should updates come back for hourly or minutely freshness.
