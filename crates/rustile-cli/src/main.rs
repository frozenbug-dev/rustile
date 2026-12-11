//! `rustile`: an MLT-first vector tile generator.

mod diff;
mod inspect;
mod merge;
mod osc;
mod osm_source;
mod pipeline;
mod progress;
mod state;
mod update;

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use rustile_mlt::{MltTarget, TileFormat};
use rustile_shortbread::Shortbread;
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
    Build {
        /// Input OSM PBF file.
        #[arg(long)]
        osm: PathBuf,
        /// Output archive: .pmtiles (one static file) or .mbtiles (SQLite, updated in place by
        /// `rustile update`).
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
        #[arg(long, default_value_t = 0)]
        min_zoom: u8,
        #[arg(long, default_value_t = 14)]
        max_zoom: u8,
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
        /// Memory for sorting, in MiB (`spill` store). Peak use is about twice this. Default: an
        /// eighth of the physical memory, between 256 MiB and 3 GiB.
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
        /// Keep the state for `rustile update` in this directory (needs the sorted or packed node
        /// store).
        #[arg(long)]
        persist: Option<PathBuf>,
        /// Do not merge features (for comparing feature counts with tools that do not merge).
        #[arg(long)]
        no_merge: bool,
    },
    /// Apply OSM changes to an archive built with `--persist`: only the changed elements are
    /// rendered again and only the tiles they touch are encoded again.
    Update {
        /// The `--persist` directory of the build.
        #[arg(long)]
        state: PathBuf,
        /// The archive the build wrote. A .mbtiles archive is updated in place; a .pmtiles one is
        /// rewritten.
        #[arg(long)]
        archive: PathBuf,
        /// Change files (.osc or .osc.gz) to apply, in order. Without any, the next diffs are
        /// downloaded from the replication server in the input file's header.
        #[arg(long)]
        osc: Vec<PathBuf>,
        /// Most replication diffs to apply in one run.
        #[arg(long, default_value_t = 30)]
        max_diffs: usize,
        /// Follow this replication server from now on, e.g.
        /// `https://planet.openstreetmap.org/replication/hour` for a planet file, whose header
        /// names none. Needs `--sequence`. Recorded in the state.
        #[arg(long, requires = "sequence", conflicts_with = "osc")]
        replication_url: Option<String>,
        /// With `--replication-url`: the last diff the build's data already contains (the one
        /// ending at or just before the file's timestamp). Older changes applied again are
        /// harmless, newer ones missed are not.
        #[arg(long, requires = "replication_url")]
        sequence: Option<i64>,
    },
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

/// An eighth of the physical memory, between 256 MiB and 3 GiB (spill chunks stay below 4 GiB).
fn default_sort_budget() -> usize {
    let budget = physical_memory().map_or(256 << 20, |m| m / 8);
    let budget = budget.clamp(256 << 20, 3 << 30);
    tracing::info!(mib = budget >> 20, "sort budget");
    budget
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

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match Cli::parse().command {
        Command::Build {
            osm,
            output,
            format,
            mlt_target,
            mlt_shared_dict,
            min_zoom,
            max_zoom,
            water_polygons,
            simplified_water_polygons,
            bounds,
            tmp_dir,
            store,
            sort_budget,
            progress,
            nodes,
            natural_earth,
            persist,
            no_merge,
        } => {
            progress::set_interval(progress);
            let config = pipeline::BuildConfig {
                osm,
                output,
                format: tile_format(format, mlt_target),
                mlt_shared_dict,
                min_zoom,
                max_zoom,
                water_polygons,
                simplified_water_polygons,
                bounds,
                tmp_dir,
                store: match store {
                    Store::Spill => Backend::Spill {
                        budget: sort_budget.map_or_else(default_sort_budget, |mib| mib << 20),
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
                persist,
                no_merge,
            };
            let profile = Shortbread {
                natural_earth: config.natural_earth.is_some(),
            };
            if no_merge {
                pipeline::build(&pipeline::NoMerge(profile), &config)
            } else {
                pipeline::build(&profile, &config)
            }
        }
        Command::Update {
            state,
            archive,
            osc,
            max_diffs,
            replication_url,
            sequence,
        } => update::update(&update::UpdateConfig {
            state,
            archive,
            osc,
            max_diffs,
            replication: replication_url.zip(sequence),
        }),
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
