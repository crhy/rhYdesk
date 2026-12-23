//! The CI and release jobs install every system package the workspace links,
//! and docs/BUILDING.md documents the same list. The session crate links
//! libX11, libXext, libXtst, libXrandr (issue #33's refresh-rate probe),
//! libXdamage (issue #35's change tracking) and libvpx; a workflow that omits
//! one turns the `cargo test` link step red on every main push - what happened
//! when the XRandr link landed without the package (the rust-lld "unable to
//! find library -lXrandr" failure on main).

use std::fs;
use std::path::{Path, PathBuf};

const LINUX_PACKAGES: &[(&str, &str)] = &[
    ("X11", "libx11-dev"),
    ("Xdamage", "libxdamage-dev"),
    ("Xext", "libxext-dev"),
    ("Xrandr", "libxrandr-dev"),
    ("Xtst", "libxtst-dev"),
    ("vpx", "libvpx-dev"),
];

const NO_APT_PACKAGE: &[&str] = &[
    "c", "dl", "m", "pthread", "rt", "kernel32", "user32", "shell32", "crypt32", "gdi32", "d3d11",
    "dwmapi", "winmm", "ole32", "advapi32", "ws2_32", "secur32", "bcrypt", "ntdll",
];

fn workspace_root() -> PathBuf {
    let mut dir = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
    loop {
        if dir.join(".github/workflows/ci.yml").is_file() {
            return dir;
        }
        dir = dir
            .parent()
            .expect("no .github/workflows/ci.yml above the crate")
            .to_path_buf();
    }
}

fn collect_rs(dir: &Path, libs: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("read crates dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            collect_rs(&path, libs);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read .rs");
        for (idx, _) in text.match_indices("link(name = \"") {
            let rest = &text[idx + "link(name = \"".len()..];
            let end = rest.find('"').expect("unterminated link name");
            libs.push(rest[..end].to_string());
        }
    }
}

fn linked_libraries(root: &Path) -> Vec<String> {
    let mut libs = Vec::new();
    for entry in fs::read_dir(root.join("crates")).expect("read crates/") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            collect_rs(&path, &mut libs);
        }
    }
    libs.sort();
    libs.dedup();
    libs
}

fn workflow_packages(root: &Path, file: &str) -> Vec<String> {
    let text = fs::read_to_string(root.join(file)).expect("read workflow");
    let mut pkgs = Vec::new();
    for line in text.lines() {
        let Some(after) = line.split_once("apt-get install").map(|(_, rest)| rest) else {
            continue;
        };
        for tok in after.split_whitespace() {
            if tok != "-y" {
                pkgs.push(tok.to_string());
            }
        }
    }
    pkgs
}

fn building_packages(root: &Path) -> Vec<String> {
    let text = fs::read_to_string(root.join("docs/BUILDING.md")).expect("read BUILDING.md");
    let line = text
        .lines()
        .find(|l| l.contains("apt install"))
        .expect("BUILDING.md documents the apt line");
    line.split_once("apt install")
        .map(|(_, rest)| {
            rest.split_whitespace()
                .map(|t| t.to_string())
                .collect::<Vec<String>>()
        })
        .unwrap_or_default()
}

#[test]
fn ci_and_release_install_every_linked_system_package() {
    let root = workspace_root();
    let mut required: Vec<String> = Vec::new();
    for lib in linked_libraries(&root) {
        if let Some((_, pkg)) = LINUX_PACKAGES.iter().find(|(l, _)| *l == lib.as_str()) {
            required.push((*pkg).to_string());
        } else if !NO_APT_PACKAGE.contains(&lib.as_str()) {
            panic!(
                "the workspace links {lib}, which no apt package covers: add it to \
                 LINUX_PACKAGES and to the workflow apt lines"
            );
        }
    }
    required.sort();
    required.dedup();
    assert_eq!(
        required,
        vec![
            "libvpx-dev".to_string(),
            "libx11-dev".to_string(),
            "libxdamage-dev".to_string(),
            "libxext-dev".to_string(),
            "libxrandr-dev".to_string(),
            "libxtst-dev".to_string(),
        ],
        "the linked-library set changed; update the expectation"
    );

    for file in [".github/workflows/ci.yml", ".github/workflows/release.yml"] {
        let pkgs = workflow_packages(&root, file);
        for pkg in &required {
            assert!(
                pkgs.iter().any(|p| p == pkg),
                "{file} does not install {pkg}, which the workspace links"
            );
        }
    }

    let building = building_packages(&root);
    for pkg in &required {
        assert!(
            building.iter().any(|p| p == pkg),
            "docs/BUILDING.md's apt line does not list {pkg}"
        );
    }

    let doc = fs::read_to_string(root.join("docs/BUILDING.md")).expect("read BUILDING.md");
    for pkg in &required {
        assert!(
            doc.contains(&format!("`{pkg}`")),
            "docs/BUILDING.md's package table does not document {pkg}"
        );
    }
}
