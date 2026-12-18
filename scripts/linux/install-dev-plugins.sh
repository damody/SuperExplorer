#!/usr/bin/env bash
# Builds the 8 official plugins (scripts/linux/build-plugins.sh) and installs the .sepack files into
# the `plugins/` folder beside a development binary, so `./target/release/SuperExplorer` loads them
# on start (the app reads `<prefix>/lib/superexplorer/plugins`, then `<exe dir>/plugins`).
#
#   scripts/linux/install-dev-plugins.sh               # build, install beside target/release
#   scripts/linux/install-dev-plugins.sh --no-build    # reuse target/linux-plugins
#   scripts/linux/install-dev-plugins.sh --profile debug
#
# Safe to re-run: each package is copied to a temporary name and renamed into place, so a running
# SuperExplorer never sees a half-written archive. Symlinks are ignored by the loader, hence copies.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

build=1
profile=release
while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-build) build=0 ;;
        --profile) profile="$2"; shift ;;
        *) echo "usage: $0 [--no-build] [--profile release|debug]" >&2; exit 2 ;;
    esac
    shift
done

target_dir="${CARGO_TARGET_DIR:-$root/target}"
packages="$target_dir/linux-plugins"
destination="$target_dir/$profile/plugins"

[[ $build -eq 1 ]] && scripts/linux/build-plugins.sh

shopt -s nullglob
archives=("$packages"/*.sepack)
if [[ ${#archives[@]} -eq 0 ]]; then
    echo "install-dev-plugins.sh: no packages in $packages (run without --no-build)" >&2
    exit 1
fi

mkdir -p "$destination"
for archive in "${archives[@]}"; do
    name="$(basename "$archive")"
    cp "$archive" "$destination/.$name.part"
    mv -f "$destination/.$name.part" "$destination/$name"
done
echo "install-dev-plugins.sh: ${#archives[@]} packages in $destination"
