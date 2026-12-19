//! Build-time admission gate; runtime inputs cannot enable scoped cleanup.
#[cfg(all(feature = "synthetic-cleanup-tests", not(debug_assertions)))]
compile_error!(
    "synthetic-cleanup-tests requires debug assertions and must not be used for release builds"
);

pub(super) const ENABLED: bool = cfg!(all(feature = "synthetic-cleanup-tests", debug_assertions));
