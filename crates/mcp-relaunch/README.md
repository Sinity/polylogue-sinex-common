# mcp-relaunch

An MCP server on standard input and output, started by an agent session,
keeps the binary it was started with. After an activation, its daemon then
speaks a newer protocol and refuses the server's requests. This crate lets
such a server replace itself with the installed program inside the client's
session. Every request is answered once, and the client is told that the
tool list may have changed. Both products serve their MCP tools through it.

A product:

1. builds a `Relaunch` from its environment with `Relaunch::from_environment(Names, variable)`,
   setting the arguments that start the server again;
2. calls `open(relaunch, continuation)` in the serving runtime, where
   `continuation` names the daemon (socket or endpoint), and serves rmcp on
   the returned standard input through `Transport::new(inner, relaunching)`;
3. calls `mark_refused(&mut result)` on a tool result the daemon refused by
   protocol, in any reply format, or `mark_refused_error(&mut error)` on an
   error reply that carries the same refusal (completion and other requests
   that answer with a JSON-RPC error), unless `Relaunching::relaunched()`: a
   server already relaunched is the installed program, so it says the daemon
   is not the installed build instead.

The server relaunches at most once. When no program is found, or the
relaunch fails, it writes the refusal. The handover is an anonymous file
(`memfd` on Linux; elsewhere an unlinked file in `Relaunch::scratch`) given
to the new image by descriptor. It holds the client's `initialize`, then the
unanswered requests in arrival order, then the bytes of an unfinished line.
No reply is admitted to the output between the last write and the exec, so a
request is either answered by the old process or handed over, never both.
