//! Skills and MCP pure helpers: slug/frontmatter handling, scope filtering,
//! argv parsing/quoting, MCP presets, JSON import/redaction, form validation,
//! and secret masking.

mod mcp;
mod skills;
#[cfg(test)]
mod tests;

pub use mcp::*;
pub use skills::*;
