//! Search intent, bounded validation, and the normalised query tree.
pub mod analysis;
mod ast;
mod canonical;
mod validate;
mod words;
pub use ast::*;
pub use canonical::*;
pub use validate::*;
pub use words::*;
