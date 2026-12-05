#!/usr/bin/env bash
# Internal step for the pinned Linux x86-64 builder.
set -euo pipefail
umask 022
test "$(getconf GNU_LIBC_VERSION)" = 'glibc 2.36'
test "$(rustc --version | cut -d' ' -f2)" = '1.100.0'
name=$1 tree=$2 commit=$3 version=$4 builder=$5 recipe=$6 snapshot=$7
export NEXUS_BUILD_PARTY_MEDIA=1
unset NEXUS_UNIFIED_LOCAL_BACKEND_LOCK NEXUS_APPIMAGE_BACKEND_LOCK
tmp=$(mktemp -d /tmp/nexus-appimage.XXXXXXXX)
manifest=/src/Cargo.toml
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
python3 - "$tmp/cargo.jsonl" "$manifest" "$app/usr/bin/nexus" <<'PY'
import json, re, shutil, subprocess, sys
from pathlib import Path
log, manifest, dest = map(Path, sys.argv[1:])
rows = list(map(json.loads, log.open()))
matches = [row for row in rows if row.get("reason") == "compiler-artifact"
           and row.get("executable") and Path(row["manifest_path"]) == manifest
           and row["target"]["name"] == "nexus" and "appimage" in row["features"]]
if len(matches) != 1:
    sys.exit("Cargo did not report exactly one native AppImage launcher executable.")
binary = Path(matches[0]["executable"])
helpers = {Path(row["out_dir"]) / "nexus-party-media" for row in rows
           if row.get("reason") == "build-script-executed"
           and row["package_id"] == matches[0]["package_id"]
           and "nexus_party_media" in row.get("cfgs", [])}
if len(helpers) != 1:
    sys.exit("The production launcher must include the Party media helper.")
for executable in (binary, helpers.pop()):
    dynamic = subprocess.check_output(["readelf", "--version-info", executable], text=True)
    versions = {tuple(map(int, v.split("."))) for v in re.findall(r"\bGLIBC_(\d+(?:\.\d+)+)\b", dynamic)}
    if not versions or max(versions) > (2, 36) or "GLIBC_PRIVATE" in dynamic:
        sys.exit(f"Unsupported glibc ABI in {executable.name}: {sorted(versions)}")
    print(f"{executable.name}: max GLIBC_{'.'.join(map(str, max(versions)))}")
shutil.copyfile(binary, dest)
dest.chmod(0o755)
PY
strip --strip-debug "$app/usr/bin/nexus"
install -m644 /src/assets/icon.png "$app/$icon.png"
install -m644 "$app/$icon.png" "$app/usr/share/icons/hicolor/512x512/apps/$icon.png"
ln -s "$icon.png" "$app/.DirIcon"
install -d -m755 "$app/usr/share/licenses/nexus"
install -m644 /src/LICENSE /src/assets/icons/LICENSE-lucide.txt \
    /src/assets/audio/achievement-unlocked.txt "$app/usr/share/licenses/nexus/"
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

# Normalize the filesystem to the package snapshot date.
epoch=$(date -u -d '2026-12-03' +%s)
mksquashfs "$app" "$tmp/payload.squashfs" -all-root -noappend -comp zstd \
    -all-time "$epoch" -mkfs-time "$epoch" -quiet
runtime=/usr/local/share/nexus/type2-runtime-x86_64
cat -- "$runtime" "$tmp/payload.squashfs" > "/out/$name"
chmod 755 "/out/$name"
# Check that the attached SquashFS is reached at the runtime's actual offset.
test "$("/out/$name" --appimage-offset)" = "$(stat -c %s -- "$runtime")"
(cd /out && sha512sum -- "$name" > "$name.sha512sum")

python3 - "$name" "$tree" "$commit" "$version" "$builder" "$recipe" "$runtime" "$snapshot" <<'PY'
import hashlib, json, sys
from pathlib import Path
name, tree, commit, version, builder, recipe, runtime, snapshot = sys.argv[1:]
app = Path("/out", name)
def digest(path, algorithm):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, algorithm).hexdigest()
receipt = {
    "schema": 1,
    "kind": "nexus-appimage-build",
    "version": version,
    "target": "linux-x86_64",
    "glibcBaseline": "2.36",
    "sourceSnapshotSha256": snapshot,
    "sourceTree": tree or None,
    "sourceCommit": commit or None,
    "builderImageId": builder,
    "builderRecipeSha256": recipe,
    "type2RuntimeSha256": digest(runtime, "sha256"),
    "appimage": {"name": name, "size": app.stat().st_size,
                 "sha256": digest(app, "sha256"), "sha512": digest(app, "sha512")},
}
app.with_name(name + ".candidate.json").write_text(json.dumps(receipt, indent=2) + "\n")
PY
