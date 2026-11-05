fn main() {
    println!("cargo:rerun-if-changed=boards/maix-dock.x");
    if std::env::var("TARGET").is_ok_and(|target| target == "riscv64imac-unknown-none-elf") {
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-examples=-T{root}/boards/maix-dock.x");
    }
}
