//! Every hand-written `unsafe` site in this crate must carry a SAFETY comment
//! tying its invariants to the callers that uphold them (issue #10). The
//! generated NVENC bindings (`nvenc_sys.rs`) are excluded: they are bindgen
//! output and must not be edited by hand. A site is a `unsafe { ... }` block or
//! an `unsafe fn` / `unsafe impl` definition; `type` aliases that name an
//! `unsafe extern "C" fn` are declarations, not execution sites, and are
//! skipped. Coverage means a case-insensitive "safety" in the contiguous
//! comment run immediately above the site (blank lines tolerated), or, for a
//! multi-line block, in its first two lines inside.

use std::fs;
use std::path::{Path, PathBuf};

fn is_type_alias(line: &str) -> bool {
    let mut t = line.trim_start();
    if let Some(rest) = t.strip_prefix("pub") {
        t = rest.trim_start();
    }
    if let Some(rest) = t.strip_prefix('(') {
        if let Some((_, after)) = rest.split_once(')') {
            t = after.trim_start();
        }
    }
    t.starts_with("type ") || t.starts_with("type\t")
}

fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with("//")
}

fn has_safety(text: &str) -> bool {
    text.to_lowercase().contains("safety")
}

fn audit(source: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut missing = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if is_type_alias(line) {
            continue;
        }
        let is_block = line.contains("unsafe {") || line.contains("unsafe{");
        let is_def = line.contains("unsafe fn") || line.contains("unsafe impl");
        // A definition names the function (`fn name(`); a type-alias
        // continuation writes `fn(` with no name, so it is not a site.
        let is_extern_def = line.trim_start().starts_with("unsafe extern") && line.contains("fn ");
        if !is_block && !is_def && !is_extern_def {
            continue;
        }
        // Comment run immediately above (blank lines and attributes tolerated).
        let mut covered = false;
        let mut j = i;
        let mut seen = 0;
        while j > 0 && seen < 15 {
            j -= 1;
            let prev = lines[j];
            let trimmed = prev.trim_start();
            if is_comment(prev) {
                if has_safety(prev) {
                    covered = true;
                    break;
                }
                seen += 1;
            } else if trimmed.is_empty() || trimmed.starts_with("#[") {
                continue;
            } else {
                break;
            }
        }
        // Multi-line blocks may carry the comment inside, on the first lines.
        if !covered && is_block && !line.contains('}') {
            for inside in lines.iter().skip(i + 1).take(2) {
                if has_safety(inside) {
                    covered = true;
                    break;
                }
            }
        }
        if !covered {
            missing.push((i + 1, line.trim().to_string()));
        }
    }
    missing
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read crate src") {
        let path = entry.expect("dir entry").path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            rs_files(&path, out);
        } else if name.ends_with(".rs") && name != "nvenc_sys.rs" {
            out.push(path);
        }
    }
}

/// The crates whose hand-written `unsafe` sites this audit covers (task rk3n
/// step 8): this crate and the embedded mesh client, whose Windows Winsock
/// hand-over is the newest unsafe code.
fn audited_src_dirs() -> Vec<PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    vec![manifest.join("src"), manifest.join("../rhydesk-tsnet/src")]
}

#[test]
fn every_unsafe_site_has_a_safety_comment() {
    let mut files = Vec::new();
    for src in audited_src_dirs() {
        rs_files(&src, &mut files);
    }
    let mut failures = Vec::new();
    for file in &files {
        let source = fs::read_to_string(file).expect("read source file");
        for (line, text) in audit(&source) {
            failures.push(format!(
                "{}:{}: {} (no SAFETY comment)",
                file.file_name().unwrap().to_string_lossy(),
                line,
                text
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "unsafe sites without a SAFETY comment:\n{}",
        failures.join("\n")
    );
}
