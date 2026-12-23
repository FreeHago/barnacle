//! Texts in two languages. The language is chosen at build time: Ukrainian by default,
//! English with `--features english`. Both variants stand side by side, so neither is forgotten.

/// A ready text: `tr!("українською", "in English")`.
#[cfg(not(feature = "english"))]
#[macro_export]
macro_rules! tr {
    ($uk:literal, $en:literal) => {
        $uk
    };
}
#[cfg(feature = "english")]
#[macro_export]
macro_rules! tr {
    ($uk:literal, $en:literal) => {
        $en
    };
}

/// The same as `format!`, with a template for each language.
#[cfg(not(feature = "english"))]
#[macro_export]
macro_rules! trf {
    ($uk:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        format!($uk $(, $arg)*)
    };
}
#[cfg(feature = "english")]
#[macro_export]
macro_rules! trf {
    ($uk:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        format!($en $(, $arg)*)
    };
}
