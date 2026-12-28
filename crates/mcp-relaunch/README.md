# mcp-relaunch

An MCP server on standard input and output, started by an agent session,
keeps the binary it was started with. After an activation, its daemon then
speaks a newer protocol and refuses the server's requests. This crate lets
such a server replace itself, inside the client's session, with the installed
program: the product's program on its `PATH`, or `<PREFIX>_MCP_COMMAND`. Every request is answered once, and the client is told that the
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
   that answer with a JSON-RPC error), unless
   `Relaunching::is_installed_program()`, asked at that refusal: such a
   server was relaunched as the program still installed, so it says the
   daemon is not the installed build instead.

A relaunched server relaunches again once the program it finds is another
file, so a session outlives any number of activations and cannot loop. A
custom launcher that stays the same file while it starts newer programs is
followed only the first time; replace the launcher with each installation,
or reconnect the client. When no program is found, or the
relaunch fails, it writes the refusal. The handover is an anonymous file
(`memfd` on Linux; elsewhere an unlinked file in `Relaunch::scratch`) given
to the new image by descriptor. It holds the client's `initialize`, then the
unanswered requests in arrival order, then the bytes of an unfinished line.
No reply is admitted to the output between the last write and the exec, so a
request is either answered by the old process or handed over, never both. A
request counts as answered once its reply is written. The reader takes at most
one line per read and only while it holds the session, which the relaunch takes
first, so no input byte is lost.

The new process replays the client's handshake and replaces the second reply to
it with a tool-list notification. If it cannot read what was handed over it
fails to start, so the client reports a stopped server rather than waiting.
