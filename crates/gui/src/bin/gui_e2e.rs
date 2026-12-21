//! The headless GUI E2E driver: the real settings window, driven through its own callbacks
//! against a live Files BFF. Built only with `--features e2e`; the flows it knows, the
//! environment it reads and the record it writes are documented on `ottili_files_gui::app::e2e::run`.
fn main() { std::process::exit(ottili_files_gui::app::e2e::run()); }