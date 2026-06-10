//! Built-in tool-call extractors. (WP7)
//!
//! Chain order is configured per model profile; first `Some` wins.

mod json_block;
mod native;
mod pythonic;
mod xml_tag;

pub use json_block::JsonBlockExtractor;
pub use native::NativeExtractor;
pub use pythonic::PythonicExtractor;
pub use xml_tag::XmlTagExtractor;

use std::sync::Arc;

use crate::extract::ToolCallExtractor;

/// Resolve profile extractor names to instances; unknown names are skipped.
/// Standard names: "native", "xml_tag", "json_block". Opt-in: "pythonic"
/// (catches `tool(arg=...)` syntax; off by default — see [`pythonic`]).
pub fn by_names(names: &[String]) -> Vec<Arc<dyn ToolCallExtractor>> {
    names
        .iter()
        .filter_map(|n| -> Option<Arc<dyn ToolCallExtractor>> {
            match n.as_str() {
                "native" => Some(Arc::new(NativeExtractor)),
                "xml_tag" => Some(Arc::new(XmlTagExtractor)),
                "json_block" => Some(Arc::new(JsonBlockExtractor)),
                "pythonic" => Some(Arc::new(PythonicExtractor)),
                _ => None,
            }
        })
        .collect()
}
