//! Gives the program its icon and its name in Task Manager.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("FileDescription", "Whisperer")
        .set("ProductName", "Whisperer")
        .set("LegalCopyright", "Copyright (c) 2026 Phuc To")
        .compile()
        .expect("could not add the icon to the program");
}
