# Nexus Launcher 0.6.0

Native Linux launcher for supported Microsoft Store PC games, built with Rust and Slint. This branch is a source preview for 0.6.0, not a released update or an installer. The Electron version remains on the default branch.

## Build from source

Use a current stable Rust toolchain (tested with Rust 1.100), Cargo and a Linux C toolchain. The build downloads the dependencies pinned in the lockfile. It does not include games, a runtime, or a backend executable.

```sh
cargo build --locked --manifest-path launcher/task/Cargo.toml --bin nexus
./launcher/task/target/debug/nexus
```

Party voice support additionally needs `pkg-config`, GStreamer WebRTC (1.22 or later), GStreamer SDP and JSON-GLib development libraries. Set `NEXUS_BUILD_PARTY_MEDIA=0` to build without the optional voice helper.

This command runs the development launcher. To test the packaged first-run setup and automatic Backend installation on a clean profile, build an AppImage instead.

## Build an AppImage (x86-64 Linux)

Install Python 3 and the upstream [appimagetool](https://github.com/AppImage/appimagetool/releases). Either put the tool on `PATH` or download its x86-64 AppImage, verify its published checksum, and make it executable. From the repository root:

```sh
APPIMAGETOOL=/path/to/appimagetool-x86_64.AppImage \
  bash launcher/scripts/build-appimage.sh
./Nexus-0.6.0-x86_64.AppImage
```

Omit `APPIMAGETOOL` if the command is on `PATH`. The script builds the release binary with the `appimage` feature, creates the AppDir and packages it. To write to another location, pass an unused output path ending in `.AppImage` in an existing directory. `appimagetool` can download its AppImage runtime; set `APPIMAGE_RUNTIME_FILE` to a trusted local Type 2 x86-64 runtime stub to package without that download. If FUSE is unavailable when running the result, use `./Nexus-0.6.0-x86_64.AppImage --appimage-extract-and-run`.

Build on your target distribution, or on an older compatible one: the AppImage relies on host system libraries. This is a local test build, not a Nexus release and not an update to Electron.

The AppImage uses the standard XDG data paths and downloads the separate [Nexus Backend](https://github.com/domsvoboda/nexus-backend) on first launch if needed. Install a [Standard](https://github.com/domsvoboda/nexus-runtime) or [CachyOS](https://github.com/domsvoboda/nexus-runtime-cachyos) runtime from the launcher. Nexus-only backend releases aren't compatible with the Electron launcher.

## License

MIT. The original launcher and localization copyright notice is retained in `LICENSE`. Lucide icon notices are in `launcher/assets/icons/LICENSE-lucide.txt`.
