fn main() {
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=resources/lightcommander.ico");
    println!("cargo:rerun-if-changed=resources/lightcommander.manifest");
    embed_resource::compile("resources/app.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
