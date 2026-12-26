fn main() {
    println!("cargo:rerun-if-changed=assets");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon_with_id("assets/icon.ico", "1")
            .set_manifest_file("assets/app.manifest")
            .set("ProductName", "ExplorerRust")
            .set("FileDescription", "ExplorerRust")
            .compile()
            .expect("could not embed the icon and manifest");
    }
}
