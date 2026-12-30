#!/bin/sh
# Removes what install.sh put in place for this user. Settings in ~/.config/RustRAR and every
# archive stay as they are.
set -eu
data=${XDG_DATA_HOME:-$HOME/.local/share}
own=$data/rustrar
list=$own/installed.txt
if [ ! -f "$list" ]; then
    echo "RustRAR isn't installed for $(id -un)." >&2
    exit 1
fi
kept=0
while IFS= read -r file; do
    case "$file" in
        "$HOME"/* | "$data"/*) rm -f -- "$file" ;;
        *) echo "Left alone, as it lies outside $HOME and $data: $file" >&2; kept=1 ;;
    esac
done < "$list"
if [ "$kept" = 1 ]; then
    echo "The list of installed files stays in $list, so that they can still be found." >&2
    exit 1
fi
rm -f -- "$list"
rmdir "$own" 2>/dev/null || true
update-desktop-database -q "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true
echo "RustRAR is removed for $(id -un)."
