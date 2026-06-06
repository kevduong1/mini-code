//! SSE chunk stream -> StreamDelta normalization. (WP3)
//!
//! Includes the inline `<think>...</think>` splitter: when a model leaks
//! think tags into `content`, route the inside to `StreamDelta::Reasoning`
//! — statefully, across chunk boundaries (a tag can split mid-token).
