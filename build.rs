fn main() {
    #[cfg(windows)]
    {
        winresource::WindowsResource::new()
            .set("ProductName", "pbcleaner")
            .set("FileDescription", "pbcleaner — developer cache inventory")
            .set_manifest_file("app.manifest")
            .compile()
            .expect("Windows resources could not be compiled");
        println!("cargo:rerun-if-changed=app.manifest");
    }
}
