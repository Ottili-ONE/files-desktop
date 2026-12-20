fn main() {
    // One look on every system: the Fluent style, light or dark as the computer is set.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("the screens must compile");
}
