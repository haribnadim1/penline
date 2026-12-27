#!/bin/bash
# Compares the app's numbers with Apple's own tools over the same ~12 seconds. Reads only; does not build.
# Usage: scripts/crosscheck.sh [path to the binary]
set -euo pipefail
export LC_ALL=C
root="$(cd "$(dirname "$0")/.." && pwd)"
bin="${1:-$root/target/release/mac-monitor}"
[ -x "$bin" ] || bin="$root/dist/Penline.app/Contents/MacOS/Penline"
[ -x "$bin" ] || { echo "No built app found. Run scripts/bundle.sh first." >&2; exit 1; }

tmp="$(mktemp -d)"
dump_pid="" top_pid=""
cleanup() {
  for p in $dump_pid $top_pid; do kill "$p" 2>/dev/null || true; done
  rm -rf "$tmp"
}
trap cleanup EXIT

window=12
"$bin" --dump "$window" >"$tmp/dump" & dump_pid=$!
/usr/bin/top -l 2 -s "$window" -stats pid,cpu,mem,command >"$tmp/top" & top_pid=$!
/bin/ps -axo pid=,time= >"$tmp/ps1"; t1="$(date +%s)"
sleep "$window"
/bin/ps -axo pid=,time= >"$tmp/ps2"; t2="$(date +%s)"
/usr/bin/vm_stat >"$tmp/vm"
/usr/sbin/sysctl vm.swapusage kern.memorystatus_vm_pressure_level hw.memsize >"$tmp/sysctl"
/usr/bin/pmset -g batt >"$tmp/batt"
/usr/bin/pmset -g ac >"$tmp/ac"

# Both should end by themselves within a few seconds; give up after 15.
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do
  kill -0 "$dump_pid" 2>/dev/null || kill -0 "$top_pid" 2>/dev/null || break
  sleep 1
done
if kill -0 "$dump_pid" 2>/dev/null || kill -0 "$top_pid" 2>/dev/null; then echo "Timed out." >&2; exit 1; fi
rc=0; wait "$dump_pid" || rc=$?; dump_pid=""
wait "$top_pid" || true; top_pid=""
[ "$rc" -eq 0 ] || { echo "--dump failed with status $rc." >&2; exit 1; }

val() { awk -F'\t' -v k="$1" '$1 == k { print $2; exit }' "$tmp/dump"; }
line() { printf '%-22s %-28s %s\n' "$1" "$2" "$3"; }

echo "== Totals =="
line "" "this app" "Apple tools"
line "CPU busy, average" "$(val cpu_busy_mean)" "$(awk '/^CPU usage/ { l = $0 } END { sub(/.*sys, */, "", l); printf "%.1f%% (top)", 100 - l }' "$tmp/top")"
# Pages to GB, the same sums Activity Monitor uses.
vm() { awk -v want="$1" '
  /page size of/ { for (i = 1; i <= NF; i++) if ($i == "of") size = $(i + 1) }
  { n = $NF; sub(/\./, "", n) }
  /^Anonymous pages/ { anon = n } /^Pages purgeable/ { purge = n } /^Pages wired/ { wired = n } /occupied by compressor/ { comp = n }
  END { app = anon - purge
    v = want == "app" ? app : want == "wired" ? wired : want == "comp" ? comp : app + wired + comp
    printf "%.1f GB (vm_stat)", v * size / 1073741824 }' "$tmp/vm"; }
line "Memory used" "$(val mem_used)" "$(vm used)"
line "  app" "$(val mem_app)" "$(vm app)"
line "  wired" "$(val mem_wired)" "$(vm wired)"
line "  compressed" "$(val mem_compressed)" "$(vm comp)"
line "Memory total" "$(val mem_total)" "$(awk -F': ' '/memsize/ { printf "%.1f GB (sysctl)", $2 / 1073741824 }' "$tmp/sysctl")"
line "Swap used" "$(val swap_used)" "$(awk '/swapusage/ { for (i = 1; i <= NF; i++) if ($i == "used") { v = $(i + 2); sub(/M/, "", v); printf "%.1f GB (sysctl)", v / 1024 } }' "$tmp/sysctl")"
line "Pressure" "$(val pressure)" "level $(awk -F': ' '/pressure_level/ { print $2 }' "$tmp/sysctl") (1 normal, 2 warning, 4 critical)"
line "Battery" "$(val battery_percent) $(val battery_state)" "$(awk -F'\t' '/InternalBattery/ { print $2 }' "$tmp/batt")"
line "macOS time estimate" "$(val os_minutes)" "see the line above"
load="$(/usr/sbin/ioreg -rn AppleSmartBattery | sed -n 's/.*"SystemLoad"=\([0-9]*\).*/\1/p')"
line "Power line" "$(val power)" "$(awk -v v="$load" 'BEGIN { printf "%.1f W (ioreg SystemLoad, new once a minute)", v / 1000 }')"
line "Charger rating" "$(val charger_rated_watts)" "$(awk '/[Ww]attage/ { l = $0 } /No adapter/ { l = $0 } END { sub(/^ */, "", l); print (l == "" ? "no wattage given" : l) " (pmset -g ac)" }' "$tmp/ac")"
line "Input from charger" "$(val charger_input_watts)" "no unprivileged tool shows this"
line "Battery flow" "$(val battery_watts)" "no unprivileged tool shows this"
line "Energy of all apps" "$(awk -F'\t' '$1 == "pid" { t = 1; next } t && $6 != "-" { s += $6 } END { printf "%.2f W", s / 1000 }' "$tmp/dump")" "whole Mac $(val system_watts), must be higher"

# One line per process: pid, app cpu, ps cpu, top cpu, app MB, top MB, name.
awk -F'\t' -v wall="$((t2 - t1))" -v f1="$tmp/ps1" -v f2="$tmp/ps2" -v ftop="$tmp/top" '
  function secs(t,  a, n, i, s, d) { d = 0; if (split(t, a, "-") == 2) { d = a[1]; t = a[2] }
    n = split(t, a, ":"); s = 0; for (i = 1; i <= n; i++) s = s * 60 + a[i]; return s + d * 86400 }
  function mb(v,  n) { sub(/[+-]$/, "", v); n = v + 0
    if (v ~ /K$/) return n / 1024; if (v ~ /G$/) return n * 1024; if (v ~ /B$/) return n / 1048576; return n }
  BEGIN {
    while ((getline l < f1) > 0) { split(l, a, " "); one[a[1]] = secs(a[2]) }
    while ((getline l < f2) > 0) { split(l, a, " "); if (a[1] in one) ps[a[1]] = (secs(a[2]) - one[a[1]]) * 100 / wall }
    # The first of the two top samples has no usable CPU numbers.
    while ((getline l < ftop) > 0) {
      if (l ~ /^Processes:/) block++
      if (block == 2 && l ~ /^ *[0-9]/ && split(l, a, " ") >= 4 && a[1] ~ /^[0-9]+[*+-]?$/) { p = a[1] + 0; tc[p] = a[2]; tm[p] = mb(a[3]); seen[p] = 1 }
    }
  }
  $1 == "pid" && $2 == "uid" { table = 1; next }
  table && NF >= 8 {
    p = $1
    ac = "-"; pc = "-"; tcpu = "-"; am = "-"; tmem = "-"
    if ($4 != "-") ac = sprintf("%.1f", $4)
    if (p in ps) pc = sprintf("%.1f", ps[p])
    if ($5 != "-") am = sprintf("%.0f", $5 / 1048576)
    if (p in seen) { tcpu = sprintf("%.1f", tc[p]); tmem = sprintf("%.0f", tm[p]) }
    printf "%s\t%s\t%s\t%s\t%s\t%s\t%s (%s)\n", p, ac, pc, tcpu, am, tmem, $8, $3
  }' "$tmp/dump" >"$tmp/joined"

tab="$(printf '\t')"
show() {
  printf '%7s %9s %9s %9s %10s %10s  %s\n' PID "app CPU" "ps CPU" "top CPU" "app MB" "top MB" "name (source)"
  sort -t "$tab" -k"$1","$1"gr "$tmp/joined" >"$tmp/sorted"
  awk -F'\t' 'NR <= 15 { printf "%7s %9s %9s %9s %10s %10s  %s\n", $1, $2, $3, $4, $5, $6, $7 }' "$tmp/sorted"
}
echo; echo "== Top 15 by CPU (100 = one core) =="; show 4
echo; echo "== Top 15 by memory =="; show 6
echo; echo "Processes in this app: $(wc -l <"$tmp/joined" | tr -d ' '), in ps: $(wc -l <"$tmp/ps2" | tr -d ' ')"
echo "Small gaps are normal: the tools do not read at the same instant. For SystemTool rows, CPU can be 10 s old and memory 60 s old."
