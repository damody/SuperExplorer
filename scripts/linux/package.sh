#!/usr/bin/env bash
# Builds Linux release artifacts into target/linux-package/:
#   superexplorer-<version>-linux-x86_64.tar.gz  relocatable tree + install.sh (user or system)
#   superexplorer_<version>-1_amd64.deb          via cargo-deb (`cargo install cargo-deb`)
#
#   scripts/linux/package.sh              # release build, tarball and .deb
#   scripts/linux/package.sh --no-build   # reuse target/release/SuperExplorer
#   scripts/linux/package.sh --no-deb     # tarball only
#   scripts/linux/package.sh --no-plugins # skip scripts/linux/build-plugins.sh
#
# The release build runs under the shared heavy lock (docs/UBUNTU_SUPPORT_PLAN.md §5).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

heavy_lock="${SUPEREXPLORER_HEAVY_LOCK:-/home/damody/work/.heavy.lock}"
build=1
make_deb=1
plugins=1
while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-build) build=0; shift ;;
        --no-deb) make_deb=0; shift ;;
        --no-plugins) plugins=0; shift ;;
        -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
        *) echo "package.sh: unknown argument: $1" >&2; exit 2 ;;
    esac
done

target_dir="${CARGO_TARGET_DIR:-$root/target}"
binary="$target_dir/release/SuperExplorer"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/explorer-app/Cargo.toml | head -n1)"
arch="$(uname -m)"
out="$target_dir/linux-package"
name="superexplorer-$version-linux-$arch"
stage="$out/$name"

if [[ ! -e /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so && -e /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 ]]; then
    mkdir -p "$root/linkfix"
    ln -sf /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 "$root/linkfix/libxkbcommon-x11.so"
    export LIBRARY_PATH="$root/linkfix${LIBRARY_PATH:+:$LIBRARY_PATH}"
fi

if [[ $build -eq 1 ]]; then
    flock -o "$heavy_lock" systemd-run --user --scope -q -p MemoryMax=16G -p MemorySwapMax=0 \
        cargo build --release -p explorer-app --bin SuperExplorer
fi
if [[ $plugins -eq 1 ]]; then
    "$root/scripts/linux/build-plugins.sh"
fi
[[ -x "$binary" ]] || { echo "package.sh: missing $binary (build first or drop --no-build)" >&2; exit 1; }

# Same layout as the .deb, rooted at the prefix.
rm -rf "$stage"
install -Dm755 "$binary" "$stage/bin/superexplorer"
install -Dm644 packaging/linux/superexplorer.desktop "$stage/share/applications/superexplorer.desktop"
install -Dm644 packaging/linux/io.github.damody.SuperExplorer.metainfo.xml \
    "$stage/share/metainfo/io.github.damody.SuperExplorer.metainfo.xml"
for icon in packaging/linux/icons/hicolor/*/apps/superexplorer.png; do
    size="$(basename "$(dirname "$(dirname "$icon")")")"
    install -Dm644 "$icon" "$stage/share/icons/hicolor/$size/apps/superexplorer.png"
done
if compgen -G "$target_dir/linux-plugins/*.sepack" >/dev/null; then
    for plugin in "$target_dir"/linux-plugins/*.sepack; do
        install -Dm644 "$plugin" "$stage/lib/superexplorer/plugins/$(basename "$plugin")"
    done
fi
install -Dm644 README.md "$stage/share/doc/superexplorer/README.md"
install -Dm755 packaging/linux/install.sh "$stage/install.sh"

mkdir -p "$out"
tar -C "$out" -czf "$out/$name.tar.gz" "$name"
echo "tarball: $out/$name.tar.gz"

if [[ $make_deb -eq 1 ]]; then
    if ! command -v cargo-deb >/dev/null; then
        echo "package.sh: cargo-deb is not installed (cargo install cargo-deb); skipping .deb" >&2
        exit 1
    fi
    # --no-build: the binary above is the one packaged; cargo-deb strips it and runs
    # dpkg-shlibdeps for the $auto dependency list.
    cargo deb -p explorer-app --no-build --output "$out/"
    deb="$(ls -t "$out"/superexplorer_*.deb | head -n1)"
    echo "deb: $deb"
    dpkg-deb -c "$deb"
fi
