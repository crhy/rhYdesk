//! build.rs (task rd58b): two link steps this crate's dependencies can't do
//! from their own build scripts.
//!
//! The Android bridge links libvpx statically (the session crate's vpx
//! bindings), so the linker must be pointed at the per-ABI libvpx.a
//! app/scripts/build-android-libs.sh builds; unlike the libvpx search path,
//! `rustc-link-arg` does not travel with a dependency: only the link search
//! path and the library itself do. The binaries this crate produces - the
//! host test binary and the desktop cdylib - load libtailscale through
//! rhydesk-tsnet, whose build script points the linker at the pinned .so, so
//! this script adds the rpath that lets the final binaries find the .so at run
//! time, exactly where rhydesk-tsnet's build script puts it.
//!
//! As there, a missing .so is a cargo:warning, never a failure: cross-target
//! `cargo check` does not link, and the Android build packages the .so next
//! to the app's own libraries (app/scripts/build-android-libs.sh), where no
//! rpath is needed. The libvpx directory is different: the Android link step
//! really needs it, so a missing libvpx.a fails here.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=../rhydesk-tsnet/libtailscale.pin");
    println!("cargo:rerun-if-env-changed=RHYDESK_VPX_DIR");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_os == "android" {
        let dir = std::env::var("RHYDESK_VPX_DIR").unwrap_or_default();
        if !Path::new(&dir).join("libvpx.a").is_file() {
            panic!(
                "the Android bridge links libvpx statically: set RHYDESK_VPX_DIR to the \
                 directory holding libvpx.a for this ABI; app/scripts/build-android-libs.sh \
                 builds it"
            );
        }
        println!("cargo:rustc-link-search=native={dir}");
    }

    let abi = match (target_os.as_str(), target_arch.as_str()) {
        ("linux", "x86_64") => Some("x86_64-linux"),
        ("android", "aarch64") => Some("aarch64-linux-android"),
        ("android", "arm") => Some("armv7-linux-androideabi"),
        ("android", "x86_64") => Some("x86_64-linux-android"),
        _ => None,
    };
    // No libtailscale for this platform: there is no embedded mesh here
    // either (rhydesk-tsnet's stubs report the gap), so there is no rpath to
    // add.
    let Some(abi) = abi else {
        return;
    };

    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let dir = Path::new(&manifest_dir).join("../../build/tsnet").join(abi);
    let so = dir.join("libtailscale.so");
    // The library may be built after this crate was: link again when it appears.
    println!("cargo:rerun-if-changed={}", so.display());
    if !so.is_file() {
        println!(
            "cargo:warning=rhydesk-ffi: {} is missing; run scripts/build-tsnet.sh first",
            dir.display()
        );
        return;
    }
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
}
