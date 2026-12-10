#!/usr/bin/env bash
# Turns a bench/compare.sh result file into a Markdown report: every run, then rustile against
# Planetiler per format, from each tool's fastest run.
#
# Usage: bench/summary.sh data/bench/<name>-<time>.txt
set -euo pipefail
file=${1:?result file}

awk '
  /^# / { sub(/^# /, ""); header[++h] = $0; next }
  {
    tool = $1; format = $2
    for (i = 3; i <= NF; i++) { split($i, kv, "="); v[kv[1]] = kv[2] }
    rows[++n] = sprintf("| %s | %s | %s | %.1f s | %d MiB | %d MiB | %d MiB |", tool, format, v["exit"], v["wall_s"], v["peak_rss_mib"], v["cgroup_peak_mib"], v["size_mib"])
    if (v["exit"] != 0) failed = 1
    key = tool SUBSEP format
    if (!(key in wall) || v["wall_s"] < wall[key]) {
      wall[key] = v["wall_s"]; rss[key] = v["peak_rss_mib"]; size[key] = v["size_mib"]
    }
    formats[format] = 1
  }
  function ratio(a, b) { return b > 0 ? sprintf("%.2f×", a / b) : "–" }
  END {
    print "### rustile vs Planetiler"
    print ""
    for (i = 1; i <= h; i++) print "- " header[i]
    print ""
    print "| format | rustile time | Planetiler time | speed-up | rustile RSS | Planetiler RSS | RSS ratio | rustile archive | Planetiler archive |"
    print "|---|---|---|---|---|---|---|---|---|"
    split("mlt mvt", order, " ")
    for (o = 1; o <= 2; o++) {
      f = order[o]
      if (!(f in formats)) continue
      r = "rustile" SUBSEP f; p = "planetiler" SUBSEP f
      printf "| %s | %.1f s | %.1f s | %s | %d MiB | %d MiB | %s | %d MiB | %d MiB |\n", f, wall[r], wall[p], ratio(wall[p], wall[r]), rss[r], rss[p], ratio(rss[r], rss[p]), size[r], size[p]
    }
    print ""
    print "Times and RSS are each tool'\''s fastest run. Speed-up is Planetiler time / rustile time; RSS ratio is rustile / Planetiler. Archive sizes are not comparable for MLT: rustile stores MLT uncompressed, Planetiler gzips it."
    print ""
    print "<details><summary>All runs</summary>"
    print ""
    print "| tool | format | exit | wall time | peak RSS | cgroup peak | archive |"
    print "|---|---|---|---|---|---|---|"
    for (i = 1; i <= n; i++) print rows[i]
    print ""
    print "</details>"
    if (failed) { print ""; print "**A run failed** (exit code above)." }
  }
' "$file"
