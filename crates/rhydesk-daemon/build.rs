//! build.rs (tasks rk3m and rk4): the daemon joins the owner's mesh in-process
//! through rhydesk-tsnet, so its binaries load libtailscale at run time.
//! `rustc-link-arg` does not travel with a dependency (see
//! crates/rhydesk-ffi/build.rs), so this script adds the rpath that lets
//! rhydeskd and the host tests find the .so exactly where rhydesk-tsnet's build
//! script puts it.
//!
//! It also embeds the commit the daemon was built from (task rk4):
//! `rhydeskd --version` prints it beside the workspace version, so a running
//! host can be traced to its source. A build outside a git checkout (a tarball
//! export, CI without .git) reports "unknown" instead of failing the build.
//!
//! A missing .so is a cargo:warning, never a failure: cross-target `cargo check`
//! does not link, and the Windows and Android builds package the library next
//! to the app's own libraries, where no rpath is needed.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=.git/HEAD");
    // A cross build without git in the build environment (the wine Windows
    // chain) passes the commit in; inside a checkout git answers it directly.
    if let Ok(pinned) = std::env::var("RHYDESK_COMMIT") {
        if !pinned.trim().is_empty() {
            println!("cargo:rustc-env=RHYDESK_COMMIT={}", pinned.trim());
        }
    } else {
        let commit = std::process::Command::new("git")
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        println!("cargo:rustc-env=RHYDESK_COMMIT={commit}");
    }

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
