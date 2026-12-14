// memory.x comes from embassy-stm32 (feature "memory-x") for the chosen chip;
// cortex-m-rt's link.x pulls it in.
fn main() {
    let f103 = std::env::var_os("CARGO_FEATURE_F103").is_some();
    let f411 = std::env::var_os("CARGO_FEATURE_F411").is_some();
    if f103 == f411 {
        panic!("pick exactly one board: --features f103 or --features f411");
    }
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rustc-link-arg-bins=--nmagic");
}
