fn main() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../k210-hal/boards/maix-dock.x");
    println!("cargo:rerun-if-changed={}", script.display());
    if std::env::var("TARGET").is_ok_and(|target| target == "riscv64imac-unknown-none-elf") {
        println!("cargo:rustc-link-arg-examples=-T{}", script.display());
    }
}
