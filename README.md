# Nexus Launcher 0.6.0

Native Linux launcher for supported Microsoft Store PC games. This branch is the 0.6.0 preview; the Electron version remains on the default branch.

## Build an AppImage (x86-64 Linux)

Install rootless [Podman](https://podman.io/docs/installation). [Download and unzip the source](https://github.com/domsvoboda/nexus-launcher/archive/refs/heads/slint-0.6.0.zip), or clone this branch. From the source folder:

```sh
bash build-appimage.sh
./Nexus-0.6.0-x86_64.AppImage
```

The ZIP build does not require Git. The script uses the same pinned build environment as the release. If FUSE is unavailable, add `--appimage-extract-and-run` when launching the AppImage.

The launcher downloads [Nexus Backend](https://github.com/domsvoboda/nexus-backend) if needed. Install a game runtime from Settings.

## License

MIT. See [LICENSE](LICENSE) and [Lucide notices](assets/icons/LICENSE-lucide.txt).
