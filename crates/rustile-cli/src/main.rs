//! `rustile`: an MLT-first vector tile generator.

mod diff;
mod indoor;
mod inspect;
mod land_cover;
mod merge;
mod osm_source;
mod pipeline;
mod progress;
mod streets;

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Context;
use clap::{Args, Parser, Subcommand, ValueEnum};
use pipeline::Layers;
use rustile_mlt::{MltTarget, TileFormat};
use rustile_shortbread::{Importance, Shortbread};
use rustile_sort::Backend;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build a tile archive from an OSM PBF extract, using the Shortbread profile.
    Build(Box<BuildArgs>),
    /// Decode every tile of a .pmtiles or .mbtiles archive (MLT or MVT) and print statistics.
    Inspect {
        /// Archive to inspect.
        path: PathBuf,
    },
    /// Compare two archives (.pmtiles or .mbtiles, in any mix) layer by layer: zoom ranges,
    /// feature counts, geometry types, columns and their values. Build with `--no-merge` when
    /// the reference does not merge.
    Diff {
        /// Archive to check.
        a: PathBuf,
        /// Reference archive.
        b: PathBuf,
        /// Zoom at which values and geometry types are counted.
        #[arg(long, default_value_t = 14)]
        zoom: u8,
    },
}

/// The options of `rustile build`; boxed in [`Command`], since they dwarf the other commands'.
#[derive(Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent command line switches"
)]
#[command(group = clap::ArgGroup::new("standalone").conflicts_with_all([
    "streets", "indoor", "water_polygons", "simplified_water_polygons",
    "natural_earth", "land_cover", "timezones", "importance",
]))]
struct BuildArgs {
    /// Input OSM PBF file.
    #[arg(long)]
    osm: PathBuf,
    /// Output archive: .pmtiles (one static file) or .mbtiles (SQLite).
    #[arg(long, short)]
    output: PathBuf,
    /// Tile format.
    #[arg(long, value_enum, default_value_t = Format::Mlt)]
    format: Format,
    /// What the MLT encoding is tuned for (ignored for MVT).
    #[arg(long, value_enum, default_value_t = Target::Web)]
    mlt_target: Target,
    /// Allow MLT shared string dictionaries (needs `MapLibre GL JS` 6; no smaller on Shortbread).
    #[arg(long)]
    mlt_shared_dict: bool,
    /// Lowest zoom (0 by default, 15 for standalone layers).
    #[arg(long)]
    min_zoom: Option<u8>,
    /// Highest zoom (14 by default, 15 for street or indoor builds).
    #[arg(long)]
    max_zoom: Option<u8>,
    /// Add detailed street polygons, paths and lane markings at zoom 15.
    #[arg(long)]
    streets: bool,
    /// Add the interiors of buildings at zoom 15, one feature per floor: rooms, walls, indoor
    /// paths, doors and shops.
    #[arg(long)]
    indoor: bool,
    /// Write only the eleven detailed street layers at zoom 15.
    #[arg(long, group = "standalone")]
    streets_only: bool,
    /// Write only the five indoor layers at zoom 15.
    #[arg(long, group = "standalone")]
    indoor_only: bool,
    /// osmdata `water-polygons-split-3857` (directory or .shp): the ocean at z10+.
    #[arg(long)]
    water_polygons: Option<PathBuf>,
    /// osmdata `simplified-water-polygons-split-3857`: the ocean at z0-9.
    #[arg(long)]
    simplified_water_polygons: Option<PathBuf>,
    /// Map bounds `min_lon,min_lat,max_lon,max_lat` (default: the bbox in the OSM file header, else
    /// the bounding box of the nodes).
    /// Shape sources such as the ocean are clipped to it.
    #[arg(long, value_parser = parse_bounds)]
    bounds: Option<[f64; 4]>,
    /// Directory for temporary data: the build works in `rustile-<output name>` inside it
    /// (default: `<output>.tmp`), which is deleted after a successful build. Rendered
    /// features are checkpointed there; rerunning a failed build with the same inputs resumes
    /// from them.
    #[arg(long)]
    tmp_dir: Option<PathBuf>,
    /// How rendered features are sorted on disk.
    #[arg(long, value_enum, default_value_t = Store::Spill)]
    store: Store,
    /// Memory for sorting, in MiB (`spill` store). Peak use is about twice this. Default: the
    /// size of the OSM input, between 256 MiB and an eighth of the physical memory (at most
    /// 3 GiB).
    #[arg(long)]
    sort_budget: Option<usize>,
    /// Seconds between progress logs of the long phases (0: none).
    #[arg(long, default_value_t = 10)]
    progress: u64,
    /// Node store layout. `auto` picks `packed` for inputs above 10 GB, else `sorted`.
    #[arg(long, value_enum, default_value_t = Nodes::Auto)]
    nodes: Nodes,
    /// Directory of Natural Earth shapefiles (`mise run data:natural-earth`): the whole world's
    /// ocean, lakes, country borders and labels at z0-5.
    #[arg(long)]
    natural_earth: Option<PathBuf>,
    /// `VersaTiles` land cover archive (`mise run data:land-cover`), as .pmtiles or .mbtiles:
    /// the `land_cover` layer, for the whole world at z0-5 and within the bounds at z6-10.
    #[arg(long)]
    land_cover: Option<PathBuf>,
    /// timezone-boundary-builder time zone polygons (`mise run data:timezones`; directory or
    /// .shp): the `timezones` layer, one polygon per IANA zone with its `tzid`, at every zoom.
    #[arg(long)]
    timezones: Option<PathBuf>,
    /// Nominatim's Wikipedia importance file (`mise run data:importance`), gzipped or not: ranks
    /// POIs and places that have a `wikidata` tag, and shows well-known POIs from z10-13.
    #[arg(long)]
    importance: Option<PathBuf>,
    /// Do not merge features (for comparing feature counts with tools that do not merge).
    #[arg(long)]
    no_merge: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Mlt,
    Mvt,
}

#[derive(Clone, Copy, ValueEnum)]
enum Nodes {
    Auto,
    /// Sorted arrays on the heap (16 bytes per node): extracts.
    Sorted,
    /// A memory-mapped array indexed by node id (8 bytes per possible id, a sparse file of
    /// about 110 GB). Kept for comparison; `packed` is smaller and faster.
    Dense,
    /// Delta-coded groups of 64 ids in a memory-mapped file written once (about 5 bytes per
    /// node): large extracts and the planet.
    Packed,
}

#[derive(Clone, Copy, ValueEnum)]
enum Store {
    /// External merge sort: sorted runs on disk, merged when reading.
    Spill,
    /// A temporary fjall LSM tree.
    Fjall,
}

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    /// `MapLibre` GL JS.
    Web,
    /// `MapLibre` Native (tessellated polygons).
    Native,
    /// Fewest bytes.
    MinSize,
    /// Small binary diffs between builds.
    Diffable,
    /// Quickest encoding.
    Fast,
}

/// mimalloc copes better than the system allocators with many threads allocating and freeing
/// small geometry buffers.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The default sort budget in bytes for an OSM input of `input` bytes on a machine with `memory`
/// bytes: the input's size, between 256 MiB and an eighth of the memory (3 GiB at most: spill
/// chunks stay below 4 GiB).
///
/// The rendered features take about 2.5 times the input's size, so small inputs spill a few runs
/// instead of holding everything in memory. On Romania that saves about 0.5 GiB for 0.2 s more.
fn default_sort_budget(input: u64, memory: Option<usize>) -> usize {
    const MIN: usize = 256 << 20;
    let most = memory.map_or(MIN, |m| m / 8).clamp(MIN, 3 << 30);
    usize::try_from(input).unwrap_or(most).clamp(MIN, most)
}

#[cfg(unix)]
fn physical_memory() -> Option<usize> {
    // SAFETY: sysconf only reads system configuration.
    let (pages, page_size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let (pages, page_size) = (
        usize::try_from(pages).ok()?,
        usize::try_from(page_size).ok()?,
    );
    pages.checked_mul(page_size)
}

#[cfg(not(unix))]
fn physical_memory() -> Option<usize> {
    None
}

fn parse_bounds(s: &str) -> Result<[f64; 4], String> {
    let v: Vec<f64> = s
        .split(',')
        .map(|p| p.trim().parse().map_err(|e| format!("{p:?}: {e}")))
        .collect::<Result<_, _>>()?;
    v.try_into()
        .map_err(|_| "expected min_lon,min_lat,max_lon,max_lat".to_owned())
}

fn tile_format(format: Format, target: Target) -> TileFormat {
    match format {
        Format::Mlt => TileFormat::Mlt(match target {
            Target::Web => MltTarget::Web,
            Target::Native => MltTarget::Native,
            Target::MinSize => MltTarget::MinSize,
            Target::Diffable => MltTarget::Diffable,
            Target::Fast => MltTarget::Fast,
        }),
        Format::Mvt => TileFormat::Mvt,
    }
}

fn read_importance(path: &Path) -> anyhow::Result<Importance> {
    let t = Instant::now();
    let entries = rustile_sources::read_importance(path)
        .with_context(|| format!("reading the importance file {}", path.display()))?;
    let importance = Importance::new(entries);
    tracing::info!(items = importance.len(), elapsed = ?t.elapsed(), "importance");
    Ok(importance)
}

fn build(args: BuildArgs) -> anyhow::Result<()> {
    let BuildArgs {
        osm,
        output,
        format,
        mlt_target,
        mlt_shared_dict,
        min_zoom,
        max_zoom,
        streets,
        indoor,
        streets_only,
        indoor_only,
        water_polygons,
        simplified_water_polygons,
        bounds,
        tmp_dir,
        store,
        sort_budget,
        progress,
        nodes,
        natural_earth,
        land_cover,
        timezones,
        importance,
        no_merge,
    } = args;
    let layers = if streets_only {
        Layers::StreetsOnly
    } else if indoor_only {
        Layers::IndoorOnly
    } else {
        Layers::Basemap { streets, indoor }
    };
    let default_max_zoom = if layers.streets() {
        streets::ZOOM
    } else if layers.indoor() {
        rustile_shortbread::INDOOR_ZOOM
    } else {
        14
    };
    progress::set_interval(progress);
    let sort_budget = sort_budget.map_or_else(
        || {
            // A missing input is reported by the build itself.
            let input = std::fs::metadata(&osm).map_or(0, |m| m.len());
            let budget = default_sort_budget(input, physical_memory());
            tracing::info!(mib = budget >> 20, "sort budget");
            budget
        },
        |mib| mib << 20,
    );
    let config = pipeline::BuildConfig {
        osm,
        output,
        format: tile_format(format, mlt_target),
        mlt_shared_dict,
        layers,
        min_zoom: min_zoom.unwrap_or(if layers.standalone() {
            default_max_zoom
        } else {
            0
        }),
        max_zoom: max_zoom.unwrap_or(default_max_zoom),
        water_polygons,
        simplified_water_polygons,
        bounds,
        tmp_dir,
        store: match store {
            Store::Spill => Backend::Spill {
                budget: sort_budget,
            },
            Store::Fjall => Backend::Fjall,
        },
        nodes: match nodes {
            Nodes::Auto => None,
            Nodes::Sorted => Some(pipeline::NodeLayout::Sorted),
            Nodes::Dense => Some(pipeline::NodeLayout::Dense),
            Nodes::Packed => Some(pipeline::NodeLayout::Packed),
        },
        natural_earth,
        land_cover,
        timezones,
        importance,
    };
    let importance = config.importance.as_ref().map(|path| {
        // Reading takes a few seconds: report the other problems first.
        pipeline::validate(&config)?;
        read_importance(path)
    });
    let profile = Shortbread {
        natural_earth: config.natural_earth.is_some(),
        importance: importance.transpose()?,
        indoor: layers.indoor(),
        standalone: layers.standalone(),
    };
    if no_merge {
        pipeline::build(&pipeline::NoMerge(profile), &config)
    } else {
        pipeline::build(&profile, &config)
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match Cli::parse().command {
        Command::Build(args) => build(*args),
        Command::Diff { a, b, zoom } => {
            let report = diff::diff(&a, &b, zoom)?;
            // Stdout is the command's output.
            #[expect(clippy::print_stdout)]
            {
                print!("{report}");
            }
            Ok(())
        }
        Command::Inspect { path } => {
            let stats = inspect::inspect(&path)?;
            inspect::print(&path, &stats);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::default_sort_budget;

    #[test]
    fn standalone_flags_select_one_extension_without_basemap_inputs() {
        use clap::Parser;
        let parse = |extra: &[&str]| {
            super::Cli::try_parse_from(
                [
                    "rustile",
                    "build",
                    "--osm",
                    "map.osm.pbf",
                    "-o",
                    "map.pmtiles",
                ]
                .into_iter()
                .chain(extra.iter().copied()),
            )
        };
        assert!(parse(&["--streets", "--indoor"]).is_ok());
        for flag in ["--streets-only", "--indoor-only"] {
            assert!(parse(&[flag]).is_ok());
            for other in ["--streets", "--indoor", "--streets-only", "--indoor-only"] {
                assert!(parse(&[flag, other]).is_err());
            }
            assert!(parse(&[flag, "--land-cover", "cover.pmtiles"]).is_err());
        }
    }

    #[test]
    fn sort_budget_follows_input_within_memory() {
        const MIB: usize = 1 << 20;
        let budget = |input_mib: u64, memory_gib: usize| {
            default_sort_budget(input_mib << 20, Some(memory_gib << 30)) / MIB
        };
        assert_eq!(budget(1, 64), 256, "never below 256 MiB");
        assert_eq!(budget(320, 64), 320, "the input's size");
        assert_eq!(budget(4000, 16), 2048, "an eighth of the memory");
        assert_eq!(budget(96_000, 64), 3072, "never above 3 GiB");
        assert_eq!(budget(320, 1), 256, "little memory");
        assert_eq!(default_sort_budget(u64::MAX, None) / MIB, 256);
    }
}
