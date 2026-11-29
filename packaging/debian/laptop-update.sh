#!/usr/bin/env bash
# Build this checkout and install it on the laptop as a dev package.
#
#   packaging/debian/laptop-update.sh              # pull, build, install, restart the GUI
#   packaging/debian/laptop-update.sh --no-pull    # build the local tree as it is
#   packaging/debian/laptop-update.sh --gui-only   # skip the daemon/CLI package (faster)
#
# The package version gets a `+dev.<stamp>` suffix, so dpkg/apt see it as newer
# than the release and the next release still sorts above it (1.0.0~rc3+dev.X <
# 1.0.0~rc4). This is the "always the newest main" path for verifying fixes
# without waiting for a release build.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

pull=1
gui_only=""
pause=""
for arg in "$@"; do
    case "$arg" in
    --no-pull) pull="" ;;
    --gui-only) gui_only=1 ;;
    --pause) pause=1 ;;
    *)
        sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
        exit 2
        ;;
    esac
done

if [ -n "$pull" ] && git rev-parse --git-dir >/dev/null 2>&1; then
    git pull --ff-only --quiet || echo "warning: git pull failed, building the local tree"
fi

version=$(packaging/debian/version.sh --cargo)
upstream=${version/-/\~}
stamp=$(date -u +%Y%m%d%H%M)
deb_version="${upstream}+dev.${stamp}-1"
out="$root/target/dev-dist"
rm -rf "$out"
mkdir -p "$out"

echo "== building $version (package version $deb_version) at $(git rev-parse --short HEAD)"
cargo build --release -p ferrent-gui
if [ -z "$gui_only" ]; then
    cargo build --release -p ferrent-daemon --features libtorrent
    cargo build --release -p ferrent-cli
fi

echo "== packaging"
cargo deb -p ferrent-gui --no-build --deb-version "$deb_version" --output "$out"
if [ -z "$gui_only" ]; then
    cargo deb -p ferrent-daemon --features libtorrent --no-build --deb-version "$deb_version" \
        --output "$out"
fi

echo "== installing"
sudo dpkg -i "$out"/*.deb

echo "== restarting the GUI"
pkill -x ferrent-gui 2>/dev/null || true
sleep 1
setsid env -u WAYLAND_DISPLAY DISPLAY="${DISPLAY:-:0}" WINIT_UNIX_BACKEND=x11 \
    /usr/bin/ferrent-gui >/tmp/ferrent-gui.log 2>&1 &
sleep 1

echo "== installed:"
dpkg-query -W -f='   ${Package} ${Version}\n' ferrent ferrent-gui 2>/dev/null
echo "   GUI pid: $(pgrep -x ferrent-gui | head -1)"

if [ -n "$pause" ]; then
    read -r -p "Kész — Enter a bezáráshoz…" _
fi
