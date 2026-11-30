fn main() {
    println!("cargo:rerun-if-changed=boards/maix-dock.x");
    println!("cargo:rerun-if-changed=boards/maix-dock-xip.x");
    println!("cargo:rerun-if-env-changed=K210_XIP_SPECTRUM");
    if std::env::var("TARGET").is_ok_and(|target| target == "riscv64imac-unknown-none-elf") {
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        if std::env::var("K210_XIP_SPECTRUM").as_deref() == Ok("1") {
            println!("cargo:rustc-link-arg-examples=-T{root}/boards/maix-dock-xip.x");
        } else {
            println!("cargo:rustc-link-arg-examples=-T{root}/boards/maix-dock.x");
        }
    }
}
