//! Windows only: let one program be both a double-click app and a terminal command.
//!
//! The manifest tells newer versions of Windows not to open a black window on a double-click. Older
//! ones ignore that line, and `main.rs` closes the window itself.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/cutloop.manifest");
    let is = |k: &str, v: &str| std::env::var(k).is_ok_and(|x| x == v);
    if is("CARGO_CFG_TARGET_OS", "windows") && is("CARGO_CFG_TARGET_ENV", "msvc") {
        let m = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets/cutloop.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", m.display());
    }
}
