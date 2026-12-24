//! How Polylogue and Sinex write what they refer to.
//!
//! - [`Object`]: the global form `<product>:<kind>/<id>`, which names one
//!   whole object of one product in either of them.
//! - [`local`]: the forms and escapes of a product's own stored references.
//!
//! The crate's README states the design.

mod escape;
pub mod local;
mod object;

pub use object::{Object, ObjectError, Product};
