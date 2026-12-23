//! Integration tests for this crate, built as one binary.

mod answer_contract;
mod arguments;
mod authorship;
mod checks;
mod cli;
mod cli_command;
mod cli_globals;
mod deadline_policy;
mod declarations;
mod exposure;
mod protocol;
mod protocol_identity;
mod query_failure;
mod request_identity;
mod response_validation;
mod runtime;
mod shared_contract;
mod steps;
mod surfaces;
mod tiers;
mod tools;

/// The result of a `tools/call`, by the steps a product's MCP server takes.
async fn mcp_as(
    table: &command_surface::OperationTable,
    tool: &str,
    arguments: serde_json::Value,
    caller: command_surface::Caller,
) -> serde_json::Value {
    let author = caller
        .authorship()
        .map_or(command_surface::Author::UnidentifiedAgent, |a| {
            a.author.clone()
        });
    match table.parse_mcp_call_as(tool, arguments.clone(), &author) {
        Ok(request) => {
            let answer = table
                .call_as(
                    request.clone(),
                    command_surface::Via::Mcp,
                    caller,
                    command_surface::CancellationToken::new(),
                )
                .await;
            table.mcp_result(Some(&request), answer)
        }
        Err(failure) => table.mcp_refusal(&arguments, failure),
    }
}
async fn mcp(
    table: &command_surface::OperationTable,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    mcp_as(table, tool, arguments, command_surface::Caller::default()).await
}
