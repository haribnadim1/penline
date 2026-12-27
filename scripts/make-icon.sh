#!/bin/bash
# Redraws packaging/AppIcon.icns. Only needed after changing make-icon.swift.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
/usr/bin/swift "$root/packaging/make-icon.swift" "$tmp/icon.png"
set="$tmp/AppIcon.iconset"
mkdir "$set"
for s in 16 32 128 256 512; do
  /usr/bin/sips -z $s $s "$tmp/icon.png" --out "$set/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  /usr/bin/sips -z $d $d "$tmp/icon.png" --out "$set/icon_${s}x${s}@2x.png" >/dev/null
done
/usr/bin/iconutil -c icns "$set" -o "$root/packaging/AppIcon.icns"
if [ $# -gt 0 ]; then cp "$tmp/icon.png" "$1"; fi
