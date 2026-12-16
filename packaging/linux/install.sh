#!/usr/bin/env sh
# Installs an unpacked SuperExplorer tarball.
#
#   ./install.sh                 # per user, into ~/.local (no root needed)
#   sudo ./install.sh --system   # into /usr/local
#   ./install.sh --prefix DIR    # any prefix
#   ./install.sh --uninstall [--system|--prefix DIR]
#
# SuperExplorer registers for inode/directory but never makes itself the default file manager.
# To opt in:  xdg-mime default superexplorer.desktop inode/directory
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
prefix="$HOME/.local"
uninstall=0
while [ $# -gt 0 ]; do
    case "$1" in
        --system) prefix=/usr/local; shift ;;
        --prefix) prefix="$2"; shift 2 ;;
        --uninstall) uninstall=1; shift ;;
        -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
        *) echo "install.sh: unknown argument: $1" >&2; exit 2 ;;
    esac
done

files="bin/superexplorer share/applications/superexplorer.desktop \
share/metainfo/io.github.damody.SuperExplorer.metainfo.xml share/doc/superexplorer/README.md"
for icon in "$here"/share/icons/hicolor/*/apps/superexplorer.png; do
    [ -e "$icon" ] && files="$files ${icon#"$here"/}"
done
if [ -d "$here/lib/superexplorer/plugins" ]; then
    for plugin in "$here"/lib/superexplorer/plugins/*; do
        [ -e "$plugin" ] && files="$files ${plugin#"$here"/}"
    done
fi

if [ "$uninstall" -eq 1 ]; then
    for file in $files; do rm -f "$prefix/$file"; done
    rmdir "$prefix/lib/superexplorer/plugins" "$prefix/lib/superexplorer" \
        "$prefix/share/doc/superexplorer" 2>/dev/null || true
else
    for file in $files; do
        mode=644
        [ "$file" = bin/superexplorer ] && mode=755
        install -Dm"$mode" "$here/$file" "$prefix/$file"
    done
fi

command -v update-desktop-database >/dev/null && update-desktop-database -q "$prefix/share/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" || true

if [ "$uninstall" -eq 1 ]; then
    echo "SuperExplorer removed from $prefix"
else
    echo "SuperExplorer installed to $prefix"
    case ":$PATH:" in *":$prefix/bin:"*) ;; *) echo "note: add $prefix/bin to PATH" ;; esac
fi
