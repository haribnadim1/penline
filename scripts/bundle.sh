#!/bin/bash
# Builds dist/Penline.app. Gentle on purpose: one job, low priority, and only with memory to spare.
set -euo pipefail
name="Penline"
need_free=25      # percent
wait_limit=600    # seconds

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export MAC_MONITOR_ROOT="$root"
. "$root/env.sh"

waited=0
while :; do
  free="$(/usr/bin/memory_pressure -Q | /usr/bin/awk -F': *' '/free percentage/ { sub(/%.*/, "", $2); print $2 }')"
  case "$free" in ''|*[!0-9]*) echo "Could not read free memory. Not building." >&2; exit 1 ;; esac
  [ "$free" -ge "$need_free" ] && break
  if [ "$waited" -ge "$wait_limit" ]; then
    echo "Only $free% of memory is free after waiting $((waited / 60)) minutes. Close something and try again." >&2
    exit 1
  fi
  echo "Only $free% of memory is free, $need_free% needed. Checking again in 30 seconds."
  sleep 30
  waited=$((waited + 30))
done

# Keeps this Mac's folder names and user name out of the app. The last match wins.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=home"$'\x1f'"--remap-path-prefix=$root=penline"
nice -n 15 cargo build --release -j 1

app="$root/dist/$name.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$root/target/release/mac-monitor" "$app/Contents/MacOS/$name"
cp "$root/packaging/Info.plist" "$app/Contents/Info.plist"
cp "$root/packaging/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
/usr/bin/plutil -lint -s "$app/Contents/Info.plist"
# Signing refuses files that carry Finder info.
/usr/bin/xattr -cr "$app"
/usr/bin/codesign --force --sign - "$app"
/usr/bin/codesign --verify --strict --verbose=1 "$app"
echo "Built $app"
