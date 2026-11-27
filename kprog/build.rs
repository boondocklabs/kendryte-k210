use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

const LOADER_SHA256: &str = "8b24209024e49779dd08e0afce4def294f6e42c0ac8410ab1e57d28c9b64c0a3";

fn main() {
    println!("cargo:rerun-if-changed=assets/maix_dock_flash_loader.elf");
    let crate_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"));
    let bundled = fs::read(crate_dir.join("assets/maix_dock_flash_loader.elf"))
        .expect("bundled SRAM flash loader ELF");
    assert_eq!(
        format!("{:x}", Sha256::digest(&bundled)),
        LOADER_SHA256,
        "bundled flash loader checksum changed; review and update build.rs and assets/README.md"
    );
}
