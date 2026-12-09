//! `rustile inspect`: decodes every tile of an archive and prints statistics.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::GzEncoder;
use pmtiles::{PmTilesReader, TileCoord, TileType};
use rustile_mlt::mlt_core::{self, Decoder, Parser, TileLayer, geo_types};

#[derive(Default)]
struct ZoomStats {
    tiles: usize,
    bytes: usize,
    gzip_bytes: usize,
    max_bytes: usize,
}

/// Decoded statistics of an archive.
/// `(bytes, z, x, y, (layer, features, vertices) per layer)`.
type LargeTile = (usize, u8, u32, u32, Vec<(String, usize, usize)>);

#[derive(Default)]
pub(crate) struct Stats {
    zooms: BTreeMap<u8, ZoomStats>,
    /// Feature count per layer name.
    pub(crate) layers: BTreeMap<String, usize>,
    /// Encoded bytes per layer name (MLT only: MVT layers are not split out).
    layer_bytes: BTreeMap<String, usize>,
    /// The largest tiles.
    largest: Vec<LargeTile>,
}

/// Decoder memory budget per tile (the default is 64 MiB).
const MAX_DECODED_BYTES: u32 = 1 << 30;
const LARGEST: usize = 5;

/// Decodes every tile of an archive (MLT or MVT) and calls `f` with its coordinates, raw
/// (decompressed) bytes, the archive's tile type and the decoded layers.
pub(crate) fn for_each_tile(
    path: &Path,
    mut f: impl FnMut(TileCoord, &[u8], TileType, &[TileLayer]) -> Result<()>,
) -> Result<()> {
    let reader = PmTilesReader::new_with_path(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let tile_type = reader.get_header().tile_type;
    for entry in reader.entries() {
        let entry = entry?;
        for id in entry.iter_coords() {
            let coord = TileCoord::from(id);
            let data = reader
                .get_tile_decompressed(id)?
                .with_context(|| format!("missing tile {coord:?}"))?;
            let layers = match tile_type {
                TileType::Mlt => Parser::with_max_size(MAX_DECODED_BYTES)
                    .parse_layers(&data)?
                    .into_iter()
                    .map(|layer| layer.into_tile(&mut Decoder::with_max_size(MAX_DECODED_BYTES)))
                    .filter_map(Result::transpose)
                    .collect::<Result<Vec<_>, _>>(),
                TileType::Mvt => mlt_core::mvt::mvt_to_tile_layers(&data),
                other => bail!("unsupported tile type {other:?}"),
            }
            .with_context(|| format!("decoding tile {}/{}/{}", coord.z(), coord.x(), coord.y()))?;
            f(coord, &data, tile_type, &layers)?;
        }
    }
    Ok(())
}

pub(crate) fn inspect(path: &Path) -> Result<Stats> {
    let mut stats = Stats::default();
    for_each_tile(path, |coord, data, tile_type, layers| {
        let zoom = stats.zooms.entry(coord.z()).or_default();
        zoom.tiles += 1;
        zoom.bytes += data.len();
        zoom.gzip_bytes += gzip_len(data);
        zoom.max_bytes = zoom.max_bytes.max(data.len());
        for layer in layers {
            *stats.layers.entry(layer.name().to_owned()).or_default() += layer.feature_count();
        }
        if tile_type == TileType::Mlt {
            for (layer, bytes) in layers.iter().zip(mlt_layer_sizes(data)) {
                *stats
                    .layer_bytes
                    .entry(layer.name().to_owned())
                    .or_default() += bytes;
            }
        }
        if stats.largest.len() < LARGEST || data.len() > stats.largest[LARGEST - 1].0 {
            let per_layer = layers
                .iter()
                .map(|l| {
                    let vertices = l.features().iter().map(|f| vertices(f.geometry())).sum();
                    (l.name().to_owned(), l.feature_count(), vertices)
                })
                .collect();
            stats
                .largest
                .push((data.len(), coord.z(), coord.x(), coord.y(), per_layer));
            stats.largest.sort_by_key(|t| std::cmp::Reverse(t.0));
            stats.largest.truncate(LARGEST);
        }
        Ok(())
    })?;
    Ok(stats)
}

/// Bytes of each layer in an MLT tile: a varint size, then that many bytes (tag and body).
fn mlt_layer_sizes(mut data: &[u8]) -> Vec<usize> {
    let mut sizes = Vec::new();
    while !data.is_empty() {
        let (mut size, mut shift, mut header) = (0usize, 0, 0);
        for &byte in data {
            size |= usize::from(byte & 0x7f) << shift;
            shift += 7;
            header += 1;
            if byte & 0x80 == 0 {
                break;
            }
        }
        let len = (header + size).min(data.len());
        sizes.push(len);
        data = &data[len..];
    }
    sizes
}

/// Gzipped size at the default level, as an HTTP server would send the tile.
fn gzip_len(data: &[u8]) -> usize {
    let mut gz = GzEncoder::new(Vec::with_capacity(data.len() / 2), Compression::default());
    gz.write_all(data).expect("writing to a Vec");
    gz.finish().expect("writing to a Vec").len()
}

pub(crate) fn vertices(geometry: &geo_types::Geometry<i32>) -> usize {
    use geo_types::Geometry as G;
    let polygon = |p: &geo_types::Polygon<i32>| {
        p.exterior().0.len() + p.interiors().iter().map(|r| r.0.len()).sum::<usize>()
    };
    match geometry {
        G::Point(_) => 1,
        G::MultiPoint(p) => p.0.len(),
        G::LineString(l) => l.0.len(),
        G::MultiLineString(l) => l.0.iter().map(|l| l.0.len()).sum(),
        G::Polygon(p) => polygon(p),
        G::MultiPolygon(p) => p.0.iter().map(polygon).sum(),
        _ => 0,
    }
}

pub(crate) fn print(path: &Path, stats: &Stats) {
    use std::fmt::Write;

    let mut out = format!(
        "{}\n\n zoom  tiles   total KiB    gzip KiB   max KiB\n",
        path.display()
    );
    let (mut bytes, mut gzip) = (0, 0);
    for (z, s) in &stats.zooms {
        let _ = writeln!(
            out,
            "{z:>5} {:>6} {:>11.1} {:>11.1} {:>9.1}",
            s.tiles,
            s.bytes as f64 / 1024.0,
            s.gzip_bytes as f64 / 1024.0,
            s.max_bytes as f64 / 1024.0
        );
        bytes += s.bytes;
        gzip += s.gzip_bytes;
    }
    let _ = writeln!(
        out,
        "  all        {:>11.1} {:>11.1}",
        bytes as f64 / 1024.0,
        gzip as f64 / 1024.0
    );
    out += "\n layer                   features         KiB\n";
    for (name, count) in &stats.layers {
        let kib = stats
            .layer_bytes
            .get(name)
            .map_or_else(String::new, |b| format!("{:.1}", *b as f64 / 1024.0));
        let _ = writeln!(out, " {name:<22} {count:>9} {kib:>11}");
    }
    out += "\n largest tiles (top layers by vertices: features f / vertices v)\n";
    for (bytes, z, x, y, layers) in &stats.largest {
        let mut layers = layers.clone();
        layers.sort_by_key(|l| std::cmp::Reverse(l.2));
        let top: Vec<String> = layers
            .iter()
            .take(4)
            .map(|(n, f, v)| format!("{n}={f}f/{v}v"))
            .collect();
        let _ = writeln!(
            out,
            " {z}/{x}/{y} {:.1} KiB  {}",
            *bytes as f64 / 1024.0,
            top.join(" ")
        );
    }
    // Stdout is the command's output.
    #[expect(clippy::print_stdout)]
    {
        print!("{out}");
    }
}
