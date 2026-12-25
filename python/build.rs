fn main() {
    // Cargo tests on macOS may need a framework install. Some standalone
    // interpreters report an empty prefix, which would emit an invalid rpath.
    if pyo3_build_config::get()
        .python_framework_prefix()
        .is_some_and(|prefix| !prefix.is_empty())
    {
        pyo3_build_config::add_python_framework_link_args();
    }
}
