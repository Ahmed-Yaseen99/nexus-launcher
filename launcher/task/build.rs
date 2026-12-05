//! Compiles the Slint UI files and embeds the localization catalogs.
//!
//! `slint_build::compile` follows every `import` from `ui/app.slint`, which is
//! the only top-level component; per-feature files are imported from there.
//! Locales are copied into OUT_DIR with byte-identical content from the pinned
//! upstream `assets/locales` so `include_str!` works for the ten catalogs.

use std::{
    env,
    path::PathBuf,
    process::Command,
};

fn build_party_media() {
    println!("cargo:rustc-check-cfg=cfg(nexus_party_media)");
    println!("cargo:rerun-if-changed=native/party_media.c");
    for name in [
        "NEXUS_BUILD_PARTY_MEDIA",
        "CC",
        "PKG_CONFIG",
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "PKG_CONFIG_SYSROOT_DIR",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    if env::var("NEXUS_BUILD_PARTY_MEDIA").as_deref() == Ok("0")
        || env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux")
        || env::var_os("TARGET") != env::var_os("HOST")
    {
        return;
    }
    let packages = [
        "gstreamer-webrtc-1.0 >= 1.22",
        "gstreamer-sdp-1.0",
        "json-glib-1.0",
    ];
    let probe = Command::new(env::var_os("PKG_CONFIG").unwrap_or_else(|| "pkg-config".into()))
        .args(["--cflags", "--libs"])
        .args(packages)
        .output();
    let Ok(flags) = probe else {
        println!(
            "cargo:warning=Optional Nexus Party audio helper was not built: pkg-config unavailable"
        );
        return;
    };
    if !flags.status.success() {
        println!("cargo:warning=Optional Nexus Party audio helper was not built: GStreamer WebRTC development libraries unavailable");
        return;
    }
    let flags =
        std::str::from_utf8(&flags.stdout).expect("Party audio compiler flags are not UTF-8");
    // pkg-config escapes spaces/backslashes in prefixes. Interpret only literal
    // escapes, never shell expansion or command interpretation.
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut escape = false;
    for c in flags.chars() {
        if escape {
            arg.push(c);
            escape = false;
        } else if c == '\\' {
            escape = true;
        } else if c.is_whitespace() {
            if !arg.is_empty() {
                args.push(std::mem::take(&mut arg));
            }
        } else {
            arg.push(c);
        }
    }
    assert!(!escape, "Invalid Party audio compiler flags");
    if !arg.is_empty() {
        args.push(arg);
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("nexus-party-media");
    let status = Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()))
        .args([
            "-std=c17",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "native/party_media.c",
        ])
        .args(args)
        .arg("-o")
        .arg(out)
        .status()
        .expect("start the native Party audio compiler");
    assert!(status.success(), "compile the native Party audio helper");
    println!("cargo:rustc-cfg=nexus_party_media");
}

fn main() {
    if env::var_os("CARGO_FEATURE_APPIMAGE").is_some() {
        for input in ["NEXUS_APPIMAGE_BACKEND_LOCK", "NEXUS_UNIFIED_LOCAL_BACKEND_LOCK"] {
            println!("cargo:rerun-if-env-changed={input}");
            assert!(env::var_os(input).is_none(), "AppImage must not include a bundled backend");
        }
    }
    build_party_media();
    // Absolute entry: relative imports then resolve against the entry's own
    // directory, which keeps `ui/` and `ui/features/` imports stable no matter
    // where cargo places the generated summary file.
    // Cargo runs the build script from the current package directory. The
    // build-script binary itself can be reused by an isolated Git checkout
    // sharing our build cache, so don't bake its checkout in with env!().
    println!("cargo:rerun-if-changed=ui/app.slint");
    let package_dir = env::current_dir().expect("locate the launcher package");
    let entry = package_dir.join("ui/app.slint");
    slint_build::compile_with_config(
        &entry,
        slint_build::CompilerConfiguration::new()
            .with_style("fluent-dark".into())
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles),
    )
    .expect("compile the Nexus launcher Slint UI");

    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("loc");
    std::fs::create_dir_all(&out).expect("create the locale output directory");
    let locales = package_dir.join("../upstream/assets/locales");
    for language in [
        "de", "en", "es", "fr", "it", "pl-PL", "pt-BR", "sv", "zh-CN", "zh-Hant",
    ] {
        let source = locales.join(format!("{language}.json"));
        println!("cargo:rerun-if-changed={}", source.display());
        let text = std::fs::read_to_string(&source)
            .unwrap_or_else(|error| panic!("read {}: {error}", source.display()));
        // The source catalogs also feed the historical launcher. Normalize only
        // our embedded copy, not its translation IDs or the contributor files.
        let catalog: std::collections::BTreeMap<String, String> = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("parse {}: {error}", source.display()));
        let mut native = std::collections::BTreeMap::new();
        for (key, value) in catalog {
            let key = key.replace("xodus_nexus", "nexus");
            let value = value.replace("Xodus Nexus", "Nexus Launcher")
                .replace("XODUS NEXUS", "NEXUS LAUNCHER");
            assert!(native.insert(key.clone(), value).is_none(), "Duplicate catalog key after normalization: {key}");
        }
        let bytes = serde_json::to_vec(&native).expect("encode embedded catalog");
        std::fs::write(out.join(format!("{language}.json")), bytes).expect("write embedded catalog");
    }
}
