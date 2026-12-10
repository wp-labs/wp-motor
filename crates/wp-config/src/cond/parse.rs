//! `WarpConditionParser` now lives in the shared `wp-sink-filter` crate so the
//! same parser can be used by wp-motor and wp-reactor.
//!
//! This module is kept as a compatibility re-export; existing imports such as
//! `wp_config::cond::parse::WarpConditionParser` keep working.

pub use wp_sink_filter::WarpConditionParser;
