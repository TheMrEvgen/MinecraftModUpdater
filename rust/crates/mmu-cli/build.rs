//! Значок и сведения о программе внутри mmu.exe — тот же значок, что у окна.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=../mmu-gui/icon.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../mmu-gui/icon.ico")
        .set("ProductName", "Minecraft Mod Updater")
        .set("FileDescription", "Minecraft Mod Updater — консольная версия")
        .set("CompanyName", "TheMrEvgen")
        .set("LegalCopyright", "MIT License");
    res.compile().expect("значок и сведения о программе (rc.exe из Windows SDK)");
}
