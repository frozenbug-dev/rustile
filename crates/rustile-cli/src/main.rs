//! `rustile`: an MLT-first vector tile generator.

mod inspect;
mod pipeline;

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use rustile_mlt::{MltTarget, TileFormat};
use rustile_shortbread::Shortbread;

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
        /// Output archive (.pmtiles).
        #[arg(long, short)]
        output: PathBuf,
        /// Tile format.
        #[arg(long, value_enum, default_value_t = Format::Mlt)]
        format: Format,
        /// What the MLT encoding is tuned for (ignored for MVT).
        #[arg(long, value_enum, default_value_t = Target::Web)]
        mlt_target: Target,
        /// Allow MLT shared string dictionaries (smaller, but `MapLibre GL JS` 5.24 rejects them).
        #[arg(long)]
        mlt_shared_dict: bool,
        #[arg(long, default_value_t = 0)]
        min_zoom: u8,
        #[arg(long, default_value_t = 14)]
        max_zoom: u8,
    },
    /// Decode every tile of a .pmtiles archive (MLT or MVT) and print statistics.
    Inspect {
        /// Archive to inspect.
        path: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Mlt,
    Mvt,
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
        } => {
            let target = match mlt_target {
                Target::Web => MltTarget::Web,
                Target::Native => MltTarget::Native,
                Target::MinSize => MltTarget::MinSize,
                Target::Diffable => MltTarget::Diffable,
                Target::Fast => MltTarget::Fast,
            };
            let format = match format {
                Format::Mlt => TileFormat::Mlt(target),
                Format::Mvt => TileFormat::Mvt,
            };
            let config = pipeline::BuildConfig {
                osm,
                output,
                format,
                mlt_shared_dict,
                min_zoom,
                max_zoom,
            };
            pipeline::build(&Shortbread, &config)
        }
        Command::Inspect { path } => {
            let stats = inspect::inspect(&path)?;
            inspect::print(&path, &stats);
            Ok(())
        }
    }
}
