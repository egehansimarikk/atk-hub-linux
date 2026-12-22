fn main() {
    // Material 3 based std-widgets style; light/dark follows Palette.color-scheme.
    let config = slint_build::CompilerConfiguration::new().with_style("material".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint compilation failed");
}
