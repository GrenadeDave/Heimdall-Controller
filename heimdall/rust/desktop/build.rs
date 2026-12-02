fn main() {
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let resource = manifest.join("assets").join("heimdall.res");
    println!("cargo:rerun-if-changed=assets/heimdall.res");
    println!("cargo:rerun-if-changed=assets/heimdall.rc");
    println!("cargo:rustc-link-arg={}", resource.display());
    slint_build::compile("ui/app.slint").expect("Slint UI compiles");
}
