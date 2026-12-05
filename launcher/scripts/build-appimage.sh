#!/usr/bin/env bash
# Package the native launcher only. Nexus Backend and runtimes ship separately.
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
tool=${APPIMAGETOOL:-appimagetool}
if ! command -v -- "$tool" >/dev/null; then
    echo 'Install appimagetool or set APPIMAGETOOL to its executable path.' >&2
    exit 2
fi

launcher=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
manifest="$launcher/task/Cargo.toml"
output=${1:-Nexus-0.6.0-x86_64.AppImage}
if [[ "$output" != *.AppImage ]]; then
    echo 'Choose an output filename ending in .AppImage.' >&2
    exit 2
fi
parent=$(realpath -e -- "$(dirname -- "$output")")
output="$parent/$(basename -- "$output")"
if [[ -e "$output" || -L "$output" ]]; then
    echo "Refusing to overwrite: $output" >&2
    exit 2
fi
tmp=$(mktemp -d -- "$parent/.nexus-appimage.XXXXXXXX")
cleanup() {
    if [[ -d "$tmp" && ! -L "$tmp" && $(realpath -e -- "$tmp") == "$tmp" ]]; then
        rm -rf -- "$tmp"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

unset NEXUS_UNIFIED_LOCAL_BACKEND_LOCK NEXUS_APPIMAGE_BACKEND_LOCK
cargo build --locked --release --features appimage --manifest-path "$manifest" --bin nexus \
    --message-format=json > "$tmp/cargo.jsonl" || {
    python3 - "$tmp/cargo.jsonl" <<'PY'
import json, sys
with open(sys.argv[1]) as log:
    for line in log:
        message = json.loads(line).get("message", {})
        if message.get("rendered"):
            print(message["rendered"], end="", file=sys.stderr)
PY
    exit 1
}

app="$tmp/AppDir"
icon=org.xodusgaming.nexus
install -d -m755 "$app/usr/bin" "$app/usr/share/icons/hicolor/512x512/apps"
binary=$(python3 - "$tmp/cargo.jsonl" "$manifest" <<'PY'
import json, sys
from pathlib import Path
log, manifest = map(Path, sys.argv[1:])
with log.open() as records:
    paths = {row["executable"] for row in map(json.loads, records)
             if row.get("reason") == "compiler-artifact" and row.get("executable")
             and Path(row["manifest_path"]).resolve() == manifest
             and row["target"]["name"] == "nexus" and "appimage" in row["features"]}
if len(paths) != 1:
    sys.exit("Cargo did not report exactly one native AppImage launcher executable.")
print(Path(paths.pop()).resolve(strict=True))
PY
)
install -m755 "$binary" "$app/usr/bin/nexus"
install -m644 "$launcher/assets/icon.png" "$app/$icon.png"
install -m644 "$app/$icon.png" "$app/usr/share/icons/hicolor/512x512/apps/$icon.png"
ln -s "$icon.png" "$app/.DirIcon"
cat > "$app/AppRun" <<'SH'
#!/bin/sh
set -eu
entry=$(readlink -f -- "$0")
exec "${entry%/*}/usr/bin/nexus" "$@"
SH
chmod 755 "$app/AppRun"
cat > "$app/$icon.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Nexus Launcher
Exec=nexus
Icon=org.xodusgaming.nexus
StartupWMClass=org.xodusgaming.nexus
Categories=Game;
Terminal=false
DESKTOP

runtime=()
if [[ -n ${APPIMAGE_RUNTIME_FILE:-} ]]; then
    runtime=(--runtime-file "$(realpath -e -- "$APPIMAGE_RUNTIME_FILE")")
fi
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$tool" --no-appstream "${runtime[@]}" "$app" "$tmp/Nexus.AppImage"
# Keep an existing file intact even if it appeared after the initial check.
ln -T -- "$tmp/Nexus.AppImage" "$output"
printf 'Built %s\n' "$output"
