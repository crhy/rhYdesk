//! build.rs (task rk3m): the daemon joins the owner's mesh in-process through
//! rhydesk-tsnet, so its binaries load libtailscale at run time. `rustc-link-arg`
//! does not travel with a dependency (see crates/rhydesk-ffi/build.rs), so this
//! script adds the rpath that lets rhydeskd and the host tests find the .so
//! exactly where rhydesk-tsnet's build script puts it.
//!
//! A missing .so is a cargo:warning, never a failure: cross-target `cargo check`
//! does not link, and the Windows and Android builds package the library next
//! to the app's own libraries, where no rpath is needed.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=../rhydesk-tsnet/libtailscale.pin");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let abi = match (target_os.as_str(), target_arch.as_str()) {
        ("linux", "x86_64") => Some("x86_64-linux"),
        ("android", "aarch64") => Some("aarch64-linux-android"),
        ("android", "arm") => Some("armv7-linux-androideabi"),
        ("android", "x86_64") => Some("x86_64-linux-android"),
        _ => None,
    };
    // No libtailscale for this platform: nothing to load at run time.
    let Some(abi) = abi else {
        return;
    };

    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let dir = Path::new(&manifest_dir).join("../../build/tsnet").join(abi);
    let so = dir.join("libtailscale.so");
    if !so.is_file() {
        println!(
            "cargo:warning=rhydesk-daemon: {} is missing; run scripts/build-tsnet.sh first",
            dir.display()
        );
        return;
    }
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
}
