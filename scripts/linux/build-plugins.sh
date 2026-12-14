#!/usr/bin/env bash
# Builds the official SDK plugins as Linux shared objects and packs each into a local-developer
# .sepack under target/linux-plugins/ (scripts/linux/package.sh installs them into
# /usr/lib/superexplorer/plugins).
#
#   scripts/linux/build-plugins.sh              # all official plugins
#   scripts/linux/build-plugins.sh rust-7z-virtual-folder lua-bulk-folder-generator
#
# Runs from the repository root on purpose: sdk/.cargo/config.toml and sdk/rust-toolchain.toml
# pin the Windows target and toolchain for the Windows release pipeline. Each plugin is a small
# standalone crate, so builds use MemoryMax=4G and -j 4 without the heavy lock.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

target_dir="${CARGO_TARGET_DIR:-$root/target}"
build_dir="$target_dir/linux-plugins-build"
out_dir="$target_dir/linux-plugins"
triple="$(rustc -vV | sed -n 's/^host: //p')"

official=(
    rust-folder-size-visual-column
    rust-folder-size-map-view
    rust-tokei-code-lines-column
    lua-tokei-code-lines-column
    rust-lock-owner-column
    rust-exif-rename-command
    rust-7z-virtual-folder
    lua-bulk-folder-generator
)
plugins=("$@")
[[ ${#plugins[@]} -eq 0 ]] && plugins=("${official[@]}")

cargo_small() {
    systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 cargo "$1" -j 4 "${@:2}"
}

cargo_small build --release --manifest-path sdk/tools/linux-sepack/Cargo.toml \
    --target-dir "$build_dir" --target "$triple"
packer="$build_dir/$triple/release/superexplorer-linux-sepack"

mkdir -p "$out_dir"
failed=()
for plugin in "${plugins[@]}"; do
    project="sdk/fixtures/$plugin"
    [[ -f "$project/plugin-project.json" ]] || { echo "unknown plugin $plugin" >&2; failed+=("$plugin"); continue; }
    printf '\n==> %s\n' "$plugin"
    if ! cargo_small build --release --locked --manifest-path "$project/Cargo.toml" \
        --target-dir "$build_dir" --target "$triple" --lib; then
        failed+=("$plugin")
        continue
    fi
    library="$build_dir/$triple/release/lib${plugin//-/_}.so"
    "$packer" --project "$project" --library "$library" --output "$out_dir/$plugin.sepack" \
        || failed+=("$plugin")
done

if [[ ${#failed[@]} -gt 0 ]]; then
    echo "build-plugins.sh: failed: ${failed[*]}" >&2
    exit 1
fi
echo "build-plugins.sh: packages in $out_dir"
