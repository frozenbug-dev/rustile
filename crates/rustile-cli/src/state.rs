//! Build state kept for incremental updates (`build --persist`, `update`): the OSM data needed to
//! render elements again, and every rendered feature keyed by tile and by element.
//!
//! One fjall database with these keyspaces (ids and tile ids big-endian, so byte order is
//! numeric order):
//! - `nodes`: node id → `[lon, lat]` in 1e-7 degrees (two `i32` LE)
//! - `ways`: way id → node ids and tags ([`encode_way`])
//! - `node_ways`: node id, way id → nothing: the ways using a node
//! - `relations`: relation id → tags and members, for relations the profile keeps
//! - `way_rels`: way id, relation id → nothing: the kept relations a way belongs to
//! - `tiles`: tile id, source → packed sort key and encoded feature: the rendered features
//! - `element_tiles`: element, tile id → nothing: the tiles an element has features in
//! - `meta`: settings of the build ([`Meta`])
//!
//! A feature's source is its element (`SourceFeature::source_key`) shifted left by 8, plus its
//! index among the element's features.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use fjall::{Database, Keyspace, KeyspaceCreateOptions, PersistMode};
use rustile_osm::{Member, MemberKind, NodeStore, OsmRelation};

/// File marking a directory as ours, so that it may be replaced.
const MARKER: &str = "rustile-state";

pub(crate) struct State {
    pub(crate) dir: PathBuf,
    db: Database,
    nodes: Keyspace,
    ways: Keyspace,
    node_ways: Keyspace,
    relations: Keyspace,
    way_rels: Keyspace,
    tiles: Keyspace,
    element_tiles: Keyspace,
    meta: Keyspace,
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
        Self::open_db(dir)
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
        Ok(Self {
            dir: dir.to_path_buf(),
            nodes: keyspace("nodes")?,
            ways: keyspace("ways")?,
            node_ways: keyspace("node_ways")?,
            relations: keyspace("relations")?,
            way_rels: keyspace("way_rels")?,
            tiles: keyspace("tiles")?,
            element_tiles: keyspace("element_tiles")?,
            meta: keyspace("meta")?,
            db,
        })
    }

    /// Writes everything to disk.
    pub(crate) fn persist(&self) -> Result<()> {
        self.db.persist(PersistMode::SyncAll)?;
        Ok(())
    }

    // Building.

    /// Stores every node of a sorted node store (bulk load, into an empty keyspace).
    pub(crate) fn write_nodes(&self, nodes: &NodeStore) -> Result<()> {
        let mut ingestion = self.nodes.start_ingestion()?;
        let mut result = Ok(());
        let sorted = nodes.for_each_sorted(|id, c| {
            if result.is_ok() {
                result = ingestion.write(id_key(id), coord_value(c));
            }
        });
        if sorted.is_none() {
            bail!("--persist needs the sorted node store (`--nodes sorted`)");
        }
        result?;
        ingestion.finish()?;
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

    /// Bulk loads rendered features at the end of a build: `tiles` yields each tile's id and
    /// features (packed key, source, encoded feature), in tile id order, into an empty `tiles`
    /// keyspace.
    pub(crate) fn load_features(
        &self,
        tiles: impl Iterator<Item = (u64, Vec<(u64, u64, Vec<u8>)>)>,
    ) -> Result<()> {
        let mut ingestion = self.tiles.start_ingestion()?;
        let mut index = self.batch();
        for (tile_id, mut features) in tiles {
            features.sort_unstable_by_key(|f| f.1);
            for (key, source, data) in features {
                ingestion.write(tile_key(tile_id, source), feature_value(key, &data))?;
                index.writes.insert(
                    &self.element_tiles,
                    pair_key((source >> 8) as i64, tile_id as i64),
                    [],
                );
                index.len += 1;
            }
            if index.len >= 1 << 20 {
                std::mem::replace(&mut index, self.batch()).commit()?;
            }
        }
        ingestion.finish()?;
        index.commit()
    }

    /// Empties the feature keyspaces (before loading them again).
    pub(crate) fn clear_features(&self) -> Result<()> {
        self.tiles.clear()?;
        self.element_tiles.clear()?;
        Ok(())
    }

    // Reading.

    pub(crate) fn node(&self, id: i64) -> Result<Option<[i32; 2]>> {
        Ok(self.nodes.get(id_key(id))?.map(|v| {
            let v: &[u8] = &v;
            [
                i32::from_le_bytes(v[..4].try_into().expect("8-byte value")),
                i32::from_le_bytes(v[4..8].try_into().expect("8-byte value")),
            ]
        }))
    }

    pub(crate) fn way(&self, id: i64) -> Result<Option<WayData>> {
        self.ways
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
        second_ids(&self.node_ways, id_key(id))
    }

    /// The kept relations that way `id` belongs to.
    pub(crate) fn relations_of_way(&self, id: i64) -> Result<Vec<i64>> {
        second_ids(&self.way_rels, id_key(id))
    }

    /// The tiles element `element` has features in.
    pub(crate) fn tiles_of_element(&self, element: u64) -> Result<Vec<u64>> {
        second_ids(&self.element_tiles, element.to_be_bytes())
            .map(|ids| ids.into_iter().map(|t| t as u64).collect())
    }

    /// The features of tile `tile_id`: packed key, source and encoded feature, in no particular
    /// order.
    pub(crate) fn tile_features(&self, tile_id: u64) -> Result<Vec<(u64, u64, Vec<u8>)>> {
        let mut out = Vec::new();
        for kv in self.tiles.prefix(tile_id.to_be_bytes()) {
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

    pub(crate) fn remove_node(&mut self, id: i64) {
        self.writes.remove(&self.state.nodes, id_key(id));
        self.len += 1;
    }

    /// Stores a way and indexes its nodes.
    pub(crate) fn put_way(&mut self, id: i64, refs: &[i64], tags: &[(&str, &str)]) {
        self.writes
            .insert(&self.state.ways, id_key(id), encode_way(refs, tags));
        for &node in refs {
            self.writes
                .insert(&self.state.node_ways, pair_key(node, id), []);
        }
        self.len += 1 + refs.len();
    }

    /// Removes a way stored with `refs`, and its node index.
    pub(crate) fn remove_way(&mut self, id: i64, refs: &[i64]) {
        self.writes.remove(&self.state.ways, id_key(id));
        for &node in refs {
            self.writes
                .remove(&self.state.node_ways, pair_key(node, id));
        }
        self.len += 1 + refs.len();
    }

    /// Stores a relation and indexes its member ways.
    pub(crate) fn put_relation(&mut self, rel: &OsmRelation) {
        self.writes
            .insert(&self.state.relations, id_key(rel.id), encode_relation(rel));
        for m in rel.members.iter().filter(|m| m.kind == MemberKind::Way) {
            self.writes
                .insert(&self.state.way_rels, pair_key(m.id, rel.id), []);
        }
        self.len += 1 + rel.members.len();
    }

    /// Removes a relation and its member index.
    pub(crate) fn remove_relation(&mut self, rel: &OsmRelation) {
        self.writes.remove(&self.state.relations, id_key(rel.id));
        for m in rel.members.iter().filter(|m| m.kind == MemberKind::Way) {
            self.writes
                .remove(&self.state.way_rels, pair_key(m.id, rel.id));
        }
        self.len += 1 + rel.members.len();
    }

    /// Stores a rendered feature.
    pub(crate) fn put_feature(&mut self, key: u64, source: u64, data: &[u8]) {
        let tile_id = rustile_sort::key_tile_id(key);
        self.writes.insert(
            &self.state.tiles,
            tile_key(tile_id, source),
            feature_value(key, data),
        );
        self.writes.insert(
            &self.state.element_tiles,
            pair_key((source >> 8) as i64, tile_id as i64),
            [],
        );
        self.len += 2;
    }

    /// Removes the features of `element` in tile `tile_id`.
    pub(crate) fn remove_features(&mut self, element: u64, tile_id: u64) -> Result<()> {
        let mut prefix = tile_id.to_be_bytes().to_vec();
        prefix.extend_from_slice(&(element << 8).to_be_bytes()[..7]);
        for kv in self.state.tiles.prefix(prefix) {
            self.writes.remove(&self.state.tiles, kv.key()?);
        }
        self.writes.remove(
            &self.state.element_tiles,
            pair_key(element as i64, tile_id as i64),
        );
        self.len += 1;
        Ok(())
    }

    pub(crate) fn commit(self) -> Result<()> {
        self.writes.commit()?;
        Ok(())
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
        batch.remove_features(element, 7).unwrap();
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
