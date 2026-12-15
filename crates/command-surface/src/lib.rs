//! One typed set of operation declarations drives the command line, socket, HTTP
//! and MCP,
//! and one answer contract travels on all of them.
//!
//! Products own operations, authentication, durable transactions and rendered
//! views. The declarations hold the operations, schemas, rendering and MCP
//! grouping. A runtime table binds real handlers to them; every
//! transport calls the same bound handlers. The answer envelope, failures, value states and
//! caller identity are the shared vocabulary both products answer in.

#[cfg(feature = "runtime")]
mod arguments;
mod authorship;
mod envelope;
mod event;
mod failure;
#[cfg(feature = "runtime")]
pub mod line;
#[cfg(feature = "runtime")]
mod operation;
#[cfg(feature = "runtime")]
mod protocol_identity;
mod status;
mod step_report;
#[cfg(feature = "runtime")]
mod steps;
#[cfg(feature = "runtime")]
mod tools;
#[cfg(feature = "runtime")]
mod transport;
mod values;

#[cfg(feature = "runtime")]
pub use arguments::{CliArgument, ParsedCommand, ValueKind, arguments_from_schema};
pub use authorship::*;
pub use envelope::*;
pub use event::*;
pub use failure::*;
#[cfg(feature = "runtime")]
pub use operation::*;
#[cfg(feature = "runtime")]
pub use protocol_identity::schema_shape;
pub use query_language::coverage::CoverageState;
pub use schemars::JsonSchema;
pub use status::*;
pub use step_report::*;
#[cfg(feature = "runtime")]
pub use steps::{LineOption, StepDeclaration, StepDeclarations};
#[cfg(feature = "runtime")]
pub use tokio_util::sync::CancellationToken;
#[cfg(feature = "runtime")]
pub use tools::{DERIVED_REQUEST, RenderedAnswer, ToolText, mcp_tool_result};
#[cfg(feature = "runtime")]
pub use transport::*;
pub use values::*;
