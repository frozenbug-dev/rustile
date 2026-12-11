# Europe and planet builds with incremental updates

Results of building Europe and the whole planet with `--persist` on one 64 GB machine, then applying official OSM replication diffs and checking the updated archives against fresh builds. Branch `compact-node-store`, December 2026.

## Machine and inputs

| | |
|---|---|
| CPU | AMD Ryzen 9 7950X3D, 16 cores / 32 threads |
| Memory | 61 GiB RAM, 8 GiB swap; planet runs capped at 60 GB with `systemd-run --user --scope -p MemoryMax=60G -p MemorySwapMax=0` (page cache included) |
| Disk | NVMe, btrfs |
| Europe | Geofabrik `europe-latest.osm.pbf`, 35.7 GB, 3.91 billion nodes, sequence 4999 (2026-12-09) |
| Planet | `planet-261130.osm.pbf`, 96.2 GB, 11.03 billion nodes, 1.24 billion ways, 2026-11-30T00:59:59Z |
| Settings | MLT (default target), z0–14, water polygons, simplified water polygons, Natural Earth, MBTiles |

## Results

### Planet

| | |
|---|---|
| Build without state (PMTiles), capped at 60 GB | **21:00**, 270,461,884 tiles, 70.3 GB, 15.6M major page faults |
| Build with `--persist` (MBTiles), capped at 60 GB | **47:33** best, 57:07 for the archive and state kept here (see "Next steps": pass 2 under memory pressure) |
| Peak heap (RSS anon) with `--persist` | 19.3 GiB; the rest of the 60 GB is the memory-mapped node file and the page cache |
| Archive | 270,461,884 tiles, 85.4 GB MBTiles (`data/out/planet.mbtiles`) |
| Update state | 545 GB (`data/planet/state`), of which the packed node file is 55 GB |
| Updates, one replication day each | **5–8 minutes** (table below) |
| Updated archive against a fresh build of the osmium-patched planet, day 5193 | **identical**: 270,459,330 tiles, 0 differ, 0 only on one side |
| The same after days 5193–5197, an interrupted update and a state migration | **identical**: 270,470,706 tiles, 0 differ, 0 only on one side (fresh build 22:47) |

Build phases, final `--persist` run and the stateless run:

| Phase | `--persist` | no state |
|---|---|---|
| Pass 1: nodes and relations (packed node file written) | 2:02 | 2:01 |
| State: nodes and relations stored | 0:07 | |
| Pass 2: ways (with the state's ways and node index loaded at the end, 4:09) | 35:12 | 7:10 |
| Pass 3: relations (multipolygons) | 1:34 | 1:34 |
| Shapes: water polygons, Natural Earth | 0:15 | 0:15 |
| Encoding 3.07 billion features, writing the archive (and the state's features) | 17:20 | 9:48 |

Planet days applied to the archive kept here, one `rustile update --max-diffs 1` each:

| Day (sequence) | Nodes / ways / relations changed | Tiles rewritten | Render | Archive | Total |
|---|---|---|---|---|---|
| 5193 (2026-11-30) | 3.73M / 952k / 102k | 6,650,648 | 1:59 | 5:34 | 7:33 |
| 5194 | 6.48M / 1.02M / 112k | 1,046,790 | 1:25 | 3:42 | 5:07 |
| 5195 | 3.70M / 837k / 99k | 1,022,929 | 1:33 | 3:25 | 4:58 |
| 5196 | 9.65M / 1.34M / 100k | 1,328,907 | 2:01 | 3:47 | 5:48 |
| 5197 | 5.50M / 987k / 116k | 1,033,111 | 1:46 | 3:53 | 5:39 |

Day 5193 rewrote six times as many tiles as the others, probably low-zoom tiles of a large merged polygon (see AGENTS.md). Day 5194 first failed: the keyspace of changed nodes, holding day 5193's 3.7M nodes, had been compacted to the last level, where fjall does not pin filters, so every lookup read an 8.9 MB filter block from disk. After 33 minutes one of those reads failed its checksum. With filters pinned (item 12 below) the next run finished the interrupted update in 5:07.

The checks: `osmium apply-changes` of the diffs to the planet file, a fresh build of the result with `--bounds=-180,-90,180,90` (osmium drops the header bounds), and `bench/compare/mbtiles_equal.py`, which streams both archives in key order and compares every tile's bytes (`data/planet/verify.sh`). Before the first check, the state had also been through an update killed half way and finished by the next run, and day 5193 applied a second time, which must change nothing.

### Europe

| | before this branch | now |
|---|---|---|
| Build, no state | 11:36 (dense node store, 47M major page faults) | **6:00**, byte-identical PMTiles, 13k major page faults |
| Build with `--persist` | not possible in 64 GB (the sorted node store alone needs 62.6 GB) | **14:19**, 6k major page faults |
| Peak heap with `--persist` | | 15.6 GiB |
| Update state | | 212 GB (`data/europe/state`), of which the packed node file is 18 GB |
| Update: 20 hours of OSM minutely diffs (4.9M nodes, 750k ways, 88k relations) | | **2:42** (the first parallel-lookup version; the single-threaded one had not finished after 70 minutes) |
| Updated archive against a fresh build of the osmium-patched PBF | | **identical**: 22,521,700 tiles, 0 differ, 0 only on one side |

## What changed to get here

In the order they were found, with what each one measured.

1. **Packed node store** (`crates/rustile-osm/src/packed.rs`): node coordinates delta-coded in groups of 64 ids, about 4.5 bytes per node, in a file written once and memory-mapped. Europe: 18 GB instead of 50 GB touched of a 108 GB sparse file; 6:00 instead of 11:36. `auto` picks it above 10 GB.
2. **Spill sort memory bound**: index records with no feature bytes were not counted, so one writer held 28 GB; the build peaked at 53.6 GiB heap. Now bounded by the sort budget.
3. **Bulk-loaded update state**: random batch inserts of 5 billion `node_ways` keys took 70 minutes of pass 2; external sorts plus fjall ingestion take minutes.
4. **The state keeps the build's node file** (`nodes.packed`, hard-linked) instead of writing every node into fjall: 4:52 and about 60 GB less on Europe.
5. **Partitioned state tables**: fjall ingests one keyspace on one thread. `ways`, `node_ways`, `way_rels`, `tiles` and `element_tiles` are split into 8 keyspaces by a hash of their first id, each with its own external sort and ingestion thread. Europe's ways load: 487 s → 247 s with one merge thread feeding 8 ingestions; the planet's 13.1 billion node references then loaded in 240 s with one sort per partition.
6. **Parallel, sorted lookups in updates**: Europe's minutely update went from over 70 minutes (unfinished, 62% `pread`, 36% block checksums, one thread) to 2:42.
7. **Interrupted updates are finished by the next run**: the first commit records the affected elements and the tiles that lost features. Exercised on the planet: an update killed half way was completed by the next one.
8. **Planet replication**: planet files name no replication server, so `rustile update --replication-url https://planet.openstreetmap.org/replication/day --sequence 5192` sets it once.
9. **Spill runs leave the page cache**: the first planet run stalled at 68% of pass 2, with 95% of CPU time in the kernel reclaiming pages, because sort runs written at 100 MB/s pushed the node file out of the cache. Now each run is `fdatasync`ed and dropped with `POSIX_FADV_DONTNEED`, and the planet scripts use a 1 GiB sort budget. A later attempt to read the node file with `MADV_RANDOM` made things worse, not better: with MGLRU the kernel ignores accessed bits of such mappings and evicts them first (Europe: 13k → 9.6M major faults; planet stateless 25:41 → 37:10). It was removed.
10. **Filters for the changed-nodes keyspace**: every state keyspace skipped bloom filters (`expect_point_read_hits`), right for bulk-loaded tables but wrong for the keyspace of changed nodes, where nearly every lookup misses. The second planet update spent over 30 minutes on those lookups; with filters it takes as long as the first.
11. **The PBF is read with drop-behind** (`POSIX_FADV_DONTNEED` every 64 MiB behind the reader): each pass reads the 96 GB file once, and its fresh pages otherwise push the node file out of the cache. Planet without state: 25:41 → 21:00, pass 2 702 s → 430 s.
12. **Filters pinned for the changed-nodes keyspace**: see the day 5194 failure above. fjall stores a keyspace's options when it creates it, so the overlay moved to a new keyspace, `node_overlay`, and older states are migrated when opened.

## Screenshots

From the updated planet archive (`data/out/planet.mbtiles`, after day 5197), served by Martin and drawn by `viewer/index.html`. Taken with `bench/screenshots/shoot.sh planet docs/planet/screenshots docs/planet/views.json`.

| | |
|---|---|
| ![World, z1](screenshots/01-world-z1.png) World, z1 | ![Europe, z4](screenshots/02-europe-z4.png) Europe, z4 |
| ![East Asia, z5](screenshots/03-east-asia-z5.png) East Asia, z5 | ![Nile delta, z7](screenshots/04-nile-delta-z7.png) Nile delta, z7 |
| ![Himalaya, z8](screenshots/05-himalaya-z8.png) Himalaya, z8 | ![Alps, z9](screenshots/06-alps-z9.png) Alps, z9 |
| ![San Francisco Bay, z10](screenshots/07-san-francisco-bay-z10.png) San Francisco Bay, z10 | ![Tokyo, z11](screenshots/08-tokyo-z11.png) Tokyo, z11 |
| ![Rio de Janeiro, z12](screenshots/09-rio-de-janeiro-z12.png) Rio de Janeiro, z12 | ![Cape Town, z13](screenshots/10-cape-town-z13.png) Cape Town, z13 |
| ![Manhattan, z14](screenshots/11-manhattan-z14.png) Manhattan, z14 | ![Sydney Harbour, z15](screenshots/12-sydney-harbour-z15.png) Sydney Harbour, z15 (overzoomed) |
| ![Paris, z16](screenshots/13-paris-z16.png) Paris, z16 (overzoomed) | |

## Trying it

```sh
mise run serve                     # Martin on :3000 and the viewer on :8080, serving data/out/
open "http://localhost:8080/?source=planet"
open "http://localhost:8080/?source=europe"

# Apply the next days of planet changes (downloads from planet.openstreetmap.org)
target/release/rustile update --state data/planet/state --archive data/out/planet.mbtiles --max-diffs 1
```

Martin picks up an updated MBTiles file without a restart. The scripts that produced these numbers are in `data/planet/` and `data/europe/` (`build-persist.sh`, `update.sh`, `build-patched.sh`, `patch.sh`), their logs in `logs/` next to them.

## Next steps

- **Planet pass 2 with `--persist`.** Without state, pass 2 takes 7 minutes; with `--persist` it took 25 and 35 minutes in two runs, with 10–20 minutes of every thread reclaiming pages, although the state's sort runs are dropped from the cache like the feature runs. The difference is the state's way loader, which keeps 16 external sorts (233 GB of runs) going during the pass and adds to the heap. Next: capture `memory.stat` and `fincore` during the storm, try writing the way records to plain files during pass 2 and sorting them after it, when the node file is no longer needed. Shrinking the heap (kept relations with interned roles, the member-way index as a sorted vector) or 1e-6 degree coordinates (about 9 GB less, changes the output) would help both modes.
- **Update encoding**: a planet day rewrites 1–6.7M tiles, and encoding plus the MBTiles transaction take two thirds of the time. The MBTiles writes are on one thread.
- **State size**: 545 GB for the planet. `node_ways` takes 13.4 bytes per reference in fjall; a delta-coded table like the node file would take about a third.
