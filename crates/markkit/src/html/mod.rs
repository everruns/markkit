//! HTML parsing module.
//!
//! Converts HTML input into the canonical IR.

mod dom;
mod metadata;
mod nesting;
mod page;
mod parser;
mod readability;
mod select;
mod stream;
mod urls;

pub use page::{
    Action, CssSelector, ElementView, Event, HtmlFilter, HtmlPage, NodeKey, RenderOptions, TextView,
};
pub use parser::HtmlParser;
