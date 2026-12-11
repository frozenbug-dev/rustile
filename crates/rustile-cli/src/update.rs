//! `rustile update`: applies OSM changes to a build kept with `--persist`, re-rendering only the
//! changed elements and re-encoding only the tiles they touch.
//!
//! 1. Read the changes (`.osc.gz` files, or the next diffs from the replication server).
//! 2. Find the elements to render again: the changed nodes, ways and relations; the ways that use
//!    a changed node; the relations of those ways (their geometry changed); and the member ways
//!    of changed relations (their parent tags may have changed).
//! 3. Delete those elements' features, apply the changes to the stored OSM data, render the
//!    elements again from it and store the new features.
//! 4. Encode every tile that lost or gained a feature. An `MBTiles` archive gets just those
//!    tiles, in one transaction; a `PMTiles` one is written again, copying all other tiles.
//!
//! Steps 3 and 4 can be repeated: the first commit records the affected elements and the tiles
//! that lost features ([`Pending`]), and an update that finds such a record (because the last
//! one was stopped) finishes it before anything else.
//!
//! Lookups in the state go in key order and in parallel ([`lookup_sorted`]): neighbouring keys
//! share LSM blocks, so sorted lookups mostly hit the block cache. Looking up a day of Europe's
//! changes in hash order, on one thread, loaded and checksummed a block from disk per node.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use pmtiles::PmTilesReader;
use rayon::prelude::*;
use rustile_archive::{ArchiveFormat, PmTilesSink};
use rustile_core::{EXTENT, Profile, TileCoord};
use rustile_mlt::TileEncoder;
use rustile_osm::{
    MemberBuf, MemberKind, MemberWaysWriter, NodeStore, OsmElement, OsmGeometry, OsmRelation,
};
use rustile_shortbread::Shortbread;
use rustile_sort::{Backend, FeatureStore, Tile};
use tracing::info;

use crate::osc::Changes;
use crate::osm_source::{
    MemberIndex, is_area_relation, process_node, process_relation, process_way,
};
use crate::pipeline::{Coverage, NoMerge, Renderer, archive_info, encode_tile, parse_format};
use crate::state::{Meta, Pending, State, WayData};

pub(crate) struct UpdateConfig {
    /// The `--persist` directory of the build.
    pub(crate) state: PathBuf,
    /// The archive the build wrote; replaced by the updated one.
    pub(crate) archive: PathBuf,
    /// Change files to apply, in order. Empty: download the next ones from the replication
    /// server recorded in the state.
    pub(crate) osc: Vec<PathBuf>,
    /// At most this many replication diffs per run.
    pub(crate) max_diffs: usize,
    /// A replication server and sequence to follow from now on, replacing the state's.
    pub(crate) replication: Option<(String, i64)>,
}

pub(crate) fn update(config: &UpdateConfig) -> Result<()> {
    let state = State::open(&config.state)?;
    let meta = state.meta()?;
    let profile = Shortbread {
        natural_earth: meta.natural_earth,
    };
    if meta.no_merge {
        run(&NoMerge(profile), &state, meta, config)
    } else {
        run(&profile, &state, meta, config)
    }
}

fn run(profile: &impl Profile, state: &State, mut meta: Meta, config: &UpdateConfig) -> Result<()> {
    let format = ArchiveFormat::of(&config.archive)?;
    if !config.archive.is_file() {
        bail!("--archive {}: no such file", config.archive.display());
    }
    if let Some(pending) = state.pending()? {
        info!(
            files = pending.files.len(),
            sequence = pending.sequence,
            "finishing the interrupted update first"
        );
        let changes = read_changes(&pending.files)
            .context("the interrupted update's change files are needed to finish it")?;
        let affected = Affected {
            nodes: pending.nodes.iter().copied().collect(),
            ways: pending.ways.iter().copied().collect(),
            relations: pending.relations.iter().copied().collect(),
        };
        apply_changes(
            profile, state, &mut meta, config, format, &changes, &affected, pending,
        )?;
    }
    if let Some((url, sequence)) = &config.replication {
        url.trim_end_matches('/')
            .clone_into(&mut meta.replication_url);
        meta.sequence = *sequence;
        state.set_meta(&meta)?;
        info!(url = %meta.replication_url, sequence, "following a new replication server");
    }
    let (files, sequence) = if config.osc.is_empty() {
        download_diffs(state, &meta, config.max_diffs)?
    } else {
        (config.osc.clone(), meta.sequence)
    };
    if files.is_empty() {
        info!(sequence = meta.sequence, "up to date");
        return Ok(());
    }
    let changes = read_changes(&files)?;
    let t = Instant::now();
    let affected = Affected::find(state, &changes)?;
    tracing::debug!(elapsed = ?t.elapsed(), "found affected");
    let pending = Pending {
        files,
        sequence,
        ..Pending::default()
    };
    apply_changes(
        profile, state, &mut meta, config, format, &changes, &affected, pending,
    )
}

fn read_changes(files: &[PathBuf]) -> Result<Changes> {
    let mut changes = Changes::default();
    for file in files {
        changes.read_file(file)?;
    }
    info!(
        files = files.len(),
        nodes = changes.nodes.len(),
        ways = changes.ways.len(),
        relations = changes.relations.len(),
        "changes read"
    );
    Ok(changes)
}

/// Everything after finding the affected elements: the state, then the archive, then the
/// sequence. The first commit stores `pending`, and the last one clears it, so that an update
/// stopped in between is finished by the next one.
#[expect(clippy::too_many_arguments, reason = "the steps of one update")]
fn apply_changes(
    profile: &impl Profile,
    state: &State,
    meta: &mut Meta,
    config: &UpdateConfig,
    format: ArchiveFormat,
    changes: &Changes,
    affected: &Affected,
    pending: Pending,
) -> Result<()> {
    let started = Instant::now();
    let t = Instant::now();
    let sequence = pending.sequence;
    let mut dirty = apply(profile, state, changes, affected, pending)?;
    tracing::debug!(elapsed = ?t.elapsed(), "applied");
    let rendered = render(profile, state, meta, changes, affected)?;
    tracing::debug!(elapsed = ?t.elapsed(), "rendered");
    store_features(state, &rendered, &mut dirty)?;
    info!(
        nodes = affected.nodes.len(),
        ways = affected.ways.len(),
        relations = affected.relations.len(),
        features = rendered.len(),
        dirty_tiles = dirty.len(),
        elapsed = ?t.elapsed(),
        "rendered again"
    );

    let t = Instant::now();
    let encoded = encode_dirty(profile, state, meta, &dirty)?;
    tracing::debug!(elapsed = ?t.elapsed(), "encoded");
    match format {
        ArchiveFormat::MbTiles => {
            let changed = rustile_archive::mbtiles::update(
                &config.archive,
                encoded.iter().map(|(&id, tile)| {
                    (
                        TileCoord::from_tile_id(id),
                        tile.as_ref().map(|(_, data)| data.as_slice()),
                    )
                }),
            )?;
            info!(changed, elapsed = ?t.elapsed(), "archive updated in place");
        }
        ArchiveFormat::PmTiles => {
            let written = rewrite_archive(profile, meta, &config.archive, &encoded)?;
            info!(tiles = written, changed = encoded.len(), elapsed = ?t.elapsed(), "archive written");
        }
    }

    meta.sequence = sequence;
    let mut batch = state.batch();
    batch.finish_update(meta);
    batch.commit()?;
    state.persist()?;
    info!(sequence, total = ?started.elapsed(), "updated");
    Ok(())
}

/// The elements to render again.
#[derive(Debug, Default)]
struct Affected {
    nodes: BTreeSet<i64>,
    ways: BTreeSet<i64>,
    relations: BTreeSet<i64>,
}

impl Affected {
    /// Reads the stored data as it was before the changes.
    fn find(state: &State, changes: &Changes) -> Result<Self> {
        let mut a = Self::default();
        a.nodes.extend(changes.nodes.keys());
        a.ways.extend(changes.ways.keys());
        let nodes: Vec<i64> = a.nodes.iter().copied().collect();
        a.ways.extend(
            lookup_sorted(&nodes, |&n| state.ways_of_node(n))?
                .into_iter()
                .flatten(),
        );
        a.relations.extend(changes.relations.keys());
        let ways: Vec<i64> = a.ways.iter().copied().collect();
        a.relations.extend(
            lookup_sorted(&ways, |&w| state.relations_of_way(w))?
                .into_iter()
                .flatten(),
        );
        // Ways are rendered with their relations' tags (boundaries), so the members of a changed
        // relation, before and after, are rendered again too.
        for (&id, new) in &changes.relations {
            let old = state.relation(id)?;
            for rel in old.iter().chain(new) {
                a.ways.extend(
                    rel.members
                        .iter()
                        .filter(|m| m.kind == MemberKind::Way)
                        .map(|m| m.id),
                );
            }
        }
        Ok(a)
    }

    /// Element keys (`SourceFeature::source_key`) of all affected elements.
    fn elements(&self) -> impl Iterator<Item = u64> + '_ {
        let key = |id: i64, kind: u64| ((id as u64) << 2) | kind;
        self.nodes
            .iter()
            .map(move |&id| key(id, 0))
            .chain(self.ways.iter().map(move |&id| key(id, 1)))
            .chain(self.relations.iter().map(move |&id| key(id, 2)))
    }
}

/// Deletes the affected elements' features and applies the changes to the stored OSM data.
/// Returns the tiles that lost features, now or in the interrupted run `pending` records.
fn apply(
    profile: &impl Profile,
    state: &State,
    changes: &Changes,
    affected: &Affected,
    mut pending: Pending,
) -> Result<BTreeSet<u64>> {
    let mut dirty: BTreeSet<u64> = pending.dirty.iter().copied().collect();
    // Removals first, in their own batch: a batch must not remove and insert the same key.
    let mut batch = state.batch();
    let elements: Vec<u64> = affected.elements().collect();
    let mut pieces: Vec<(u64, u64)> = elements
        .iter()
        .zip(lookup_sorted(&elements, |&e| state.tiles_of_element(e))?)
        .flat_map(|(&element, tiles)| tiles.into_iter().map(move |tile| (tile, element)))
        .collect();
    // In `tiles` key order, for the scans that find each piece's features.
    pieces.sort_unstable();
    for (piece, keys) in pieces
        .iter()
        .zip(lookup_sorted(&pieces, |&(tile, element)| {
            state.feature_keys(element, tile)
        })?)
    {
        let &(tile, element) = piece;
        batch.remove_features(element, tile, keys);
        dirty.insert(tile);
    }
    for (&id, new) in &changes.nodes {
        if new.is_none() {
            batch.remove_node(id);
        }
    }
    let mut way_ids: Vec<i64> = changes.ways.keys().copied().collect();
    way_ids.sort_unstable();
    for (&id, old) in way_ids
        .iter()
        .zip(lookup_sorted(&way_ids, |&w| state.way(w))?)
    {
        if let Some(old) = old {
            batch.remove_way(id, &old.refs);
        }
    }
    for &id in changes.relations.keys() {
        if let Some(old) = state.relation(id)? {
            batch.remove_relation(&old);
        }
    }
    pending.nodes = affected.nodes.iter().copied().collect();
    pending.ways = affected.ways.iter().copied().collect();
    pending.relations = affected.relations.iter().copied().collect();
    pending.dirty = dirty.iter().copied().collect();
    batch.put_pending(&pending);
    batch.commit()?;
    // On disk before anything else changes, so that a crash cannot keep later commits only.
    state.persist()?;

    let mut batch = state.batch();
    for (&id, new) in &changes.nodes {
        if let Some(node) = new {
            batch.put_node(id, node.coord);
        }
    }
    for (&id, new) in &changes.ways {
        if let Some(way) = new {
            let tags: Vec<(&str, &str)> = way
                .tags
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            batch.put_way(id, &way.refs, &tags);
        }
    }
    for new in changes.relations.values().flatten() {
        let tags: Vec<(&str, &str)> = new.tags.iter().map(|(k, v)| (&**k, &**v)).collect();
        if profile.keep_relation(&tags) {
            batch.put_relation(new);
        }
    }
    batch.commit()?;
    Ok(dirty)
}

/// Packed key, source and encoded feature.
type Entry = (u64, u64, Vec<u8>);

/// Encoded tiles by tile id; `None` for a tile that is now empty.
type Encoded = BTreeMap<u64, Option<(TileCoord, Vec<u8>)>>;

/// The stored data the affected elements are rendered from, as it is after the changes.
struct Loaded {
    ways: HashMap<i64, WayData>,
    /// The affected relations, and every relation of the affected ways (for their parent tags).
    relations: Vec<OsmRelation>,
    /// Member ways of the area relations rendered again.
    member_ways: HashMap<i64, Vec<i64>>,
    /// The nodes of all those ways.
    nodes: NodeStore,
}

impl Loaded {
    fn read(state: &State, affected: &Affected) -> Result<Self> {
        // The ways and relations as they are now, and every relation the ways belong to (for their
        // parent tags).
        let mut ways = HashMap::new();
        let mut relation_ids: BTreeSet<i64> = affected.relations.clone();
        let way_ids: Vec<i64> = affected.ways.iter().copied().collect();
        let found = lookup_sorted(&way_ids, |&id| {
            Ok(match state.way(id)? {
                Some(way) => Some((way, state.relations_of_way(id)?)),
                None => None,
            })
        })?;
        for (&id, found) in way_ids.iter().zip(found) {
            if let Some((way, rels)) = found {
                ways.insert(id, way);
                relation_ids.extend(rels);
            }
        }
        let relation_ids: Vec<i64> = relation_ids.into_iter().collect();
        let relations: Vec<OsmRelation> = lookup_sorted(&relation_ids, |&id| state.relation(id))?
            .into_iter()
            .flatten()
            .collect();
        // Member ways of the relations rendered again, and the nodes of all ways.
        let mut member_ids: Vec<i64> = relations
            .iter()
            .filter(|r| affected.relations.contains(&r.id) && is_area_relation(r))
            .flat_map(|r| r.members.iter().filter(|m| m.kind == MemberKind::Way))
            .map(|m| m.id)
            .collect();
        member_ids.sort_unstable();
        member_ids.dedup();
        let member_ways: HashMap<i64, Vec<i64>> = member_ids
            .iter()
            .zip(lookup_sorted(&member_ids, |&id| state.way(id))?)
            .filter_map(|(&id, way)| Some((id, way?.refs)))
            .collect();
        let mut node_ids: Vec<i64> = ways
            .values()
            .flat_map(|w| w.refs.iter())
            .chain(member_ways.values().flatten())
            .copied()
            .collect();
        node_ids.par_sort_unstable();
        node_ids.dedup();
        let nodes: Vec<(i64, [i32; 2])> = node_ids
            .iter()
            .zip(lookup_sorted(&node_ids, |&id| state.node(id))?)
            .filter_map(|(&id, c)| Some((id, c?)))
            .collect();
        Ok(Self {
            ways,
            relations,
            member_ways,
            nodes: NodeStore::from_nodes(nodes),
        })
    }
}

/// Renders the affected elements from the updated data.
fn render(
    profile: &impl Profile,
    state: &State,
    meta: &Meta,
    changes: &Changes,
    affected: &Affected,
) -> Result<Vec<Entry>> {
    let Loaded {
        ways,
        relations,
        member_ways,
        nodes,
    } = Loaded::read(state, affected)?;
    let areas: Vec<&OsmRelation> = relations
        .iter()
        .filter(|r| affected.relations.contains(&r.id) && is_area_relation(r))
        .collect();

    let tmp = state.dir.join("update-tmp");
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    let store = FeatureStore::create(&tmp.join("features"), Backend::Spill { budget: 1 << 30 })?;
    let renderer = Renderer::new(profile, meta.min_zoom, meta.max_zoom);
    {
        let mut out = store.writer();
        for &id in &affected.nodes {
            let Some(Some(node)) = changes.nodes.get(&id) else {
                continue;
            };
            if node.tags.is_empty() {
                continue;
            }
            let tags: Vec<(&str, &str)> = node
                .tags
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let element = OsmElement {
                id,
                tags: &tags,
                geometry: OsmGeometry::Node {
                    lon: f64::from(node.coord[0]) * 1e-7,
                    lat: f64::from(node.coord[1]) * 1e-7,
                },
            };
            process_node(&renderer, &element, &mut out);
        }
        let index = MemberIndex::new(&relations);
        // In parallel: the store orders the features by key and source, so the order elements
        // are rendered in does not matter.
        let ways: Vec<(&i64, &WayData)> = ways.iter().collect();
        ways.par_iter().for_each_init(
            || (store.writer(), MemberBuf::default()),
            |(out, unused), &(&id, way)| {
                let tags: Vec<(&str, &str)> = way
                    .tags
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let element = OsmElement {
                    id,
                    tags: &tags,
                    geometry: OsmGeometry::Way { refs: &way.refs },
                };
                process_way(&renderer, &element, &nodes, &index, &relations, out, unused);
            },
        );
        let writer = MemberWaysWriter::create(&tmp.join("osm"))?;
        let mut buf = MemberBuf::default();
        for (&id, refs) in &member_ways {
            buf.push(id, refs);
        }
        writer.append(&buf)?;
        let members = writer.finish()?;
        areas.par_iter().for_each_init(
            || store.writer(),
            |out, rel| process_relation(&renderer, rel, &members, &nodes, out),
        );
    }
    let mut rendered = Vec::new();
    for tile in store.tiles()? {
        rendered.extend(tile?.entries().map(|(k, s, d)| (k, s, d.to_vec())));
    }
    store.remove();
    let _ = std::fs::remove_dir_all(&tmp);
    // Elements of kinds that did not render (an untagged node) are fine; but make sure every
    // feature belongs to an affected element, or it would never be deleted again.
    debug_assert!(rendered.iter().all(|(_, s, _)| {
        let element = s >> 8;
        let id = (element >> 2) as i64;
        match element & 3 {
            0 => affected.nodes.contains(&id),
            1 => affected.ways.contains(&id),
            _ => affected.relations.contains(&id),
        }
    }));
    Ok(rendered)
}

/// Calls `f` for each of `ids` (sorted, so that neighbouring lookups share blocks of the state
/// and hit its cache), in parallel chunks; returns the results in the order of `ids`.
fn lookup_sorted<T: Sync, R: Send>(
    ids: &[T],
    f: impl Fn(&T) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    let chunks: Vec<Vec<R>> = ids
        .par_chunks(1024)
        .map(|chunk| chunk.iter().map(&f).collect())
        .collect::<Result<_>>()?;
    Ok(chunks.into_iter().flatten().collect())
}

fn store_features(state: &State, rendered: &[Entry], dirty: &mut BTreeSet<u64>) -> Result<()> {
    let mut batch = state.batch();
    for (key, source, data) in rendered {
        batch.put_feature(*key, *source, data);
        dirty.insert(rustile_sort::key_tile_id(*key));
    }
    batch.commit()
}

/// Encodes the dirty tiles from the stored features: tile id → tile, or `None` when the tile is
/// now empty.
fn encode_dirty(
    profile: &impl Profile,
    state: &State,
    meta: &Meta,
    dirty: &BTreeSet<u64>,
) -> Result<Encoded> {
    let coverage = Coverage::for_build(meta.bounds, meta.natural_earth);
    let encoder = TileEncoder::new(profile.layers(), parse_format(&meta.format)?, EXTENT)
        .with_shared_dict(meta.mlt_shared_dict);
    let dirty: Vec<u64> = dirty.iter().copied().collect();
    dirty
        .par_iter()
        .map(|&tile_id| {
            let mut features = state.tile_features(tile_id)?;
            features.sort_unstable_by_key(|f| (f.0, f.1));
            let tile = Tile::from_entries(
                tile_id,
                features.iter().map(|(k, s, d)| (*k, *s, d.as_slice())),
            );
            let encoded = encode_tile(profile, meta.max_zoom, &coverage, &encoder, &tile)?;
            Ok((tile_id, encoded))
        })
        .collect()
}

/// Writes a new archive with the `changed` tiles and every other tile of the old one, then
/// replaces the old one (the sink writes `<path>.part` and renames it when complete). Returns
/// the number of tiles written.
fn rewrite_archive(
    profile: &impl Profile,
    meta: &Meta,
    path: &Path,
    changed: &Encoded,
) -> Result<usize> {
    let format = parse_format(&meta.format)?;
    let old = PmTilesReader::new_with_path(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let mut sink = PmTilesSink::create(
        path,
        &archive_info(
            profile,
            format,
            meta.min_zoom,
            meta.max_zoom,
            meta.bounds,
            meta.natural_earth,
        ),
    )?;
    let mut written = 0usize;
    let mut pending = changed.iter().peekable();
    let mut write_changed = |sink: &mut PmTilesSink, upto: Option<u64>| -> Result<()> {
        while let Some(&(&id, tile)) = pending.peek() {
            if upto.is_some_and(|u| id > u) {
                break;
            }
            if let Some((coord, data)) = tile {
                sink.add(*coord, data)?;
                written += 1;
            }
            pending.next();
        }
        Ok(())
    };
    // Tile data is read straight from the old file (entries come in tile id order, so mostly
    // sequentially) rather than through the reader's per-tile directory lookups.
    let file = std::fs::File::open(path)?;
    let data_offset = old.get_header().data_offset();
    let gzip = matches!(
        old.get_header().tile_compression,
        pmtiles::Compression::Gzip
    );
    let mut raw = Vec::new();
    let mut data = Vec::new();
    let mut copied = 0usize;
    for entry in old.entries() {
        let entry = entry?;
        let mut loaded = false;
        for id in entry.iter_coords() {
            let tile_id = id.value();
            // Changed tiles up to this one go first; this one is replaced when it changed.
            write_changed(&mut sink, Some(tile_id))?;
            if changed.contains_key(&tile_id) {
                continue;
            }
            if !loaded {
                raw.resize(entry.length() as usize, 0);
                std::os::unix::fs::FileExt::read_exact_at(
                    &file,
                    &mut raw,
                    data_offset + entry.offset(),
                )
                .with_context(|| format!("reading tile {tile_id}"))?;
                if gzip {
                    data.clear();
                    std::io::Read::read_to_end(
                        &mut flate2::read::GzDecoder::new(&raw[..]),
                        &mut data,
                    )
                    .with_context(|| format!("decompressing tile {tile_id}"))?;
                } else {
                    std::mem::swap(&mut raw, &mut data);
                }
                loaded = true;
            }
            let coord = pmtiles::TileCoord::from(id);
            sink.add(TileCoord::new(coord.z(), coord.x(), coord.y()), &data)?;
            copied += 1;
        }
    }
    write_changed(&mut sink, None)?;
    drop(write_changed);
    sink.finish()?;
    Ok(written + copied)
}

/// Downloads the replication diffs after the state's sequence, at most `max`. Returns the files
/// and the sequence of the last one.
fn download_diffs(state: &State, meta: &Meta, max: usize) -> Result<(Vec<PathBuf>, i64)> {
    if meta.replication_url.is_empty() {
        bail!("the build input has no replication URL in its header; pass change files with --osc");
    }
    let latest = fetch(&format!("{}/state.txt", meta.replication_url))?;
    let latest = String::from_utf8(latest)?;
    let latest: i64 = latest
        .lines()
        .find_map(|l| l.strip_prefix("sequenceNumber="))
        .context("no sequenceNumber in state.txt")?
        .trim()
        .parse()?;
    let dir = state.dir.join("changes");
    std::fs::create_dir_all(&dir)?;
    let mut files = Vec::new();
    let mut sequence = meta.sequence;
    while sequence < latest && files.len() < max {
        sequence += 1;
        let path = dir.join(format!("{sequence}.osc.gz"));
        if !path.exists() {
            let url = format!(
                "{}/{}.osc.gz",
                meta.replication_url,
                sequence_path(sequence)
            );
            let data = fetch(&url)?;
            let mut part = path.clone().into_os_string();
            part.push(".part");
            std::fs::write(&part, data)?;
            std::fs::rename(&part, &path)?;
        }
        files.push(path);
    }
    info!(
        from = meta.sequence,
        to = sequence,
        latest,
        "replication diffs"
    );
    Ok((files, sequence))
}

/// `000/004/321` for sequence 4321.
fn sequence_path(sequence: i64) -> String {
    format!(
        "{:03}/{:03}/{:03}",
        sequence / 1_000_000,
        sequence / 1000 % 1000,
        sequence % 1000
    )
}

/// Downloads `url`, retrying transient failures (connection errors, 5xx) up to three times.
fn fetch(url: &str) -> Result<Vec<u8>> {
    // ureq uses rustls without a default crypto provider; this installs ring's once.
    #[expect(
        deprecated,
        reason = "ring lacks post-quantum key exchange; aws-lc-rs has it but needs CMake and \
                  is harder to build statically, and public OSM diffs need no such protection"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let _ = provider.install_default();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(concat!("rustile/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(std::time::Duration::from_secs(600)))
        .build()
        .into();
    let mut attempt = 0;
    loop {
        let result = agent.get(url).call().and_then(|response| {
            let mut data = Vec::new();
            // No size limit: a day of planet changes is well over ureq's 10 MB default.
            std::io::Read::read_to_end(&mut response.into_body().into_reader(), &mut data)
                .map_err(ureq::Error::Io)?;
            Ok(data)
        });
        match result {
            Ok(data) => return Ok(data),
            Err(ureq::Error::StatusCode(status)) if status < 500 => {
                bail!("downloading {url}: HTTP {status}")
            }
            Err(e) if attempt < 3 => {
                attempt += 1;
                tracing::warn!(url, error = %e, attempt, "download failed, retrying");
                std::thread::sleep(std::time::Duration::from_secs(1 << attempt));
            }
            Err(e) => return Err(e).with_context(|| format!("downloading {url}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the network: `cargo test -- --ignored`.
    #[test]
    #[ignore = "downloads from download.geofabrik.de"]
    fn downloads_a_replication_diff() {
        let base = "https://download.geofabrik.de/europe/monaco-updates";
        let state = String::from_utf8(fetch(&format!("{base}/state.txt")).unwrap()).unwrap();
        let sequence: i64 = state
            .lines()
            .find_map(|l| l.strip_prefix("sequenceNumber="))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let diff = fetch(&format!("{base}/{}.osc.gz", sequence_path(sequence))).unwrap();
        assert_eq!(&diff[..2], &[0x1f, 0x8b], "a gzip file");
        let missing = fetch(&format!("{base}/999/999/999.osc.gz")).unwrap_err();
        assert!(missing.to_string().contains("HTTP 404"), "{missing}");
    }

    /// Builds Monaco with `--persist` twice (when `mise run data:monaco` was run), and applies the
    /// same changes to both: once in one go, once stopped after the first commit and finished by
    /// the next update. Both archives must be the same, and every step must have changed tiles.
    #[test]
    fn interrupted_update_is_finished_by_the_next() {
        use crate::pipeline::{BuildConfig, build};
        let osm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/in/monaco.osm.pbf");
        if !osm.exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rustile-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let profile = Shortbread::default();
        let mut archives = Vec::new();
        for name in ["whole", "interrupted"] {
            let output = dir.join(format!("{name}.pmtiles"));
            let state_dir = dir.join(format!("{name}-state"));
            let config = BuildConfig {
                osm: osm.clone(),
                persist: Some(state_dir.clone()),
                ..crate::pipeline::tests::test_config(output.clone())
            };
            build(&profile, &config).unwrap();
            let before = std::fs::read(&output).unwrap();
            let state = State::open(&state_dir).unwrap();
            let osc = dir.join("change.osc");
            if name == "whole" {
                std::fs::write(&osc, change_file(&state)).unwrap();
            }
            let update = UpdateConfig {
                state: state_dir.clone(),
                archive: output.clone(),
                osc: vec![osc.clone()],
                max_diffs: 1,
                replication: None,
            };
            if name == "interrupted" {
                // The first commit of an update, then nothing.
                let changes = read_changes(&update.osc).unwrap();
                let affected = Affected::find(&state, &changes).unwrap();
                let pending = Pending {
                    files: update.osc.clone(),
                    sequence: state.meta().unwrap().sequence,
                    ..Pending::default()
                };
                apply(&profile, &state, &changes, &affected, pending).unwrap();
                assert!(state.pending().unwrap().is_some());
            }
            drop(state);
            // The archive passed to the next update has not changed yet.
            assert_eq!(std::fs::read(&output).unwrap(), before);
            // The interrupted run gets the same file again: the pending update is finished first,
            // then the file is applied a second time, which must change nothing.
            super::update(&update).unwrap();
            let state = State::open(&state_dir).unwrap();
            assert!(state.pending().unwrap().is_none());
            let after = std::fs::read(&output).unwrap();
            assert_ne!(after, before, "{name}: the changes changed no tile");
            archives.push(after);
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(archives[0] == archives[1], "the interrupted update differs");
    }

    /// Moves the first node of a few tagged ways and renames them, and deletes a few others
    /// (whose tiles then lose features without gaining any).
    fn change_file(state: &State) -> String {
        use std::fmt::Write;
        let ways = state.tagged_ways(3000);
        let mut osc = String::from("<osmChange version=\"0.6\"><delete>\n");
        for (id, _) in ways.iter().skip(5).step_by(3) {
            let _ = writeln!(osc, "<way id=\"{id}\" version=\"3\"/>");
        }
        osc += "</delete><modify>\n";
        for (id, way) in ways.into_iter().step_by(300) {
            let node = way.refs[0];
            let [lon, lat] = state.node(node).unwrap().unwrap();
            let _ = writeln!(
                osc,
                "<node id=\"{node}\" version=\"2\" lon=\"{}\" lat=\"{}\"/>",
                f64::from(lon + 3000) * 1e-7,
                f64::from(lat + 2000) * 1e-7
            );
            let _ = write!(osc, "<way id=\"{id}\" version=\"2\">");
            for r in &way.refs {
                let _ = write!(osc, "<nd ref=\"{r}\"/>");
            }
            for (k, v) in way.tags.iter().filter(|(k, _)| k != "name") {
                let _ = write!(osc, "<tag k=\"{k}\" v=\"{v}\"/>");
            }
            osc += "<tag k=\"name\" v=\"Renamed\"/></way>\n";
        }
        osc + "</modify></osmChange>\n"
    }

    #[test]
    fn sequence_paths() {
        assert_eq!(sequence_path(4321), "000/004/321");
        assert_eq!(sequence_path(6_123_456), "006/123/456");
    }
}
