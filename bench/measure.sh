#!/bin/sh
# Runs a command (inside a Linux container) and prints one summary line:
#   exit=<code> wall_s=<seconds> peak_rss_mib=<VmHWM> cgroup_peak_mib=<memory.peak> size_mib=<...>
# The command's own output goes to /tmp/bench.log. Set BENCH_OUTPUT to the file whose size to
# report, and BENCH_KEEP to a path to copy it to after the measurement (not timed).
start=$(date +%s%N)
"$@" > /tmp/bench.log 2>&1 &
pid=$!
peak=0
while kill -0 "$pid" 2>/dev/null; do
  hwm=$(awk '/VmHWM/ {print $2}' "/proc/$pid/status" 2>/dev/null)
  [ -n "$hwm" ] && [ "$hwm" -gt "$peak" ] && peak=$hwm
  sleep 0.1
done
wait "$pid"
code=$?
end=$(date +%s%N)
cgroup=$(cat /sys/fs/cgroup/memory.peak 2>/dev/null || echo 0)
size=$(stat -c %s "${BENCH_OUTPUT:-/nonexistent}" 2>/dev/null || echo 0)
if [ -n "${BENCH_KEEP:-}" ] && [ "$code" = 0 ]; then
  cp "$BENCH_OUTPUT" "$BENCH_KEEP"
fi
[ "$code" = 0 ] || tail -20 /tmp/bench.log >&2
ms=$(( (end - start) / 1000000 ))
printf 'exit=%s wall_s=%d.%01d peak_rss_mib=%d cgroup_peak_mib=%d size_mib=%d\n' \
  "$code" $((ms / 1000)) $((ms % 1000 / 100)) $((peak / 1024)) $((cgroup / 1048576)) $((size / 1048576))
