//! Shared document rendering and browser behavior. Products own views and routes;
//! this crate owns their frame, the shell's custom elements and the assets.
pub mod assets;
pub mod frame;
pub mod keys;
pub mod protocol;
pub mod theme;
pub mod values;

pub use command_surface::ValueState;
pub use frame::{Counterpart, Frame, Navigation, Product, View};

pub use maud::{Markup, html};
pub use protocol::{CopyForm, CopyTarget, FragmentUpdate, encode_url_component};
pub use values::value_cell;
