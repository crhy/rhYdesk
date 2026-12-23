//! Embed the commit the daemon was built from (task rk4): `rhydeskd --version`
//! prints it beside the workspace version, so a running host can be traced to
//! its source. A build outside a git checkout (a tarball export, CI without
//! .git) reports "unknown" instead of failing the build.
fn main() {
    println!("cargo:rerun-if-changed=.git/HEAD");
    // A cross build without git in the build environment (the wine Windows
    // chain) passes the commit in; inside a checkout git answers it directly.
    if let Ok(pinned) = std::env::var("RHYDESK_COMMIT") {
        if !pinned.trim().is_empty() {
            println!("cargo:rustc-env=RHYDESK_COMMIT={}", pinned.trim());
            return;
        }
    }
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
