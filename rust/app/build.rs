fn main() {
    slint_build::compile("ui/main.slint").expect("arayüz derlenmeli");
    println!("cargo:rerun-if-changed=lang");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        let mut resource = winresource::WindowsResource::new();
        resource
            .set_icon("assets/icon.ico")
            .set("ProductName", "DeepNode Download Manager")
            .set("FileDescription", "DeepNode Download Manager")
            .set("CompanyName", "DeepNode Studios")
            .set("LegalCopyright", "DeepNode Studios")
            .set_manifest(include_str!("app.manifest"));
        resource.compile().expect("Windows kaynakları");
    }
}
