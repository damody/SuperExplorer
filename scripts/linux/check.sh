#!/usr/bin/env bash
# Linux quality gate: fmt (check only), cargo check, clippy, and tests.
#
#   scripts/linux/check.sh                      # whole workspace (takes the heavy lock)
#   scripts/linux/check.sh -p explorer-remote   # selected crates; small ones skip the lock
#   scripts/linux/check.sh --no-test -p explorer-extension-protocol
#
# Options:
#   -p, --package <crate>  check only these crates (repeatable). `cargo fmt --check` runs only
#                          for selected crates; the workspace run never formats or fmt-checks
#                          everything (other sessions own other crates).
#   --no-test              skip `cargo test`
#   --no-clippy            skip clippy
#   --allow-warnings       do not pass `-D warnings` to clippy
#
# Resource rules (docs/UBUNTU_SUPPORT_PLAN.md §5): workspace builds and crates that link GPUI
# run under `flock -o /home/damody/work/.heavy.lock` with MemoryMax=16G; a small crate runs with
# MemoryMax=4G and -j 4 without the lock. RUSTFLAGS is never set here (it would override the
# mold linker configuration in ~/.cargo/config.toml).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

heavy_lock="${SUPEREXPLORER_HEAVY_LOCK:-/home/damody/work/.heavy.lock}"
# Crates that pull GPUI or most of the workspace; anything else is a "small" crate.
heavy_crates=" explorer-app explorer-ui explorer-shell-linux explorer-uitest explorer-setup "

packages=()
run_test=1
run_clippy=1
deny_warnings=1
while [[ $# -gt 0 ]]; do
    case "$1" in
        -p|--package) packages+=("$2"); shift 2 ;;
        --no-test) run_test=0; shift ;;
        --no-clippy) run_clippy=0; shift ;;
        --allow-warnings) deny_warnings=0; shift ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        *) echo "check.sh: unknown argument: $1" >&2; exit 2 ;;
    esac
done

heavy=0
if [[ ${#packages[@]} -eq 0 ]]; then
    heavy=1
    selection=(--workspace)
else
    selection=()
    for package in "${packages[@]}"; do
        selection+=(-p "$package")
        [[ "$heavy_crates" == *" $package "* ]] && heavy=1
    done
fi

# GPUI links libxkbcommon-x11 by its dev symlink, which Ubuntu only ships in -dev packages.
if [[ ! -e /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so && -e /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 ]]; then
    mkdir -p "$root/linkfix"
    ln -sf /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 "$root/linkfix/libxkbcommon-x11.so"
    export LIBRARY_PATH="$root/linkfix${LIBRARY_PATH:+:$LIBRARY_PATH}"
fi

run_cargo() {
    if [[ $heavy -eq 1 ]]; then
        flock -o "$heavy_lock" systemd-run --user --scope -q -p MemoryMax=16G -p MemorySwapMax=0 cargo "$@"
    else
        # -j must precede any `--` that forwards arguments to clippy or the test harness.
        systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 cargo "$1" -j 4 "${@:2}"
    fi
}

step() { printf '\n==> %s\n' "$*"; }

if [[ ${#packages[@]} -gt 0 ]]; then
    step "cargo fmt --check ${packages[*]}"
    cargo fmt "${selection[@]}" -- --check
fi

step "cargo check ${selection[*]} --all-targets"
run_cargo check "${selection[@]}" --all-targets

if [[ $run_clippy -eq 1 ]]; then
    clippy_args=()
    [[ $deny_warnings -eq 1 ]] && clippy_args=(-- -D warnings)
    step "cargo clippy ${selection[*]} --all-targets"
    if [[ ${#packages[@]} -gt 0 ]]; then
        run_cargo clippy "${selection[@]}" --no-deps --all-targets "${clippy_args[@]}"
    else
        run_cargo clippy "${selection[@]}" --all-targets "${clippy_args[@]}"
    fi
fi

if [[ $run_test -eq 1 ]]; then
    step "cargo test ${selection[*]}"
    run_cargo test "${selection[@]}"
fi

step "check.sh: all requested steps passed"
