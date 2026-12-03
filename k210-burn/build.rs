fn main() {
    if std::env::var("TARGET").as_deref() == Ok("riscv64imac-unknown-none-elf") {
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-examples=-T{root}/../k210-hal/boards/maix-dock.x");
    }
}
