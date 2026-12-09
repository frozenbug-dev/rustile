//! `rustile inspect`: decodes every tile of an archive and prints statistics.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use pmtiles::{PmTilesReader, TileCoord, TileType};
use rustile_mlt::mlt_core::{self, Decoder, Parser};

#[derive(Default)]
struct ZoomStats {
    tiles: usize,
    bytes: usize,
    max_bytes: usize,
}

/// Decoded statistics of an archive.
#[derive(Default)]
pub(crate) struct Stats {
    zooms: BTreeMap<u8, ZoomStats>,
    /// Feature count per layer name.
    pub(crate) layers: BTreeMap<String, usize>,
}

pub(crate) fn inspect(path: &Path) -> Result<Stats> {
    let reader = PmTilesReader::new_with_path(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let tile_type = reader.get_header().tile_type;
    let mut stats = Stats::default();
    let mut decoder = Decoder::default();
    for entry in reader.entries() {
        let entry = entry?;
        for id in entry.iter_coords() {
            let coord = TileCoord::from(id);
            let data = reader
                .get_tile_decompressed(id)?
                .with_context(|| format!("missing tile {coord:?}"))?;
            let zoom = stats.zooms.entry(coord.z()).or_default();
            zoom.tiles += 1;
            zoom.bytes += data.len();
            zoom.max_bytes = zoom.max_bytes.max(data.len());

            let layers = match tile_type {
                TileType::Mlt => Parser::default()
                    .parse_layers(&data)?
                    .into_iter()
                    .map(|layer| layer.into_tile(&mut decoder))
                    .filter_map(Result::transpose)
                    .collect::<Result<Vec<_>, _>>(),
                TileType::Mvt => mlt_core::mvt::mvt_to_tile_layers(&data),
                other => bail!("unsupported tile type {other:?}"),
            }
            .with_context(|| format!("decoding tile {}/{}/{}", coord.z(), coord.x(), coord.y()))?;
            for layer in layers {
                *stats.layers.entry(layer.name().to_owned()).or_default() += layer.feature_count();
            }
        }
    }
    Ok(stats)
}

pub(crate) fn print(path: &Path, stats: &Stats) {
    use std::fmt::Write;

    let mut out = format!("{}\n\n zoom  tiles   total KiB   max KiB\n", path.display());
    for (z, s) in &stats.zooms {
        let _ = writeln!(
            out,
            "{z:>5} {:>6} {:>11.1} {:>9.1}",
            s.tiles,
            s.bytes as f64 / 1024.0,
            s.max_bytes as f64 / 1024.0
        );
    }
    out += "\n layer               features\n";
    for (name, count) in &stats.layers {
        let _ = writeln!(out, " {name:<18} {count:>9}");
    }
    // Stdout is the command's output.
    #[expect(clippy::print_stdout)]
    {
        print!("{out}");
    }
}
