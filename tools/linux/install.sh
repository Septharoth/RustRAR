#!/bin/sh
# Installs RustRAR for this user only, without root: the programs, the menu entry with its icon,
# and "Extract here", "Extract to a folder" and "Add to archive" in Nemo and Nautilus. Run it again
# to update. uninstall.sh removes exactly what this put in place; settings stay.
# RustRAR never makes itself the program for a kind of file: choose it in "Open with" if you like.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
bin=$HOME/.local/bin
own=$data/rustrar
list=$own/installed.txt

# The menu entry can't hold these in the path of the programs.
case "$bin" in
    *[\"\`\$\\%]*)
        echo "$bin contains one of \" \` \$ \\ %, which a menu entry can't hold, so nothing was installed." >&2
        exit 1 ;;
esac
# The list of files below is split at |.
case "$bin$data" in
    *"|"*)
        echo "$bin or $data contains |, which this installer can't handle, so nothing was installed." >&2
        exit 1 ;;
esac
# For sed, which treats & | and \ in a replacement specially.
place=$(printf '%s' "$bin" | sed 's/[&|\\]/\\&/g')

# Each file and where it goes. Those with @BIN@ in them get the real place of the programs.
files="
bin/rustrar|$bin/rustrar|755
bin/rustrar-gui|$bin/rustrar-gui|755
RustRAR.desktop|$data/applications/RustRAR.desktop|644
icons/rustrar.png|$data/icons/hicolor/256x256/apps/rustrar.png|644
icons/rustrar.svg|$data/icons/hicolor/scalable/apps/rustrar.svg|644
nemo/rustrar-extract-here.nemo_action|$data/nemo/actions/rustrar-extract-here.nemo_action|644
nemo/rustrar-extract-to.nemo_action|$data/nemo/actions/rustrar-extract-to.nemo_action|644
nemo/rustrar-add.nemo_action|$data/nemo/actions/rustrar-add.nemo_action|644
nautilus/Extract here|$data/nautilus/scripts/Extract here|755
nautilus/Extract to a folder|$data/nautilus/scripts/Extract to a folder|755
nautilus/Add to archive|$data/nautilus/scripts/Add to archive|755
README.md|$own/README.md|644
LICENSE|$own/LICENSE|644
THIRD-PARTY.txt|$own/THIRD-PARTY.txt|644
uninstall.sh|$own/uninstall.sh|755
"

# Never replace a file of someone else's.
old=$(cat "$list" 2>/dev/null || true)
echo "$files" | while IFS='|' read -r from to mode; do
    [ -n "$from" ] || continue
    if [ -e "$to" ] && ! printf '%s\n' "$old" | grep -qxF "$to"; then
        echo "$to already exists and isn't part of RustRAR, so nothing was installed." >&2
        exit 1
    fi
done

mkdir -p "$own"
echo "$files" | while IFS='|' read -r from to mode; do
    [ -n "$from" ] || continue
    # Listed before it is put there, so that an installation cut off half way can be repaired or removed.
    grep -qxF "$to" "$list" 2>/dev/null || echo "$to" >> "$list"
    mkdir -p "$(dirname "$to")"
    case "$from" in
        bin/* | icons/*) cp "$here/$from" "$to.new" ;;
        *) sed "s|@BIN@|$place|g" "$here/$from" > "$to.new" ;;
    esac
    chmod "$mode" "$to.new"
    mv -f "$to.new" "$to"
done

update-desktop-database -q "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true

echo "RustRAR is installed for $(id -un)."
case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "To use rustrar in a terminal, add $bin to your PATH (most desktops do after the next login)." ;;
esac
