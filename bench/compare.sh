#!/usr/bin/env bash
# Builds an extract with rustile and Planetiler (Shortbread, ocean, MLT and MVT) in the same
# Docker VM, and prints wall time, peak RSS and archive size per run.
#
# Usage: bench/compare.sh <extract name in data/in> [runs]   e.g. bench/compare.sh romania 2
# Needs: data/in/<name>.osm.pbf and data/in/water-polygons-split-3857 (mise run data:water).
#
# The last run's archives are kept in data/bench/out/ (<tool>-<format>.pmtiles).
#
# Environment:
#   PLANETILER_IMAGE  Planetiler image (default ghcr.io/onthegomap/planetiler:latest)
#   RUSTILE_BIN       A Linux rustile binary to use instead of building one in Docker
#   RUSTILE_IMAGE     Image to run rustile in (default debian:bookworm-slim; it needs a glibc at
#                     least as new as the one the binary was built against)
set -euo pipefail
cd "$(dirname "$0")/.."

name=${1:?extract name}
runs=${2:-1}
planetiler=${PLANETILER_IMAGE:-ghcr.io/onthegomap/planetiler:latest}
work=data/bench
mkdir -p "$work"

# Planetiler's bundled Shortbread schema, from the image.
if [ ! -f "$work/shortbread.yml" ]; then
  docker run --rm --entrypoint sh "$planetiler" -c 'cat /app/libs/planetiler-custommap-*.jar' \
    > "$work/custommap.jar"
  unzip -p "$work/custommap.jar" samples/shortbread.yml > "$work/shortbread.yml"
  rm "$work/custommap.jar"
fi

# A Linux build of rustile: the given binary, or one built in Docker (cached in volumes).
if [ -n "${RUSTILE_BIN:-}" ]; then
  rustile_mount=(-v "$(cd "$(dirname "$RUSTILE_BIN")" && pwd):/rustile:ro")
  rustile=/rustile/$(basename "$RUSTILE_BIN")
else
  docker run --rm -v "$PWD:/src:ro" -v rustile-target:/target \
    -v rustile-cargo:/usr/local/cargo/registry -e CARGO_TARGET_DIR=/target -w /src \
    rust:1-bookworm cargo build --release -q -p rustile-cli
  rustile_mount=(-v rustile-target:/target:ro)
  rustile=/target/release/rustile
fi
rustile_image=${RUSTILE_IMAGE:-debian:bookworm-slim}

mkdir -p "$work/out"
mounts=(-v "$PWD/bench:/bench:ro" -v "$PWD/data/in:/in:ro" -v "$PWD/$work:/work:ro"
  -v "$PWD/$work/out:/out")
measure() { # label, then docker run args
  local label=$1; shift
  local line
  line=$(docker run --rm "${mounts[@]}" "$@" | tail -1)
  echo "$label $line"
}

{
  echo "# $name, $(date -u +%FT%TZ), docker: $(docker info --format '{{.NCPU}} cpus, {{.MemTotal}} bytes')"
  echo "# planetiler: $(docker image inspect "$planetiler" --format '{{index .Config.Labels "org.opencontainers.image.version"}} {{.Id}}' | cut -c1-40)"
  for _ in $(seq "$runs"); do
    for format in mlt mvt; do
      measure "rustile    $format" -e BENCH_OUTPUT=/tmp/out.pmtiles \
        -e BENCH_KEEP="/out/rustile-$format.pmtiles" "${rustile_mount[@]}" "$rustile_image" \
        /bench/measure.sh "$rustile" build --osm "/in/$name.osm.pbf" \
        -o /tmp/out.pmtiles --format "$format" \
        --water-polygons /in/water-polygons-split-3857 \
        --simplified-water-polygons /in/simplified-water-polygons-split-3857
      measure "planetiler $format" -e BENCH_OUTPUT=/tmp/out.pmtiles \
        -e BENCH_KEEP="/out/planetiler-$format.pmtiles" --entrypoint /bench/measure.sh \
        "$planetiler" java -cp @/app/jib-classpath-file com.onthegomap.planetiler.Main \
        generate-custom --schema=/work/shortbread.yml --osm_path="/in/$name.osm.pbf" \
        --ocean_path=/in/water-polygons-split-3857/water_polygons.shp \
        --output=/tmp/out.pmtiles --tmpdir=/tmp/pt --tile_format="$format" --force
    done
  done
} | tee "$work/$name-$(date -u +%Y%m%dT%H%M%SZ).txt"
