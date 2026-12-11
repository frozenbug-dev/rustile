//! Build state kept for incremental updates (`build --persist`, `update`): the OSM data needed to
//! render elements again, and every rendered feature keyed by tile and by element.
//!
//! The nodes of the build are in `nodes.packed`, the build's packed node file (see
//! `rustile_osm::PackedNodes`), linked or copied into the state. Writing Europe's 3.9 billion
//! nodes into the database instead took 5 minutes on one thread and about 60 GB.
//!
//! One fjall database with these keyspaces (ids and tile ids big-endian, so byte order is
//! numeric order):
//! - `node_overlay`: node id → `[lon, lat]` in 1e-7 degrees (two `i32` LE), or empty for a
//!   deleted node: the nodes changed by updates, which take precedence over `nodes.packed`.
//!   Nearly every lookup misses here, so unlike the other keyspaces it keeps its filters,
//!   pinned in memory.
//! - `ways`: way id → node ids and tags ([`encode_way`])
//! - `node_ways`: node id, way id → nothing: the ways using a node
//! - `relations`: relation id → tags and members, for relations the profile keeps
//! - `way_rels`: way id, relation id → nothing: the kept relations a way belongs to
//! - `tiles`: tile id, source → packed sort key and encoded feature: the rendered features
//! - `element_tiles`: element, tile id → nothing: the tiles an element has features in
//! - `meta`: settings of the build ([`Meta`]) under `meta`, and under `pending` the update in
//!   progress ([`Pending`]), if any
//!
//! A feature's source is its element (`SourceFeature::source_key`) shifted left by 8, plus its
//! index among the element's features.
//!
//! `ways`, `node_ways`, `way_rels`, `tiles` and `element_tiles` are each split into [`PARTS`] keyspaces
//! (`ways-0` ...), chosen by a hash of the key's first id, so that a build can ingest them on as
//! many threads: fjall ingests one keyspace on one thread, which spent 8 minutes on Europe's
//! 5 billion `node_ways` keys.
//!
//! A build fills every keyspace by bulk ingestion, in key order, never by random inserts:
//! what arrives out of order (ways from parallel blocks, the reverse indexes) goes through an
//! external sort first ([`Sorter`]). Random batch inserts of Europe's 5 billion `node_ways` keys
//! left two fjall workers compacting at full speed and the readers waiting: pass 2 took 70
//! minutes instead of 2. Updates still write in batches.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use fjall::config::PinningPolicy;
use fjall::{Database, Keyspace, KeyspaceCreateOptions, PersistMode};
use rustile_osm::{Member, MemberKind, NodeStore, OsmRelation, PackedNodes};
use rustile_sort::{Sorter, SorterWriter};
use tracing::info;

/// File marking a directory as ours, so that it may be replaced.
const MARKER: &str = "rustile-state";
/// The build's nodes.
const BASE_NODES: &str = "nodes.packed";

/// Memory of each external sort feeding a bulk load (peak about twice this).
const LOAD_BUDGET: usize = 512 << 20;

pub(crate) struct State {
    pub(crate) dir: PathBuf,
    db: Database,
    /// The build's nodes, from [`State::write_nodes`].
    base_nodes: OnceLock<PackedNodes>,
    nodes: Keyspace,
    ways: Parts,
    node_ways: Parts,
    relations: Keyspace,
    way_rels: Parts,
    tiles: Parts,
    element_tiles: Parts,
    meta: Keyspace,
}

/// Keyspaces a large table is split into.
const PARTS: usize = 8;

/// A table split into [`PARTS`] keyspaces by its keys' first id (the first 8 bytes).
struct Parts(Vec<Keyspace>);

impl Parts {
    fn of(&self, id: u64) -> &Keyspace {
        &self.0[part(id)]
    }
}

/// The partition of first id `id`. Fibonacci hashing spreads neighbouring ids evenly.
fn part(id: u64) -> usize {
    (id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize % PARTS
}

/// A way's node ids and tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WayData {
    pub(crate) refs: Vec<i64>,
    pub(crate) tags: Vec<(String, String)>,
}

impl State {
    /// Creates an empty state in `dir`, replacing an earlier state there. Refuses a directory
    /// with other contents.
    pub(crate) fn create(dir: &Path) -> Result<Self> {
        if dir.exists() {
            let empty = std::fs::read_dir(dir)?.next().is_none();
            if !empty && !dir.join(MARKER).exists() {
                bail!(
                    "--persist {}: the directory has other contents; give a new or empty one",
                    dir.display()
                );
            }
            std::fs::remove_dir_all(dir).with_context(|| format!("removing {}", dir.display()))?;
        }
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join(MARKER), "")?;
        Self::open_db(dir)
    }

    /// Opens the state a `build --persist` left in `dir`.
    pub(crate) fn open(dir: &Path) -> Result<Self> {
        if !dir.join(MARKER).exists() {
            bail!("{}: no state of `rustile build --persist`", dir.display());
        }
        let state = Self::open_db(dir)?;
        let path = dir.join(BASE_NODES);
        let nodes = PackedNodes::open(&path).with_context(|| {
            format!(
                "opening {}: a state from an older rustile or an unfinished build; build again",
                path.display()
            )
        })?;
        let _ = state.base_nodes.set(nodes);
        Ok(state)
    }

    fn open_db(dir: &Path) -> Result<Self> {
        let db = Database::builder(dir.join("db"))
            .manual_journal_persist(true)
            .cache_size(256 << 20)
            .open()
            .with_context(|| format!("opening the state in {}", dir.display()))?;
        let keyspace = |name: &str| -> Result<Keyspace> {
            Ok(db.keyspace(name, || {
                KeyspaceCreateOptions::default()
                    .manual_journal_persist(true)
                    .max_memtable_size(64 << 20)
                    // Lookups nearly always find their key, and the bulk-loaded tables sit in the
                    // last level: without this every lookup reads that table's whole filter.
                    .expect_point_read_hits(true)
            })?)
        };
        // fjall records the options when it creates a keyspace, so a change to them needs a new
        // name. Nearly every lookup misses here, so this keyspace keeps its filters, and pins
        // them on every level: once compacted into the last level, an unpinned filter (8.9 MB
        // after one planet day) was read from disk for each lookup, and the next day's update
        // spent over half an hour on them.
        let overlay = db.keyspace("node_overlay", || {
            KeyspaceCreateOptions::default()
                .manual_journal_persist(true)
                .max_memtable_size(64 << 20)
                .filter_block_pinning_policy(PinningPolicy::all(true))
        })?;
        // Earlier layouts kept the changed nodes in `nodes` (without filters), then in
        // `node_changes` (with unpinned filters).
        for name in ["nodes", "node_changes"] {
            if db.keyspace_exists(name) {
                let old = keyspace(name)?;
                for kv in old.iter() {
                    let (k, v) = kv.into_inner()?;
                    overlay.insert(k, v)?;
                }
                db.delete_keyspace(old)?;
            }
        }
        let parts = |name: &str| -> Result<Parts> {
            (0..PARTS)
                .map(|i| keyspace(&format!("{name}-{i}")))
                .collect::<Result<_>>()
                .map(Parts)
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            nodes: overlay,
            ways: parts("ways")?,
            node_ways: parts("node_ways")?,
            relations: keyspace("relations")?,
            way_rels: parts("way_rels")?,
            tiles: parts("tiles")?,
            element_tiles: parts("element_tiles")?,
            meta: keyspace("meta")?,
            base_nodes: OnceLock::new(),
            db,
        })
    }

    /// Writes everything to disk.
    pub(crate) fn persist(&self) -> Result<()> {
        self.db.persist(PersistMode::SyncAll)?;
        Ok(())
    }

    // Building.

    /// Keeps the nodes of a sorted or packed node store as the state's node table.
    pub(crate) fn write_nodes(&self, nodes: &NodeStore) -> Result<()> {
        if !nodes.keeps_ids() {
            bail!("--persist needs the sorted or packed node store (`--nodes sorted|packed`)");
        }
        let path = self.dir.join(BASE_NODES);
        nodes
            .save_packed(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        let _ = self.base_nodes.set(PackedNodes::open(&path)?);
        Ok(())
    }

    /// A batch of writes, committed with [`Batch::commit`].
    pub(crate) fn batch(&self) -> Batch<'_> {
        Batch {
            state: self,
            writes: self.db.batch(),
            len: 0,
        }
    }

    /// Stores the kept relations (sorted by id) and indexes their member ways.
    pub(crate) fn load_relations(&self, relations: &[OsmRelation]) -> Result<()> {
        let index = PartSorter::create(&self.dir.join("load-way-rels"))?;
        let mut ingestion = self.relations.start_ingestion()?;
        let mut w = index.writer();
        for rel in relations {
            ingestion.write(id_key(rel.id), encode_relation(rel))?;
            for m in rel.members.iter().filter(|m| m.kind == MemberKind::Way) {
                w.add(m.id as u64, rel.id as u64, &[]);
            }
        }
        drop(w);
        ingestion.finish()?;
        ingest_index(&self.way_rels, &index)
    }

    /// Bulk loads the ways a [`WayLoader`] collected, and their node index.
    pub(crate) fn load_ways(&self, loader: WayLoader) -> Result<()> {
        let t = std::time::Instant::now();
        let (ways, node_ways) = std::thread::scope(|s| {
            let ways = s.spawn(|| {
                ingest_sorted(&self.ways, &loader.ways, |_| {
                    let mut last = None;
                    move |id, _, data, write| {
                        // Repeated ids (a file with duplicates): the first wins, as in batches.
                        if last != Some(id) {
                            write(&id.to_be_bytes(), data)?;
                            last = Some(id);
                        }
                        Ok(())
                    }
                })
            });
            let node_ways = s.spawn(|| ingest_index(&self.node_ways, &loader.node_ways));
            (ways.join(), node_ways.join())
        });
        ways.expect("loading ways panicked")?;
        node_ways.expect("loading the node index panicked")?;
        info!(
            ways = loader.ways.len(),
            node_refs = loader.node_ways.len(),
            elapsed = ?t.elapsed(),
            "state: ways loaded"
        );
        // Deletes the sorted runs now rather than at the end of the build.
        drop(loader);
        Ok(())
    }

    /// Bulk loads rendered features at the end of a build: `tiles` yields each tile's id and
    /// features (packed key, source, encoded feature), in tile id order, into an empty `tiles`
    /// table; then their element index.
    pub(crate) fn load_features(
        &self,
        tiles: impl Iterator<Item = (u64, Vec<(u64, u64, Vec<u8>)>)>,
    ) -> Result<()> {
        let index = PartSorter::create(&self.dir.join("load-element-tiles"))?;
        ingest_parts(&self.tiles, |write| {
            let mut w = index.writer();
            let mut value = Vec::new();
            for (tile_id, mut features) in tiles {
                features.sort_unstable_by_key(|f| f.1);
                for (key, source, data) in features {
                    value.clear();
                    value.extend_from_slice(&key.to_be_bytes());
                    value.extend_from_slice(&data);
                    write(tile_id, &tile_key(tile_id, source), &value);
                    w.add(source >> 8, tile_id, &[]);
                }
            }
            Ok(())
        })?;
        ingest_index(&self.element_tiles, &index)
    }

    /// Empties the feature keyspaces (before loading them again).
    pub(crate) fn clear_features(&self) -> Result<()> {
        for k in self.tiles.0.iter().chain(&self.element_tiles.0) {
            k.clear()?;
        }
        Ok(())
    }

    // Reading.

    pub(crate) fn node(&self, id: i64) -> Result<Option<[i32; 2]>> {
        if let Some(v) = self.nodes.get(id_key(id))? {
            // Changed by an update; empty when deleted.
            let v: &[u8] = &v;
            return Ok((v.len() == 8).then(|| {
                [
                    i32::from_le_bytes(v[..4].try_into().expect("8-byte value")),
                    i32::from_le_bytes(v[4..8].try_into().expect("8-byte value")),
                ]
            }));
        }
        Ok(self.base_nodes.get().and_then(|nodes| nodes.get(id)))
    }

    pub(crate) fn way(&self, id: i64) -> Result<Option<WayData>> {
        self.ways
            .of(id as u64)
            .get(id_key(id))?
            .map(|v| decode_way(&v).context("corrupt way in the state"))
            .transpose()
    }

    pub(crate) fn relation(&self, id: i64) -> Result<Option<OsmRelation>> {
        self.relations
            .get(id_key(id))?
            .map(|v| decode_relation(id, &v).context("corrupt relation in the state"))
            .transpose()
    }

    /// The ways that use node `id`.
    pub(crate) fn ways_of_node(&self, id: i64) -> Result<Vec<i64>> {
        second_ids(self.node_ways.of(id as u64), id_key(id))
    }

    /// The kept relations that way `id` belongs to.
    pub(crate) fn relations_of_way(&self, id: i64) -> Result<Vec<i64>> {
        second_ids(self.way_rels.of(id as u64), id_key(id))
    }

    /// The tiles element `element` has features in.
    pub(crate) fn tiles_of_element(&self, element: u64) -> Result<Vec<u64>> {
        second_ids(self.element_tiles.of(element), element.to_be_bytes())
            .map(|ids| ids.into_iter().map(|t| t as u64).collect())
    }

    /// Keys in `tiles` of element `element`'s features in tile `tile_id`.
    pub(crate) fn feature_keys(&self, element: u64, tile_id: u64) -> Result<Vec<fjall::Slice>> {
        let mut prefix = tile_id.to_be_bytes().to_vec();
        prefix.extend_from_slice(&(element << 8).to_be_bytes()[..7]);
        self.tiles
            .of(tile_id)
            .prefix(prefix)
            .map(|kv| Ok(kv.key()?))
            .collect()
    }

    /// The features of tile `tile_id`: packed key, source and encoded feature, in no particular
    /// order.
    pub(crate) fn tile_features(&self, tile_id: u64) -> Result<Vec<(u64, u64, Vec<u8>)>> {
        let mut out = Vec::new();
        for kv in self.tiles.of(tile_id).prefix(tile_id.to_be_bytes()) {
            let (k, v) = kv.into_inner()?;
            let source = u64::from_be_bytes(k[8..16].try_into().context("corrupt tile key")?);
            let key = u64::from_be_bytes(v[..8].try_into().context("corrupt tile value")?);
            out.push((key, source, v[8..].to_vec()));
        }
        Ok(out)
    }

    pub(crate) fn meta(&self) -> Result<Meta> {
        let text = self
            .meta
            .get("meta")?
            .context("the state has no settings: its build did not finish")?;
        Meta::parse(std::str::from_utf8(&text)?)
    }

    pub(crate) fn set_meta(&self, meta: &Meta) -> Result<()> {
        self.meta.insert("meta", meta.to_string())?;
        Ok(())
    }

    /// The first `n` stored ways with tags, in id order.
    #[cfg(test)]
    pub(crate) fn tagged_ways(&self, n: usize) -> Vec<(i64, WayData)> {
        let mut ways: Vec<(i64, WayData)> = self
            .ways
            .0
            .iter()
            .flat_map(Keyspace::iter)
            .map(|kv| {
                let (k, v) = kv.into_inner().unwrap();
                let id = i64::from_be_bytes(k[..8].try_into().unwrap());
                (id, decode_way(&v).unwrap())
            })
            .filter(|(_, w)| !w.tags.is_empty())
            .collect();
        ways.sort_unstable_by_key(|w| w.0);
        ways.into_iter().take(n).collect()
    }

    /// The update that was interrupted after its first commit, if any.
    pub(crate) fn pending(&self) -> Result<Option<Pending>> {
        self.meta
            .get("pending")?
            .map(|v| Pending::decode(&v).context("corrupt pending update in the state"))
            .transpose()
    }
}

/// Writes collected in memory and committed together.
pub(crate) struct Batch<'a> {
    state: &'a State,
    writes: fjall::OwnedWriteBatch,
    len: usize,
}

impl Batch<'_> {
    pub(crate) fn put_node(&mut self, id: i64, coord: [i32; 2]) {
        self.writes
            .insert(&self.state.nodes, id_key(id), coord_value(coord));
        self.len += 1;
    }

    /// Marks a node deleted: it may still be in the build's nodes.
    pub(crate) fn remove_node(&mut self, id: i64) {
        self.writes.insert(&self.state.nodes, id_key(id), []);
        self.len += 1;
    }

    /// Stores a way and indexes its nodes.
    pub(crate) fn put_way(&mut self, id: i64, refs: &[i64], tags: &[(&str, &str)]) {
        self.writes.insert(
            self.state.ways.of(id as u64),
            id_key(id),
            encode_way(refs, tags),
        );
        for &node in refs {
            self.writes
                .insert(self.state.node_ways.of(node as u64), pair_key(node, id), []);
        }
        self.len += 1 + refs.len();
    }

    /// Removes a way stored with `refs`, and its node index.
    pub(crate) fn remove_way(&mut self, id: i64, refs: &[i64]) {
        self.writes
            .remove(self.state.ways.of(id as u64), id_key(id));
        for &node in refs {
            self.writes
                .remove(self.state.node_ways.of(node as u64), pair_key(node, id));
        }
        self.len += 1 + refs.len();
    }

    /// Stores a relation and indexes its member ways.
    pub(crate) fn put_relation(&mut self, rel: &OsmRelation) {
        self.writes
            .insert(&self.state.relations, id_key(rel.id), encode_relation(rel));
        for m in rel.members.iter().filter(|m| m.kind == MemberKind::Way) {
            self.writes.insert(
                self.state.way_rels.of(m.id as u64),
                pair_key(m.id, rel.id),
                [],
            );
        }
        self.len += 1 + rel.members.len();
    }

    /// Removes a relation and its member index.
    pub(crate) fn remove_relation(&mut self, rel: &OsmRelation) {
        self.writes.remove(&self.state.relations, id_key(rel.id));
        for m in rel.members.iter().filter(|m| m.kind == MemberKind::Way) {
            self.writes
                .remove(self.state.way_rels.of(m.id as u64), pair_key(m.id, rel.id));
        }
        self.len += 1 + rel.members.len();
    }

    /// Stores a rendered feature.
    pub(crate) fn put_feature(&mut self, key: u64, source: u64, data: &[u8]) {
        let tile_id = rustile_sort::key_tile_id(key);
        self.writes.insert(
            self.state.tiles.of(tile_id),
            tile_key(tile_id, source),
            feature_value(key, data),
        );
        self.writes.insert(
            self.state.element_tiles.of(source >> 8),
            pair_key((source >> 8) as i64, tile_id as i64),
            [],
        );
        self.len += 2;
    }

    /// Removes the features of `element` in tile `tile_id`.
    /// Removes element `element`'s features in tile `tile_id` (`keys`, from
    /// [`State::feature_keys`]) and its index entry.
    pub(crate) fn remove_features(&mut self, element: u64, tile_id: u64, keys: Vec<fjall::Slice>) {
        for key in keys {
            self.writes.remove(self.state.tiles.of(tile_id), key);
        }
        self.writes.remove(
            self.state.element_tiles.of(element),
            pair_key(element as i64, tile_id as i64),
        );
        self.len += 1;
    }

    /// Records the update in progress, committed with its first changes.
    pub(crate) fn put_pending(&mut self, pending: &Pending) {
        self.writes
            .insert(&self.state.meta, "pending", pending.encode());
        self.len += 1;
    }

    /// Ends the update in progress: new settings (the sequence reached), no pending record.
    pub(crate) fn finish_update(&mut self, meta: &Meta) {
        self.writes
            .insert(&self.state.meta, "meta", meta.to_string());
        self.writes.remove(&self.state.meta, "pending");
        self.len += 2;
    }

    pub(crate) fn commit(self) -> Result<()> {
        self.writes.commit()?;
        Ok(())
    }
}

/// An update in progress, stored with its first commit so that an interrupted update can be
/// finished: its later steps (removing the affected elements' features, storing the new OSM data
/// and features, encoding the dirty tiles) are repeatable from this record and the change files,
/// but not from the state alone, which no longer knows what the elements were before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Pending {
    /// The change files, in order.
    pub(crate) files: Vec<PathBuf>,
    /// The replication sequence reached once the files are applied.
    pub(crate) sequence: i64,
    pub(crate) nodes: Vec<i64>,
    pub(crate) ways: Vec<i64>,
    pub(crate) relations: Vec<i64>,
    /// Tiles that lost features in the first commit.
    pub(crate) dirty: Vec<u64>,
}

impl Pending {
    /// Files, sequence, then each sorted id list as a count and varint deltas.
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.files.len() as u64);
        for f in &self.files {
            put_str(&mut out, &f.to_string_lossy());
        }
        put_varint(&mut out, zigzag(self.sequence));
        let mut ids = |ids: &mut dyn ExactSizeIterator<Item = u64>| {
            put_varint(&mut out, ids.len() as u64);
            let mut prev = 0u64;
            for id in ids {
                put_varint(&mut out, id.wrapping_sub(prev));
                prev = id;
            }
        };
        ids(&mut self.nodes.iter().map(|&id| id as u64));
        ids(&mut self.ways.iter().map(|&id| id as u64));
        ids(&mut self.relations.iter().map(|&id| id as u64));
        ids(&mut self.dirty.iter().copied());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        let files = (0..r.varint()?)
            .map(|_| Some(PathBuf::from(r.str()?)))
            .collect::<Option<_>>()?;
        let sequence = unzigzag(r.varint()?);
        let mut ids = || -> Option<Vec<u64>> {
            let mut prev = 0u64;
            (0..r.varint()?)
                .map(|_| {
                    prev = prev.wrapping_add(r.varint()?);
                    Some(prev)
                })
                .collect()
        };
        let signed = |v: Vec<u64>| v.into_iter().map(|id| id as i64).collect();
        Some(Self {
            files,
            sequence,
            nodes: signed(ids()?),
            ways: signed(ids()?),
            relations: signed(ids()?),
            dirty: ids()?,
        })
    }
}

/// Settings of the build that made a state, which updates must reuse.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Meta {
    /// `mlt-web`, `mlt-native`, ... or `mvt`.
    pub(crate) format: String,
    pub(crate) mlt_shared_dict: bool,
    pub(crate) min_zoom: u8,
    pub(crate) max_zoom: u8,
    /// The data bounds `[min_lon, min_lat, max_lon, max_lat]`.
    pub(crate) bounds: [f64; 4],
    pub(crate) natural_earth: bool,
    pub(crate) no_merge: bool,
    /// Replication base URL, or empty when the input had none.
    pub(crate) replication_url: String,
    /// Sequence number of the last change applied (or of the input file).
    pub(crate) sequence: i64,
}

impl std::fmt::Display for Meta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c, d] = self.bounds;
        writeln!(f, "format {}", self.format)?;
        writeln!(f, "mlt_shared_dict {}", self.mlt_shared_dict)?;
        writeln!(f, "zooms {} {}", self.min_zoom, self.max_zoom)?;
        writeln!(f, "bounds {a} {b} {c} {d}")?;
        writeln!(f, "natural_earth {}", self.natural_earth)?;
        writeln!(f, "no_merge {}", self.no_merge)?;
        writeln!(f, "replication_url {}", self.replication_url)?;
        writeln!(f, "sequence {}", self.sequence)
    }
}

impl Meta {
    fn parse(text: &str) -> Result<Self> {
        let value = |key: &str| -> Result<&str> {
            text.lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
                .with_context(|| format!("state settings lack {key}"))
        };
        let numbers = |key: &str| -> Result<Vec<f64>> {
            value(key)?
                .split(' ')
                .map(|v| v.parse().with_context(|| format!("state setting {key}")))
                .collect()
        };
        let zooms = numbers("zooms")?;
        let bounds = numbers("bounds")?;
        Ok(Self {
            format: value("format")?.to_owned(),
            mlt_shared_dict: value("mlt_shared_dict")? == "true",
            min_zoom: zooms.first().copied().context("zooms")? as u8,
            max_zoom: zooms.get(1).copied().context("zooms")? as u8,
            bounds: bounds.try_into().ok().context("bounds")?,
            natural_earth: value("natural_earth")? == "true",
            no_merge: value("no_merge")? == "true",
            replication_url: value("replication_url").unwrap_or_default().to_owned(),
            sequence: value("sequence")?.parse()?,
        })
    }
}

// Encodings.

/// Ways and node references of pass 2, sorted on disk for [`State::load_ways`].
pub(crate) struct WayLoader {
    ways: PartSorter,
    node_ways: PartSorter,
}

impl WayLoader {
    pub(crate) fn create(state: &State) -> Result<Self> {
        Ok(Self {
            ways: PartSorter::create(&state.dir.join("load-ways"))?,
            node_ways: PartSorter::create(&state.dir.join("load-node-ways"))?,
        })
    }

    pub(crate) fn writer(&self) -> WayLoaderWriter<'_> {
        WayLoaderWriter {
            ways: self.ways.writer(),
            node_ways: self.node_ways.writer(),
        }
    }
}

/// Buffers ways for a [`WayLoader`]; one per thread or block.
pub(crate) struct WayLoaderWriter<'a> {
    ways: PartSorterWriter<'a>,
    node_ways: PartSorterWriter<'a>,
}

impl WayLoaderWriter<'_> {
    /// Collects a way and its node references.
    pub(crate) fn put_way(&mut self, id: i64, refs: &[i64], tags: &[(&str, &str)]) {
        self.ways.add(id as u64, 0, &encode_way(refs, tags));
        for &node in refs {
            self.node_ways.add(node as u64, id as u64, &[]);
        }
    }
}

/// Ingests the `(first, second)` pairs of `sorter` as `pair_key`s with empty values, once each
/// (a closed way repeats its first node).
fn ingest_index(parts: &Parts, sorter: &PartSorter) -> Result<()> {
    ingest_sorted(parts, sorter, |_| {
        let mut last = None;
        move |a, b, _, write| {
            if last != Some((a, b)) {
                write(&pair_key(a as i64, b as i64), &[])?;
                last = Some((a, b));
            }
            Ok(())
        }
    })
}

/// One external sort per partition, so that each partition's records are merged and ingested
/// on their own thread ([`ingest_sorted`]): one merge feeding every partition took half the time
/// of Europe's ways load.
struct PartSorter {
    dir: PathBuf,
    sorters: Vec<Sorter>,
}

impl Drop for PartSorter {
    fn drop(&mut self) {
        // Each sorter removes its own directory.
        self.sorters.clear();
        let _ = std::fs::remove_dir(&self.dir);
    }
}

impl PartSorter {
    /// [`LOAD_BUDGET`] split between the partitions.
    fn create(dir: &Path) -> Result<Self> {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get() / PARTS);
        (0..PARTS)
            .map(|i| {
                Ok(Sorter::with_threads(
                    &dir.join(i.to_string()),
                    LOAD_BUDGET / PARTS,
                    threads,
                )?)
            })
            .collect::<Result<_>>()
            .map(|sorters| Self {
                dir: dir.to_path_buf(),
                sorters,
            })
    }

    fn writer(&self) -> PartSorterWriter<'_> {
        PartSorterWriter(self.sorters.iter().map(Sorter::writer).collect())
    }

    fn len(&self) -> u64 {
        self.sorters.iter().map(Sorter::len).sum()
    }
}

/// Buffers records for a [`PartSorter`]; one per thread or block.
struct PartSorterWriter<'a>(Vec<SorterWriter<'a>>);

impl PartSorterWriter<'_> {
    /// Adds a record to the partition of `first`.
    fn add(&mut self, first: u64, second: u64, data: &[u8]) {
        self.0[part(first)].add(first, second, data);
    }
}

/// Bulk loads each of `parts`, empty, from its sorter in `sorter`, on one thread per partition.
/// `record` makes each thread's handler, which gets every record in key order and a function
/// that writes a key and value.
fn ingest_sorted<F>(
    parts: &Parts,
    sorter: &PartSorter,
    record: impl Fn(usize) -> F + Sync,
) -> Result<()>
where
    F: FnMut(u64, u64, &[u8], &mut dyn FnMut(&[u8], &[u8]) -> Result<()>) -> Result<()>,
{
    std::thread::scope(|s| {
        let workers: Vec<_> = parts
            .0
            .iter()
            .zip(&sorter.sorters)
            .enumerate()
            .map(|(i, (keyspace, sorter))| {
                let record = &record;
                s.spawn(move || -> Result<()> {
                    let mut ingestion = keyspace.start_ingestion()?;
                    let mut handle = record(i);
                    let mut write = |k: &[u8], v: &[u8]| -> Result<()> {
                        ingestion.write(k, v)?;
                        Ok(())
                    };
                    sorter.for_each(|a, b, data| handle(a, b, data, &mut write))?;
                    ingestion.finish()?;
                    Ok(())
                })
            })
            .collect();
        // The scope joins the others when one fails.
        workers
            .into_iter()
            .try_for_each(|w| w.join().expect("ingestion panicked"))
    })
}

/// Records for one partition: keys and values back to back.
#[derive(Default)]
struct IngestBatch {
    bytes: Vec<u8>,
    /// End of each key and of its value in `bytes`.
    ends: Vec<(usize, usize)>,
}

/// Records per batch handed to a partition's ingestion thread.
const INGEST_BATCH: usize = 16 * 1024;

/// Bulk loads empty `parts` on one thread per partition. `feed` calls its argument with each
/// record's first id (which picks the partition), key and value, in key order.
fn ingest_parts(
    parts: &Parts,
    feed: impl FnOnce(&mut dyn FnMut(u64, &[u8], &[u8])) -> Result<()>,
) -> Result<()> {
    std::thread::scope(|s| {
        let mut senders = Vec::new();
        let mut workers = Vec::new();
        for keyspace in &parts.0 {
            let (send, receive) = std::sync::mpsc::sync_channel::<IngestBatch>(4);
            senders.push(send);
            workers.push(s.spawn(move || -> Result<()> {
                let mut ingestion = keyspace.start_ingestion()?;
                for batch in receive {
                    let mut start = 0;
                    for &(key_end, end) in &batch.ends {
                        ingestion
                            .write(&batch.bytes[start..key_end], &batch.bytes[key_end..end])?;
                        start = end;
                    }
                }
                ingestion.finish()?;
                Ok(())
            }));
        }
        let mut batches: Vec<IngestBatch> = (0..PARTS).map(|_| IngestBatch::default()).collect();
        // A worker that failed drops its receiver; its error is reported below.
        let mut failed = false;
        let fed = feed(&mut |id, key, value| {
            let part = part(id);
            let batch = &mut batches[part];
            batch.bytes.extend_from_slice(key);
            let key_end = batch.bytes.len();
            batch.bytes.extend_from_slice(value);
            batch.ends.push((key_end, batch.bytes.len()));
            if batch.ends.len() >= INGEST_BATCH {
                failed |= senders[part].send(std::mem::take(batch)).is_err();
            }
        });
        for (send, batch) in senders.iter().zip(batches) {
            if !batch.ends.is_empty() {
                failed |= send.send(batch).is_err();
            }
        }
        drop(senders);
        let mut result = fed;
        for w in workers {
            let r = w.join().expect("ingestion panicked");
            if result.is_ok() {
                result = r;
            }
        }
        if result.is_ok() && failed {
            bail!("an ingestion thread stopped early");
        }
        result
    })
}

fn id_key(id: i64) -> [u8; 8] {
    (id as u64).to_be_bytes()
}

fn pair_key(a: i64, b: i64) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[..8].copy_from_slice(&id_key(a));
    k[8..].copy_from_slice(&id_key(b));
    k
}

fn tile_key(tile_id: u64, source: u64) -> [u8; 16] {
    pair_key(tile_id as i64, source as i64)
}

fn feature_value(key: u64, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + data.len());
    v.extend_from_slice(&key.to_be_bytes());
    v.extend_from_slice(data);
    v
}

fn coord_value([lon, lat]: [i32; 2]) -> [u8; 8] {
    let mut v = [0u8; 8];
    v[..4].copy_from_slice(&lon.to_le_bytes());
    v[4..].copy_from_slice(&lat.to_le_bytes());
    v
}

/// The second ids of the 16-byte keys starting with `prefix`.
fn second_ids(keyspace: &Keyspace, prefix: [u8; 8]) -> Result<Vec<i64>> {
    keyspace
        .prefix(prefix)
        .map(|kv| {
            let k = kv.key()?;
            Ok(u64::from_be_bytes(k[8..16].try_into().context("corrupt index key")?) as i64)
        })
        .collect()
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// Reads values back from an encoding.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (&b, rest) = self.0.split_first()?;
            self.0 = rest;
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }

    fn str(&mut self) -> Option<String> {
        let len = usize::try_from(self.varint()?).ok()?;
        let (s, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        String::from_utf8(s.to_vec()).ok()
    }

    fn tags(&mut self) -> Option<Vec<(String, String)>> {
        let n = self.varint()?;
        (0..n).map(|_| Some((self.str()?, self.str()?))).collect()
    }
}

fn put_tags<'a>(out: &mut Vec<u8>, tags: impl ExactSizeIterator<Item = (&'a str, &'a str)>) {
    put_varint(out, tags.len() as u64);
    for (k, v) in tags {
        put_str(out, k);
        put_str(out, v);
    }
}

/// Node ids (zigzag deltas), then tags.
pub(crate) fn encode_way(refs: &[i64], tags: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(refs.len() * 3 + 16);
    put_varint(&mut out, refs.len() as u64);
    let mut prev = 0i64;
    for &r in refs {
        put_varint(&mut out, zigzag(r - prev));
        prev = r;
    }
    put_tags(&mut out, tags.iter().copied());
    out
}

pub(crate) fn decode_way(bytes: &[u8]) -> Option<WayData> {
    let mut r = Reader(bytes);
    let n = r.varint()?;
    let mut prev = 0i64;
    let refs = (0..n)
        .map(|_| {
            prev += unzigzag(r.varint()?);
            Some(prev)
        })
        .collect::<Option<_>>()?;
    Some(WayData {
        refs,
        tags: r.tags()?,
    })
}

/// Tags, then members: kind, id (zigzag delta), role.
pub(crate) fn encode_relation(rel: &OsmRelation) -> Vec<u8> {
    let mut out = Vec::new();
    put_tags(&mut out, rel.tags.iter().map(|(k, v)| (&**k, &**v)));
    put_varint(&mut out, rel.members.len() as u64);
    let mut prev = 0i64;
    for m in &rel.members {
        out.push(match m.kind {
            MemberKind::Node => 0,
            MemberKind::Way => 1,
            MemberKind::Relation => 2,
        });
        put_varint(&mut out, zigzag(m.id - prev));
        prev = m.id;
        put_str(&mut out, &m.role);
    }
    out
}

pub(crate) fn decode_relation(id: i64, bytes: &[u8]) -> Option<OsmRelation> {
    let mut r = Reader(bytes);
    let tags = r
        .tags()?
        .into_iter()
        .map(|(k, v)| (k.into_boxed_str(), v.into_boxed_str()))
        .collect();
    let n = r.varint()?;
    let mut prev = 0i64;
    let members = (0..n)
        .map(|_| {
            let (&kind, rest) = r.0.split_first()?;
            r.0 = rest;
            let kind = match kind {
                0 => MemberKind::Node,
                1 => MemberKind::Way,
                _ => MemberKind::Relation,
            };
            prev += unzigzag(r.varint()?);
            Some(Member {
                kind,
                id: prev,
                role: r.str()?.into_boxed_str(),
            })
        })
        .collect::<Option<_>>()?;
    Some(OsmRelation { id, tags, members })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ways_and_relations_round_trip() {
        let refs = [5, 3, 1_000_000_000_000, 7];
        let way = decode_way(&encode_way(&refs, &[("highway", "residential")])).unwrap();
        assert_eq!(way.refs, refs);
        assert_eq!(way.tags, [("highway".to_owned(), "residential".to_owned())]);

        let rel = OsmRelation {
            id: 9,
            tags: vec![("type".into(), "multipolygon".into())],
            members: vec![
                Member {
                    kind: MemberKind::Way,
                    id: 42,
                    role: "outer".into(),
                },
                Member {
                    kind: MemberKind::Node,
                    id: 7,
                    role: "".into(),
                },
            ],
        };
        let back = decode_relation(9, &encode_relation(&rel)).unwrap();
        assert_eq!(back.tags, rel.tags);
        assert_eq!(back.members.len(), 2);
        assert_eq!((back.members[0].id, &*back.members[0].role), (42, "outer"));
        assert_eq!(
            (back.members[1].kind, back.members[1].id),
            (MemberKind::Node, 7)
        );
    }

    #[test]
    fn meta_round_trips() {
        let meta = Meta {
            format: "mlt-web".into(),
            mlt_shared_dict: false,
            min_zoom: 0,
            max_zoom: 14,
            bounds: [20.25, 43.5, 29.75, 48.25],
            natural_earth: true,
            no_merge: false,
            replication_url: "https://download.geofabrik.de/europe/romania-updates".into(),
            sequence: 4711,
        };
        assert_eq!(Meta::parse(&meta.to_string()).unwrap(), meta);
    }

    /// The bulk loads of a build answer the same queries as batch writes, once per key.
    #[test]
    fn bulk_loads_index_ways_relations_and_features() {
        let dir = std::env::temp_dir().join(format!("rustile-state-bulk-{}", std::process::id()));
        let state = State::create(&dir).unwrap();
        let rel = |id: i64, way: i64| OsmRelation {
            id,
            tags: vec![("type".into(), "multipolygon".into())],
            members: vec![
                Member {
                    kind: MemberKind::Way,
                    id: way,
                    role: "outer".into(),
                },
                // A way listed twice in one relation.
                Member {
                    kind: MemberKind::Way,
                    id: way,
                    role: "inner".into(),
                },
            ],
        };
        state
            .load_relations(&[rel(500, 100), rel(501, 100)])
            .unwrap();

        let loader = WayLoader::create(&state).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                loader
                    .writer()
                    .put_way(101, &[3, 4, 5, 3], &[("area", "yes")]);
            });
            s.spawn(|| {
                loader
                    .writer()
                    .put_way(100, &[1, 2, 3], &[("highway", "path")]);
            });
        });
        state.load_ways(loader).unwrap();

        let element = 100u64 << 2 | 1;
        let tiles = vec![
            (
                7,
                vec![
                    (
                        rustile_sort::pack_key(7, 3, 1),
                        element << 8 | 1,
                        b"de".to_vec(),
                    ),
                    (
                        rustile_sort::pack_key(7, 3, 0),
                        element << 8,
                        b"abc".to_vec(),
                    ),
                ],
            ),
            (
                9,
                vec![(
                    rustile_sort::pack_key(9, 3, 0),
                    (element + 4) << 8,
                    b"x".to_vec(),
                )],
            ),
        ];
        state.load_features(tiles.into_iter()).unwrap();

        assert_eq!(state.way(100).unwrap().unwrap().refs, [1, 2, 3]);
        assert_eq!(state.ways_of_node(3).unwrap(), [100, 101]);
        assert_eq!(state.ways_of_node(4).unwrap(), [101]);
        assert_eq!(state.relations_of_way(100).unwrap(), [500, 501]);
        assert_eq!(state.relation(501).unwrap().unwrap().members.len(), 2);
        assert_eq!(state.tiles_of_element(element).unwrap(), [7]);
        assert_eq!(state.tiles_of_element(element + 4).unwrap(), [9]);
        assert_eq!(state.tile_features(7).unwrap().len(), 2);
        // The temporary sorts are gone.
        assert!(!dir.join("load-ways").exists());
        assert!(!dir.join("load-node-ways").exists());
        assert!(!dir.join("load-element-tiles").exists());
        drop(state);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn updates_override_and_delete_the_build_nodes() {
        let dir = std::env::temp_dir().join(format!("rustile-state-nodes-{}", std::process::id()));
        let state = State::create(&dir).unwrap();
        state
            .write_nodes(&NodeStore::from_nodes(vec![
                (3, [30, 31]),
                (1, [10, 11]),
                (2, [20, 21]),
            ]))
            .unwrap();
        let mut batch = state.batch();
        batch.put_node(2, [22, 23]);
        batch.remove_node(3);
        batch.put_node(4, [40, 41]);
        batch.commit().unwrap();
        drop(state);
        let state = State::open(&dir).unwrap();
        assert_eq!(state.node(1).unwrap(), Some([10, 11]));
        assert_eq!(state.node(2).unwrap(), Some([22, 23]));
        assert_eq!(state.node(3).unwrap(), None);
        assert_eq!(state.node(4).unwrap(), Some([40, 41]));
        assert_eq!(state.node(5).unwrap(), None);
        drop(state);

        // An earlier layout kept the changed nodes in `node_changes`: opening migrates them.
        {
            let db = Database::builder(dir.join("db")).open().unwrap();
            let overlay = db
                .keyspace("node_overlay", KeyspaceCreateOptions::default)
                .unwrap();
            let old = db
                .keyspace("node_changes", KeyspaceCreateOptions::default)
                .unwrap();
            for kv in overlay.iter() {
                let (k, v) = kv.into_inner().unwrap();
                old.insert(k, v).unwrap();
            }
            db.delete_keyspace(overlay).unwrap();
            db.persist(PersistMode::SyncAll).unwrap();
        }
        let state = State::open(&dir).unwrap();
        assert_eq!(state.node(2).unwrap(), Some([22, 23]));
        assert_eq!(state.node(3).unwrap(), None);
        assert_eq!(state.node(4).unwrap(), Some([40, 41]));
        drop(state);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pending_updates_round_trip() {
        let pending = Pending {
            files: vec!["a/1.osc.gz".into(), "b.osc".into()],
            sequence: 7_408_222,
            nodes: vec![-3, 1, 12_000_000_000],
            ways: vec![5],
            relations: vec![],
            dirty: vec![0, u64::from(u32::MAX) << 8],
        };
        assert_eq!(Pending::decode(&pending.encode()), Some(pending));
    }

    #[test]
    fn state_indexes_ways_relations_and_features() {
        let dir = std::env::temp_dir().join(format!("rustile-state-{}", std::process::id()));
        let state = State::create(&dir).unwrap();
        let mut batch = state.batch();
        batch.put_node(1, [10, 20]);
        batch.put_way(100, &[1, 2, 3], &[("highway", "path")]);
        batch.put_relation(&OsmRelation {
            id: 500,
            tags: vec![],
            members: vec![Member {
                kind: MemberKind::Way,
                id: 100,
                role: "outer".into(),
            }],
        });
        let element = 100u64 << 2 | 1;
        batch.put_feature(rustile_sort::pack_key(7, 3, 0), element << 8, b"abc");
        batch.put_feature(rustile_sort::pack_key(7, 3, 1), element << 8 | 1, b"de");
        batch.put_feature(
            rustile_sort::pack_key(9, 3, 0),
            (element + 4) << 8,
            b"other",
        );
        batch.commit().unwrap();

        assert_eq!(state.node(1).unwrap(), Some([10, 20]));
        assert_eq!(state.ways_of_node(2).unwrap(), [100]);
        assert_eq!(state.relations_of_way(100).unwrap(), [500]);
        assert_eq!(state.tiles_of_element(element).unwrap(), [7]);
        assert_eq!(state.tile_features(7).unwrap().len(), 2);

        let mut batch = state.batch();
        let keys = state.feature_keys(element, 7).unwrap();
        batch.remove_features(element, 7, keys);
        batch.remove_way(100, &[1, 2, 3]);
        batch.commit().unwrap();
        assert_eq!(
            state.tile_features(7).unwrap(),
            [] as [(u64, u64, Vec<u8>); 0]
        );
        assert_eq!(state.tile_features(9).unwrap().len(), 1);
        assert_eq!(state.tiles_of_element(element).unwrap(), [] as [u64; 0]);
        assert_eq!(state.ways_of_node(2).unwrap(), [] as [i64; 0]);
        assert!(state.way(100).unwrap().is_none());
        drop(state);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
