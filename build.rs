fn main() {
    // The release workflow keeps this list of function addresses, to look up crash log offsets.
    println!("cargo:rerun-if-env-changed=LC_LINK_MAP");
    if let Ok(path) = std::env::var("LC_LINK_MAP") {
        println!("cargo:rustc-link-arg-bins=/MAP:{path}");
    }
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=resources/lightcommander.ico");
    println!("cargo:rerun-if-changed=resources/lightcommander.manifest");
    embed_resource::compile("resources/app.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
