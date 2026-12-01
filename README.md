# Nexus Launcher 0.6.0

Native Linux launcher for supported Microsoft Store PC games, built with Rust and Slint. This branch is a source preview for 0.6.0, not a released update or an installer. The Electron version remains on the default branch.

## Build

Use a current stable Rust toolchain (tested with Rust 1.100), Cargo and a Linux C toolchain. The build downloads the dependencies pinned in the lockfile. It does not include games, a runtime, or a backend executable.

```sh
cargo build --locked --manifest-path launcher/task/Cargo.toml --bin nexus
```

Party voice support additionally needs `pkg-config`, GStreamer WebRTC (1.22 or later), GStreamer SDP and JSON-GLib development libraries. Set `NEXUS_BUILD_PARTY_MEDIA=0` to build without the optional voice helper.

The `appimage` Cargo feature selects the packaged launcher's standard XDG data paths and managed component setup. Enabling it does not create an AppImage. The native launcher uses the separate [Nexus Backend](https://github.com/domsvoboda/nexus-backend) and [Standard](https://github.com/domsvoboda/nexus-runtime) or [CachyOS](https://github.com/domsvoboda/nexus-runtime-cachyos) runtime. Do not install a Nexus-only backend in the Electron launcher.

## License

MIT. The original launcher and localization copyright notice is retained in `LICENSE`. Lucide icon notices are in `launcher/assets/icons/LICENSE-lucide.txt`.
