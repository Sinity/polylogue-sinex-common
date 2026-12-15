//! Checks of an operation table and of the authorship rules, shared by these tests.
use command_surface::{
    AgentSession, Author, Authorship, CallerEvidence, Harness, HookIdentity, OperationDeclarations,
    OperationKind, Via,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// `tools-generated`: `tools/list` is the grouping of the table by access
/// tier. Every request row naming a tool is offered by exactly that tool and
/// every tool of higher access; request rows without MCP exposure, streams
/// and local rows are absent from tools; each tool is read-only exactly when
/// its tier is read; and every declared tool holds a row of its own.
pub fn tools_generated(table: &OperationDeclarations) -> Result<(), String> {
    let full = |tool: &str| format!("{}_{tool}", table.product());
    let mut reached: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for tool in table.mcp_tools() {
        let name = tool["name"]
            .as_str()
            .ok_or("a tool has no name")?
            .to_owned();
        let family = table
            .tools()
            .iter()
            .find(|family| full(&family.name) == name)
            .ok_or_else(|| format!("{name} is not a declared tool"))?;
        if (tool["annotations"]["readOnlyHint"] == Value::Bool(true))
            != (family.access == command_surface::Access::Read)
        {
            return Err(format!("{name}'s read-only hint does not match its tier"));
        }
        let rows = tool["inputSchema"]["properties"]["operation"]["enum"]
            .as_array()
            .ok_or_else(|| format!("{name} names no operations"))?;
        for row in rows {
            let row = row.as_str().ok_or("a row name is not text")?;
            table
                .spec_named(row)
                .ok_or_else(|| format!("{name} offers {row}, which the table does not have"))?;
            reached
                .entry(row.to_owned())
                .or_default()
                .push(name.clone());
        }
    }
    for description in table.descriptions() {
        let spec = &description.spec;
        let mut expected: Vec<String> = match &spec.kind {
            OperationKind::Request { tool: Some(home) } => {
                let home_access = table
                    .tools()
                    .iter()
                    .find(|family| &family.name == home)
                    .ok_or_else(|| format!("{} names undeclared tool {home}", spec.name))?
                    .access;
                table
                    .tools()
                    .iter()
                    .filter(|family| &family.name == home || family.access > home_access)
                    .map(|family| full(&family.name))
                    .collect()
            }
            _ => vec![],
        };
        let mut offered = reached.remove(&spec.name).unwrap_or_default();
        expected.sort();
        offered.sort();
        if offered != expected {
            return Err(format!(
                "{} is offered by {offered:?}, not by {expected:?}",
                spec.name
            ));
        }
    }
    for declared in table.tools() {
        if !table
            .descriptions()
            .iter()
            .any(|d| d.spec.tool() == Some(declared.name.as_str()))
        {
            return Err(format!("tool {} holds no row", declared.name));
        }
    }
    Ok(())
}

/// One caller fixture of `id-one`: what the transport observed, how the
/// request came, the hook identity the product's spool holds, and the
/// author both products must compute.
#[derive(Clone, Debug)]
pub struct AuthorCase {
    pub name: &'static str,
    pub evidence: CallerEvidence,
    pub via: Via,
    pub hook: Option<HookIdentity>,
    pub author: Author,
}

fn harness(name: &str) -> Harness {
    Harness::new(name).expect("fixture harness names are valid")
}
fn session(harness_name: &str, native: &str) -> AgentSession {
    AgentSession::new(harness(harness_name), native).expect("fixture sessions are valid")
}

/// The shared caller fixtures, synthetic, covering every rule of `author_of`.
pub fn author_cases() -> Vec<AuthorCase> {
    let blank = CallerEvidence::default();
    let terminal = CallerEvidence {
        controlling_terminal: true,
        ..blank.clone()
    };
    let in_harness = CallerEvidence {
        harness: Some(harness("claude-code")),
        session: Some(session("claude-code", "main")),
        harness_pid: Some(42),
        tool_call_id: Some("call-1".into()),
        controlling_terminal: true,
        ..blank.clone()
    };
    let hook = HookIdentity {
        harness_pid: 42,
        tool_call_id: Some("call-1".into()),
        session: session("claude-code", "resumed"),
        agent_id: Some("worker".into()),
        tool_command: Some("make check".into()),
    };
    let by_command = CallerEvidence {
        tool_call_id: None,
        tool_command: Some("make check".into()),
        ..in_harness.clone()
    };
    let shared = CallerEvidence {
        harness: Some(harness("codex")),
        session: Some(session("codex", "server-start")),
        harness_pid: Some(7),
        tool_call_id: Some("call-9".into()),
        shared_server: true,
        ..blank.clone()
    };
    let server_hook = HookIdentity {
        harness_pid: 7,
        tool_call_id: None,
        session: session("codex", "server-start"),
        agent_id: None,
        tool_command: None,
    };
    let case =
        |name, evidence: &CallerEvidence, via, hook: Option<&HookIdentity>, author| AuthorCase {
            name,
            evidence: evidence.clone(),
            via,
            hook: hook.cloned(),
            author,
        };
    let mut cases = vec![
        case(
            "plain cli is unattributed",
            &blank,
            Via::Cli,
            None,
            Author::Unattributed,
        ),
        case(
            "terminal without a harness is the operator",
            &terminal,
            Via::Cli,
            None,
            Author::Operator,
        ),
        case(
            "mcp without identity is an unidentified agent",
            &blank,
            Via::Mcp,
            None,
            Author::UnidentifiedAgent,
        ),
        case(
            "mcp from a terminal is still an agent",
            &terminal,
            Via::Mcp,
            None,
            Author::UnidentifiedAgent,
        ),
        case(
            "a cgroup unit names a script",
            &CallerEvidence {
                unit: Some("worker.service".into()),
                ..blank.clone()
            },
            Via::Cli,
            None,
            Author::Script("worker.service".into()),
        ),
        case(
            "a harness without a session is that harness",
            &CallerEvidence {
                harness: Some(harness("gemini-cli")),
                controlling_terminal: true,
                ..blank.clone()
            },
            Via::Cli,
            None,
            Author::AgentOfHarness(harness("gemini-cli")),
        ),
        case(
            "a harness session is that agent",
            &in_harness,
            Via::Cli,
            None,
            Author::Agent(session("claude-code", "main")),
        ),
        case(
            "a matching hook names its subagent",
            &in_harness,
            Via::Mcp,
            Some(&hook),
            Author::Agent(session("claude-code", "agent-worker")),
        ),
        case(
            "a caller with no tool-call ID matches its call by command",
            &by_command,
            Via::Cli,
            Some(&hook),
            Author::Agent(session("claude-code", "agent-worker")),
        ),
        case(
            "a hook for another command is ignored",
            &by_command,
            Via::Cli,
            Some(&HookIdentity {
                tool_command: Some("make test".into()),
                ..hook.clone()
            }),
            Author::Agent(session("claude-code", "main")),
        ),
        case(
            "a caller with no tool command matches no per-call hook",
            &CallerEvidence {
                tool_command: None,
                ..by_command.clone()
            },
            Via::Cli,
            Some(&HookIdentity {
                tool_command: None,
                ..hook.clone()
            }),
            Author::Agent(session("claude-code", "main")),
        ),
        case(
            "a hook for another tool call is ignored",
            &in_harness,
            Via::Mcp,
            Some(&HookIdentity {
                tool_call_id: Some("other".into()),
                ..hook.clone()
            }),
            Author::Agent(session("claude-code", "main")),
        ),
        case(
            "a session-wide hook names its session",
            &in_harness,
            Via::Mcp,
            Some(&HookIdentity {
                tool_call_id: None,
                agent_id: None,
                ..hook.clone()
            }),
            Author::Agent(session("claude-code", "resumed")),
        ),
        case(
            "a hook of another harness process is ignored",
            &in_harness,
            Via::Mcp,
            Some(&HookIdentity {
                harness_pid: 43,
                ..hook.clone()
            }),
            Author::Agent(session("claude-code", "main")),
        ),
        case(
            "several harnesses and no ancestor are unattributed",
            &CallerEvidence {
                ambiguous_harness: true,
                controlling_terminal: true,
                unit: Some("shell.scope".into()),
                ..blank.clone()
            },
            Via::Cli,
            None,
            Author::Unattributed,
        ),
        case(
            "a shared server never lends its start-up session",
            &shared,
            Via::Mcp,
            None,
            Author::AgentOfHarness(harness("codex")),
        ),
        case(
            "a shared server's session-wide hook does not name its calls",
            &shared,
            Via::Mcp,
            Some(&server_hook),
            Author::AgentOfHarness(harness("codex")),
        ),
        case(
            "a shared server's per-call hook names that call's session",
            &shared,
            Via::Mcp,
            Some(&HookIdentity {
                tool_call_id: Some("call-9".into()),
                session: session("codex", "thread-9"),
                ..server_hook.clone()
            }),
            Author::Agent(session("codex", "thread-9")),
        ),
        case(
            "a shared server's call names its own session",
            &CallerEvidence {
                call_session: Some(session("codex", "thread-7")),
                ..shared.clone()
            },
            Via::Mcp,
            None,
            Author::Agent(session("codex", "thread-7")),
        ),
        case(
            "a dedicated server's call identity wins over its start-up session",
            &CallerEvidence {
                call_session: Some(session("claude-code", "other")),
                ..in_harness.clone()
            },
            Via::Mcp,
            None,
            Author::Agent(session("claude-code", "other")),
        ),
    ];
    // Web, extension and desktop follow the calling process the same way.
    let browser = CallerEvidence {
        process_identified: true,
        unit: Some("browser.scope".into()),
        ..blank.clone()
    };
    for (via, names) in [
        (
            Via::Web,
            [
                "a web caller in a harness session is that agent",
                "a web caller's matching hook names its subagent",
                "a web caller under a harness without a session is that harness",
                "an identified web caller without a harness is the operator",
                "a web caller nobody identified is unattributed",
                "a web caller nobody identified is no script either",
                "a web caller with several harnesses and no ancestor is unattributed",
            ],
        ),
        (
            Via::Extension,
            [
                "an extension caller in a harness session is that agent",
                "an extension caller's matching hook names its subagent",
                "an extension caller under a harness without a session is that harness",
                "an identified extension caller without a harness is the operator",
                "an extension caller nobody identified is unattributed",
                "an extension caller nobody identified is no script either",
                "an extension caller with several harnesses and no ancestor is unattributed",
            ],
        ),
        (
            Via::Desktop,
            [
                "a desktop caller in a harness session is that agent",
                "a desktop caller's matching hook names its subagent",
                "a desktop caller under a harness without a session is that harness",
                "an identified desktop caller without a harness is the operator",
                "a desktop caller nobody identified is unattributed",
                "a desktop caller nobody identified is no script either",
                "a desktop caller with several harnesses and no ancestor is unattributed",
            ],
        ),
    ] {
        let [
            agent,
            subagent,
            harness_only,
            operator,
            unknown,
            unit_only,
            several,
        ] = names;
        cases.extend([
            case(
                agent,
                &CallerEvidence {
                    process_identified: true,
                    ..in_harness.clone()
                },
                via,
                None,
                Author::Agent(session("claude-code", "main")),
            ),
            case(
                subagent,
                &CallerEvidence {
                    process_identified: true,
                    ..in_harness.clone()
                },
                via,
                Some(&hook),
                Author::Agent(session("claude-code", "agent-worker")),
            ),
            case(
                harness_only,
                &CallerEvidence {
                    harness: Some(harness("gemini-cli")),
                    ..browser.clone()
                },
                via,
                None,
                Author::AgentOfHarness(harness("gemini-cli")),
            ),
            case(operator, &browser, via, None, Author::Operator),
            case(unknown, &blank, via, None, Author::Unattributed),
            case(
                unit_only,
                &CallerEvidence {
                    unit: Some("worker.service".into()),
                    ..blank.clone()
                },
                via,
                None,
                Author::Unattributed,
            ),
            case(
                several,
                &CallerEvidence {
                    ambiguous_harness: true,
                    ..browser.clone()
                },
                via,
                None,
                Author::Unattributed,
            ),
        ]);
    }
    cases
}

/// `id-one`: `compute` gives every shared caller fixture its author. Each
/// product runs this with the function its transports call, which is
/// `author_of` itself once it has adopted it.
pub fn id_one(
    compute: impl Fn(&CallerEvidence, Via, Option<&HookIdentity>) -> Authorship,
) -> Result<(), String> {
    for case in author_cases() {
        let computed = compute(&case.evidence, case.via, case.hook.as_ref());
        if computed.author != case.author || computed.via != case.via {
            return Err(format!(
                "{}: computed {} via {:?}, expected {}",
                case.name, computed.author, computed.via, case.author
            ));
        }
    }
    Ok(())
}

/// `tools-list-within`: the MCP `tools/list` result of `table`, as compact
/// JSON, is at most `max_bytes`. A product passes the budget its harnesses
/// can afford in every session.
pub fn tools_list_within(table: &OperationDeclarations, max_bytes: usize) -> Result<(), String> {
    let bytes = serde_json::to_vec(&serde_json::json!({ "tools": table.mcp_tools() }))
        .expect("tool lists serialize")
        .len();
    if bytes > max_bytes {
        return Err(format!("tools/list is {bytes} bytes, over {max_bytes}"));
    }
    Ok(())
}
