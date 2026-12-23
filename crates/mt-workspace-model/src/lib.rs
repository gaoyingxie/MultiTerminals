//! Pure workspace-model algorithms ported from the TypeScript renderer.
//!
//! Zero Tauri / GPUI dependencies on purpose so the model can be tested under
//! plain `cargo test -p mt-workspace-model` and shared by the GPUI shell later.

pub mod file_links;
pub mod layout;
pub mod logical_lines;
pub mod notify_policy;
pub mod paste;
pub mod reorder;
pub mod tab_width;
pub mod workspaces;

mod utf16;

/// Lazily compiled static regex with fallible initialization.
pub(crate) struct StaticRegex(std::sync::LazyLock<Option<regex::Regex>>);

impl StaticRegex {
    pub(crate) const fn new(init: fn() -> Option<regex::Regex>) -> Self {
        Self(std::sync::LazyLock::new(init))
    }

    pub(crate) fn is_match(&self, text: &str) -> bool {
        self.0.as_ref().is_some_and(|re| re.is_match(text))
    }

    pub(crate) fn captures<'t>(&self, text: &'t str) -> Option<regex::Captures<'t>> {
        self.0.as_ref()?.captures(text)
    }

    pub(crate) fn find_iter<'a>(&'a self, text: &'a str) -> impl Iterator<Item = regex::Match<'a>> + 'a {
        self.0.as_ref().into_iter().flat_map(move |re| re.find_iter(text))
    }

    pub(crate) fn captures_iter<'a>(&'a self, text: &'a str) -> impl Iterator<Item = regex::Captures<'a>> + 'a {
        self.0.as_ref().into_iter().flat_map(move |re| re.captures_iter(text))
    }

    #[cfg(test)]
    pub(crate) fn is_compiled(&self) -> bool {
        self.0.is_some()
    }
}
