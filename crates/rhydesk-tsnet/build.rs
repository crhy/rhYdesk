//! build.rs (task rd58a): link the prebuilt libtailscale the crate's safe API
//! wraps. scripts/build-tsnet.sh builds one .so per target into
//! <workspace>/build/tsnet/<abi>/ from the pinned commit in
//! crates/rhydesk-tsnet/libtailscale.pin; this script points the linker at the
//! one for the target being compiled.
//!
//! A missing .so is a cargo:warning, never a failure: cross-target
//! `cargo check` (scripts/check-platforms.sh) does not link, and the Android
//! build runs scripts/build-tsnet.sh before it packages the .so into the APK.
//! Only a real link step (the host test binary, the Android .so bundle) needs
//! the file to exist.

use std::path::Path;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_libtailscale)");
    println!("cargo:rerun-if-changed=libtailscale.pin");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let abi = match (target_os.as_str(), target_arch.as_str()) {
        ("linux", "x86_64") => Some("x86_64-linux"),
        ("android", "aarch64") => Some("aarch64-linux-android"),
        ("android", "arm") => Some("armv7-linux-androideabi"),
        ("android", "x86_64") => Some("x86_64-linux-android"),
        _ => None,
    };
    let Some(abi) = abi else {
        // No libtailscale for this platform: the crate still compiles (its
        // bindings are plain extern "C"), it just has nothing to link. The
        // link step below would fail with a clear message if one is attempted.
        println!("cargo:warning=rhydesk-tsnet: no libtailscale ABI for {target_os}/{target_arch}; nothing to link");
        return;
    };

    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let dir = Path::new(&manifest_dir).join("../../build/tsnet").join(abi);
    let so = dir.join("libtailscale.so");
    println!("cargo:rerun-if-changed={}", so.display());
    // Desktop builds can use the OS mesh interface without the Go library.
    // Android must always link the real backend, even on a cold build.
    if !so.is_file() && target_os != "android" {
        println!(
            "cargo:warning=rhydesk-tsnet: {} is missing; run scripts/build-tsnet.sh first",
            dir.display()
        );
        return;
    }
    println!("cargo:rustc-cfg=has_libtailscale");
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=dylib=tailscale");
    // The host test binary loads the .so from where the build script put it;
    // the Android build packages the .so next to the app's own libraries, so
    // no rpath is needed there (the linker ignores -rpath entries it does not
    // use).
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
}
