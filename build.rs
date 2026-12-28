fn main() {
    println!("cargo:rerun-if-changed=assets/mic.ico");
    println!("cargo:rerun-if-changed=assets/muted.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/mic.ico")
        .set_icon_with_id("assets/muted.ico", "2")
        .set("FileDescription", "Wireless Mic")
        .set("ProductName", "Wireless Mic")
        .compile_for("mic-panel")
        .expect("Windows SDK resource compiler required");
}
