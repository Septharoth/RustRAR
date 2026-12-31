#!/bin/sh
# Builds RustRAR for Linux and puts a .tar.gz in dist/ that installs for one user without root
# (install.sh inside). Usage: tools/package.sh [target], for example aarch64-unknown-linux-gnu.
# The programs run on systems with the same or a newer C library than the one they were linked
# against. The build stops if that is newer than glibc 2.35 (Ubuntu 22.04, Linux Mint 21); set
# MAX_GLIBC to change the limit.
set -eu
cd "$(dirname "$0")/.."
target=${1:-$(rustc -vV | sed -n 's/^host: //p')}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
arch=${target%%-*}
name=rustrar-$version-linux-$arch

# Panic messages name source files. Without this the programs would tell where, and by whom, they
# were built.
sep=$(printf '\037')
flags="--remap-path-prefix=$HOME=home$sep--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=rustup"
flags="$flags$sep--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo$sep--remap-path-prefix=$PWD=rustrar"
export CARGO_ENCODED_RUSTFLAGS="$flags"
cargo build --release --locked --target "$target" -p rustrar-gui -p rustrar-cli

stage=target/stage/$name
rm -rf "$stage"
mkdir -p "$stage/bin" "$stage/icons" dist
cp "target/$target/release/rustrar" "target/$target/release/rustrar-gui" "$stage/bin/"
for exe in "$stage"/bin/*; do
    if grep -qF "$HOME" "$exe"; then
        echo "$exe contains the path of your home folder" >&2
        exit 1
    fi
done
# Linking on a newer system raises the glibc the programs need without anyone noticing.
max=${MAX_GLIBC:-2.35}
case $arch in
    x86_64) machine='X86-64' ;;
    aarch64) machine='AArch64' ;;
    *) echo "unknown architecture $arch" >&2; exit 1 ;;
esac
for exe in "$stage"/bin/*; do
    readelf -h "$exe" | grep -q "Machine:.*$machine" || { echo "$exe is not built for $arch" >&2; exit 1; }
    needs=$(readelf -V -W "$exe") || { echo "readelf can't read $exe" >&2; exit 1; }
    versions=$(printf '%s\n' "$needs" | grep -o 'Name: GLIBC_[A-Z0-9_.]*' | sed 's/^Name: //' | sort -u)
    if [ -z "$versions" ]; then
        echo "$exe asks for no glibc version, which can't be right for a dynamic program" >&2
        exit 1
    fi
    if printf '%s\n' "$versions" | grep -qv '^GLIBC_[0-9][0-9.]*$'; then
        echo "$exe needs $(printf '%s\n' "$versions" | grep -v '^GLIBC_[0-9][0-9.]*$' | tr '\n' ' ')(only numbered versions are allowed)" >&2
        exit 1
    fi
    need=$(printf '%s\n' "$versions" | sed 's/^GLIBC_//' | sort -V | tail -n 1)
    if [ "$(printf '%s\n%s\n' "$need" "$max" | sort -V | tail -n 1)" != "$max" ]; then
        echo "$exe needs glibc $need, newer than $max. Build on an older system, or set MAX_GLIBC=$need." >&2
        exit 1
    fi
    echo "$(basename "$exe") needs glibc $need"
done
cp -R tools/linux/. "$stage/"
cp crates/gui/assets/logo.png "$stage/icons/rustrar.png"
cp crates/gui/assets/logo.svg "$stage/icons/rustrar.svg"
cp README.md LICENSE "$stage/"

# The licenses of all libraries in the programs ask for their text to come along.
cargo metadata --format-version 1 --locked --filter-platform "$target" | python3 -c '
import json, os, sys
meta = json.load(sys.stdin)
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
seen, queue = set(), list(meta["workspace_members"])
while queue:
    id = queue.pop()
    if id in seen:
        continue
    seen.add(id)
    for d in nodes[id]["deps"]:
        # Not those used only by build scripts and tests.
        if any(k["kind"] is None for k in d["dep_kinds"]):
            queue.append(d["pkg"])
out = ["RustRAR contains these libraries.\n"]
for p in sorted((packages[i] for i in seen if packages[i]["source"]), key=lambda p: (p["name"], p["version"])):
    out.append("=" * 78 + "\n%s %s   %s\n%s\n" % (p["name"], p["version"], p["license"], p["repository"] or ""))
    folder = os.path.dirname(p["manifest_path"])
    # Fonts keep their own licenses in a folder of their own.
    for sub in ["", "fonts"]:
        here = os.path.join(folder, sub)
        for f in sorted(os.listdir(here)) if os.path.isdir(here) else []:
            names = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "OFL", "UFL")
            if f.upper().startswith(names) and os.path.isfile(os.path.join(here, f)):
                out.append(open(os.path.join(here, f), encoding="utf-8", errors="replace").read() + "\n")
sys.stdout.write("\n".join(out))
' > "$stage/THIRD-PARTY.txt"

# Without the name of whoever built it.
tar --owner=0 --group=0 --numeric-owner -C target/stage -czf "dist/$name.tar.gz" "$name"
cd dist && sha256sum "$name.tar.gz"
