use std::path::Path;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    println!("cargo:rerun-if-env-changed=RHYDESK_VPX_DIR");
    let dir = std::env::var("RHYDESK_VPX_DIR").unwrap_or_default();
    if dir.is_empty() {
        // A bare `cargo check`/`clippy` for the Windows target links nothing, so
        // it needs no libvpx; the MSVC build does. The windows workflow points
        // this at vcpkg's lib dir; a local build points it at its own
        // (docs/WINDOWS.md "Building").
        return;
    }
    if !Path::new(&dir).join("vpx.lib").is_file() {
        panic!(
            "RHYDESK_VPX_DIR points at a directory without vpx.lib: set it to the \
             directory holding the MSVC-built libvpx for this ABI (vcpkg puts it in \
             <vcpkg>\\installed\\x64-windows\\lib; .github/workflows/windows.yml \
             builds the pinned 1.17.0 and checksum-verifies the source)"
        );
    }
    println!("cargo:rustc-link-search=native={dir}");
}
