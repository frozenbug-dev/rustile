#!/usr/bin/env bash
# Screenshots of an archive served by `mise run serve` (Martin on :3000, the viewer on :8080).
# Usage: bench/screenshots/shoot.sh <source> <out dir> <views.json>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
source=$1
out=$(mkdir -p "$2" && cd "$2" && pwd)
views=$(cd "$(dirname "$3")" && pwd)/$(basename "$3")
docker run --rm --network host --user "$(id -u):$(id -g)" -e HOME=/tmp \
  -v "$here:/work:ro" -v "$out:/out" -v "$views:/views.json:ro" \
  mcr.microsoft.com/playwright:v1.55.0-noble \
  bash -c 'cp /work/shoot.mjs /tmp/ && cd /tmp && npm i --silent --no-save playwright@1.55.0 >/dev/null && node shoot.mjs http://localhost:8080 "$0" /out /views.json' "$source"
