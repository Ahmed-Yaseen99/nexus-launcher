# Nexus Launcher 0.6.0

Native Linux launcher for supported Microsoft Store PC games, built with Rust and Slint. This branch is a source preview for 0.6.0, not a released update or an installer. The Electron version remains on the default branch.

## Build an AppImage (x86-64 Linux)

Use the **same AppImage build for pre-release testing and release**. Install Git and rootless [Podman](https://podman.io/docs/installation), clone this branch, and run from the repository root:

```sh
bash launcher/scripts/build-appimage.sh
sha512sum -c Nexus-0.6.0-x86_64.AppImage.sha512sum
./Nexus-0.6.0-x86_64.AppImage
```

The first build downloads a pinned Debian 12 builder with Rust 1.100.0, frozen Debian package sources and a digest-checked AppImage Type 2 runtime. It builds the release launcher with the Party voice helper and checks that neither binary requires newer than glibc 2.36. The AppImage uses the host's desktop libraries, and game runtimes have their own system requirements. If FUSE is unavailable, run `./Nexus-0.6.0-x86_64.AppImage --appimage-extract-and-run`.

The script packages only tracked source from Git. It does not mount your account, game directories or saves. The `.candidate.json` records the source tree, commit when applicable, builder and exact AppImage hashes. Keep the tested AppImage and publish **those same bytes** after validation, not a new build. The script itself does not upload anything. Pass an unused `.AppImage` path in an existing directory on a local Linux filesystem to choose another output location. Use `NEXUS_BUILD_CACHE` to place the Cargo cache on a different disk if needed.

The AppImage uses the standard XDG data paths and downloads the separate [Nexus Backend](https://github.com/domsvoboda/nexus-backend) on first launch if needed. Install a [Standard](https://github.com/domsvoboda/nexus-runtime) or [CachyOS](https://github.com/domsvoboda/nexus-runtime-cachyos) runtime from the launcher. Nexus-only backend releases aren't compatible with the Electron launcher.

## License

MIT. The original launcher and localization copyright notice is retained in `LICENSE`. Lucide icon notices are in `launcher/assets/icons/LICENSE-lucide.txt`.
