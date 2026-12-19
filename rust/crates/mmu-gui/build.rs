use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn main() {
    // Стиль Fluent сам подстраивается под светлую или тёмную тему Windows
    let translations = write_translations();
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations(translations)
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI");
    windows_resources();
}

/// Значок и сведения о программе внутри .exe: их показывают Проводник, ярлыки, «Установка программ»
/// и значок файлов .mrpack (в реестре — «ModUpdater-rs.exe,0»).
fn windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=icon.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("icon.ico")
        .set("ProductName", "Minecraft Mod Updater")
        .set("FileDescription", "Minecraft Mod Updater")
        .set("CompanyName", "TheMrEvgen")
        .set("LegalCopyright", "MIT License");
    res.compile().expect("значок и сведения о программе (rc.exe из Windows SDK)");
}

/// Словари locales/*.json (те же, что у Rust-части) → OUT_DIR/translations/<язык>/LC_MESSAGES/mmu-gui.po.
fn write_translations() -> PathBuf {
    let locales = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
    println!("cargo:rerun-if-changed={}", locales.display());
    let root = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("translations");
    for entry in std::fs::read_dir(&locales).expect("locales") {
        let path = entry.expect("locales").path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        let language = path.file_stem().expect("имя файла").to_string_lossy().to_string();
        let text = std::fs::read_to_string(&path).expect("словарь");
        let catalog: BTreeMap<String, String> = serde_json::from_str(&text).expect("словарь JSON");
        let mut po = String::from("msgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n\"Plural-Forms: nplurals=2; plural=(n != 1);\\n\"\n\n");
        for (source, translated) in catalog.iter().filter(|(k, v)| !k.starts_with('@') && !v.is_empty()) {
            po.push_str(&format!("msgid \"{}\"\nmsgstr \"{}\"\n\n", escape(source), escape(translated)));
        }
        let dir = root.join(&language).join("LC_MESSAGES");
        std::fs::create_dir_all(&dir).expect("папка переводов");
        std::fs::write(dir.join("mmu-gui.po"), po).expect("файл перевода");
    }
    root
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t").replace('\r', "\\r")
}
