use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_embedded_wsl_bridge)");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let out_bin = out_dir.join("wsl-bridge-embedded.bin");

    let candidates = [
        manifest_dir.join("dist").join("wsl-bridge.exe"),
        manifest_dir.join("vendor").join("wsl-bridge").join("dist").join("wsl-bridge.exe"),
    ];
    for c in &candidates {
        println!("cargo:rerun-if-changed={}", c.display());
    }

    if let Some(found) = candidates.iter().find(|p| p.is_file()) {
        fs::copy(found, &out_bin).expect("failed to copy embedded wsl-bridge.exe to OUT_DIR");
        println!("cargo:rustc-cfg=has_embedded_wsl_bridge");
    } else {
        fs::write(&out_bin, &[]).expect("failed to write empty wsl-bridge placeholder");
    }
}
