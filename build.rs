use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_embedded_wsl_bridge)");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let out_bin = out_dir.join("wsl-bridge-embedded.bin");

    let m_str = manifest_dir.to_string_lossy();
    if m_str.starts_with("/mnt/") && out_dir.starts_with(&manifest_dir) {
        println!(
            "cargo:warning=Detected NTFS repo-local ./target build under WSL; use './scripts/build-cross.sh --test-only' or export CARGO_TARGET_DIR=~/.cache/dropbear-win/target to keep a single build cache."
        );
    }

    let candidates = [
        manifest_dir.join("dist").join("wsl-bridge.exe"),
        manifest_dir.join("vendor").join("wsl-bridge").join("dist").join("wsl-bridge.exe"),
    ];
    for c in &candidates {
        println!("cargo:rerun-if-changed={}", c.display());
    }

    let is_windows_target = env::var("CARGO_CFG_TARGET_OS")
        .map(|v| v == "windows")
        .unwrap_or(false);
    if is_windows_target {
        if let Some(found) = candidates.iter().find(|p| p.is_file()) {
            fs::copy(found, &out_bin).expect("failed to copy embedded wsl-bridge.exe to OUT_DIR");
            println!("cargo:rustc-cfg=has_embedded_wsl_bridge");
            return;
        }
    }
    fs::write(&out_bin, &[]).expect("failed to write empty wsl-bridge placeholder");
}
