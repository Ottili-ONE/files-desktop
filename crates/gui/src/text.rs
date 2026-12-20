//! Words on screen come from the same translation catalogs as the command line (`ottili-files-core`).
use ottili_files_core::i18n::Lang;
use std::cell::Cell;
use std::rc::Rc;

/// The language every window reads from. Changing it and bumping `Tr.rev` re-draws all words.
pub type Shared = Rc<Cell<Lang>>;

/// Connect one window to the catalogs. Call once per window right after creating it.
#[macro_export]
macro_rules! install_text {
    ($window:expr, $lang:expr) => {{
        let tr = $window.global::<$crate::Tr>();
        let lang = $lang.clone();
        tr.on_lookup(move |key, _rev| lang.get().t(key.as_str()).into());
    }};
}

/// Tell a window that the language changed.
#[macro_export]
macro_rules! bump_text {
    ($window:expr, $rev:expr) => {{ $window.global::<$crate::Tr>().set_rev($rev); }};
}
