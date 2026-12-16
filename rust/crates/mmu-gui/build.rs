fn main() {
    // Стиль Fluent сам подстраивается под светлую или тёмную тему Windows
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI");
}
