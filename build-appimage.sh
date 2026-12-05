#!/usr/bin/env bash
# The same build is used for testing and later publication. It never uploads.
set -euo pipefail
umask 022

if (( $# > 1 )); then
    echo "Usage: bash $0 [output.AppImage]" >&2
    exit 2
fi
if [[ $(uname -s) != Linux || $(uname -m) != x86_64 ]]; then
    echo 'This AppImage build supports x86-64 Linux.' >&2
    exit 2
fi
for tool in podman sha256sum tar; do
    command -v "$tool" >/dev/null || { echo "Install $tool first." >&2; exit 2; }
done

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
inputs=(Cargo.toml Cargo.lock LICENSE assets build-appimage.sh build.rs locales native packaging src ui)
tree='' commit=''
if [[ -e "$repo/.git" || -L "$repo/.git" ]]; then
    command -v git >/dev/null || { echo 'Install Git for a clone, or use the source ZIP instead.' >&2; exit 2; }
    test "$(git -C "$repo" rev-parse --show-toplevel)" = "$repo"
    git -C "$repo" diff --quiet || {
        echo 'Tracked files have unstaged changes. Build a clean checkout or stage the reviewed changes first.' >&2
        exit 2
    }
    tree=$(git -C "$repo" write-tree)
    commit=$(git -C "$repo" rev-parse HEAD)
    if [[ $(git -C "$repo" rev-parse 'HEAD^{tree}') != "$tree" ]]; then
        commit=''
    fi
    manifest=$(git -C "$repo" show "$tree:Cargo.toml")
else
    for path in "${inputs[@]}"; do
        if [[ $(realpath -e -- "$repo/$path") != "$repo/$path" ]]; then
            echo "Missing or redirected source path: $path. Unpack a fresh source ZIP." >&2
            exit 2
        fi
    done
    manifest=$(<"$repo/Cargo.toml")
fi

version=$(awk -F'"' '/^version = / && !found {version=$2; found=1} END {print version}' <<< "$manifest")
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
output=${1:-Nexus-$version-x86_64.AppImage}
name=$(basename -- "$output")
if [[ ! "$name" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*\.AppImage$ ]]; then
    echo 'Choose an output filename ending in .AppImage, without spaces.' >&2
    exit 2
fi
parent=$(realpath -e -- "$(dirname -- "$output")")
for path in "$name" "$name.sha512sum" "$name.candidate.json"; do
    if [[ -e "$parent/$path" || -L "$parent/$path" ]]; then
        echo "Refusing to overwrite: $parent/$path" >&2
        exit 2
    fi
done

tmp=$(mktemp -d -- "${parent%/}/.nexus-appimage.XXXXXXXX")
cleanup() {
    if [[ -d "$tmp" && ! -L "$tmp" && $(realpath -e -- "$tmp") == "$tmp" ]]; then
        rm -rf -- "$tmp"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -- "$tmp/src" "$tmp/context" "$tmp/out"
# Both inputs produce the same isolated source snapshot. Never mount the
# surrounding checkout, local profiles, or $HOME into the container.
if [[ -n "$tree" ]]; then
    git -C "$repo" archive "$tree" -- "${inputs[@]}" | tar -xf - -C "$tmp/src"
else
    tar -C "$repo" -cf - -- "${inputs[@]}" | tar -xf - -C "$tmp/src"
fi
if [[ -n $(find "$tmp/src" ! -type d ! -type f -print -quit) ]]; then
    echo 'The source snapshot must contain only regular files and directories.' >&2
    exit 2
fi
snapshot=$(LC_ALL=C tar -C "$tmp/src" --sort=name --format=gnu --mtime=@0 \
    --owner=0 --group=0 --mode='u=rwX,go=rX' -cf - "${inputs[@]}" | sha256sum | cut -d' ' -f1)
install -m644 -- "$tmp/src/packaging/Containerfile" "$tmp/context/Containerfile"
recipe=$(sha256sum "$tmp/context/Containerfile" | cut -d' ' -f1)
tag="localhost/nexus-appimage-builder:${recipe:0:32}"
podman build --pull=missing --platform linux/amd64 --layers --tag "$tag" \
    --file "$tmp/context/Containerfile" "$tmp/context"
builder=$(podman image inspect --format '{{.Id}}' "$tag")

cache=${NEXUS_BUILD_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/nexus/appimage}
target="$cache/target/$recipe-$snapshot"
# Cargo's timestamp-based freshness checks can't distinguish two different
# archives mounted at /src. Never reuse build outputs across source snapshots.
mkdir -p -m700 -- "$cache/cargo/registry" "$target"
cache=$(realpath -e -- "$cache")
target=$(realpath -e -- "$target")
podman run --rm --pull=never --platform linux/amd64 --userns=keep-id --read-only \
    --cap-drop=ALL --security-opt=no-new-privileges --tmpfs /tmp:rw,mode=1777 \
    --tmpfs /build-cargo:rw,mode=1777 \
    --volume "$tmp/src:/src:ro,Z" --volume "$tmp/out:/out:rw,Z" \
    --volume "$cache/cargo/registry:/build-cargo/registry:rw,Z" \
    --volume "$target:/build-target:rw,Z" \
    --env CARGO_HOME=/build-cargo --env CARGO_TARGET_DIR=/build-target \
    --workdir /src "$builder" bash /src/packaging/make-appimage.sh \
    "$name" "$tree" "$commit" "$version" "$builder" "$recipe" "$snapshot"

# Only completed outputs are exposed, and no existing file is replaced.
for path in "$name.sha512sum" "$name.candidate.json" "$name"; do
    ln -T -- "$tmp/out/$path" "$parent/$path"
done
printf 'Built %s\n' "$parent/$name"
