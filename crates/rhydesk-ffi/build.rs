use std::path::Path;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "android" {
        return;
    }
    println!("cargo:rerun-if-env-changed=RHYDESK_VPX_DIR");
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
