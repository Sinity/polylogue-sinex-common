//! An MCP server on standard input and output that the product's daemon
//! finds older than itself replaces itself with the installed program,
//! inside the session its client already holds. A process keeps the binary
//! it was started with, so an agent session's MCP server outlives an
//! activation, and the daemon refuses its requests by their protocol.
//! Instead of writing that refusal, the server stops admitting replies to
//! its output once every reply already admitted is written (a later one is
//! not written, and its request is handed over), then executes the program
//! its environment names now (the product's program on its `PATH`, or
//! `<PREFIX>_MCP_COMMAND`), keeping its standard input and output, and hands
//! the new process what continues the session through an inherited
//! anonymous file. Unanswered requests keep their original bytes, including
//! inline protocol metadata. If the client initialized the session, its
//! handshake is replayed first and the duplicate reply replaced with a
//! tool-list notification. A relaunched server relaunches again only once
//! the program its environment names is another file: a server that cannot
//! relaunch writes the refusal, and one relaunched as the program that is
//! still installed says so in its own words
//! ([`Relaunching::is_installed_program`]). A custom launcher that stays the
//! same file while what it starts changes counts as the same program. A relaunched process that cannot read what
//! was handed over fails to start ([`open`]), so the client reports a
//! stopped server rather than waiting on its requests.
//!
//! The product's handler marks a refused reply with [`mark_refused`] (a
//! tool result, in any reply format) or [`mark_refused_error`] (an error
//! reply), and serves through [`Transport`], which relaunches when
//! it writes a marked reply.
//!
//! So that no input byte is lost, the reader hands rmcp at most one line
//! per read, reads the descriptor only while holding the session, and the
//! relaunch takes the session before it executes. A request counts as
//! answered once its reply is written, not when it is handed over.
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read as _, Seek as _, Write};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, ReadBuf};

/// The environment variables of one product's relaunch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Names {
    /// The program a relaunch looks for on `PATH`, such as `polylogue`.
    pub program: &'static str,
    /// `<PREFIX>_MCP_COMMAND`: the program that starts the MCP server.
    pub command: &'static str,
    /// The variable naming the inherited file descriptor.
    pub handover: &'static str,
    /// `<PREFIX>_MCP_RELAUNCHED`: what the previous process continued
    /// ([`Relaunching::continuation`]).
    pub relaunched: &'static str,
}

impl Default for Names {
    fn default() -> Self {
        Self {
            program: "mcp-server",
            command: "MCP_COMMAND",
            handover: "MCP_HANDOVER",
            relaunched: "MCP_RELAUNCHED",
        }
    }
}

/// How this process would relaunch, from its environment and arguments.
#[derive(Debug, Clone, Default)]
pub struct Relaunch {
    pub names: Names,
    /// The program that starts this MCP server, when the environment names one.
    pub command: Option<OsString>,
    /// Original arguments, or just the archive selectors for a custom launcher.
    pub arguments: Vec<OsString>,
    /// `PATH`, searched for the program.
    pub path: Option<OsString>,
    /// The file a previous process handed over, by descriptor.
    pub handover: Option<i32>,
    /// A prior process handed this session to us: this process is a
    /// relaunched one.
    pub previous: Option<OsString>,
    /// The explicitly configured private runtime directory for a handover
    /// on systems without an anonymous memory file.
    #[cfg(not(target_os = "linux"))]
    pub scratch: Option<PathBuf>,
}

impl Relaunch {
    /// The relaunch the environment describes, read through `variable`;
    /// the product sets [`arguments`](Self::arguments).
    pub fn from_environment(names: Names, variable: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            names,
            command: variable(names.command).filter(|command| !command.is_empty()),
            arguments: Vec::new(),
            path: variable("PATH"),
            handover: variable(names.handover).and_then(|fd| fd.to_str()?.parse().ok()),
            previous: variable(names.relaunched),
            #[cfg(not(target_os = "linux"))]
            scratch: None,
        }
    }

    /// The executable a relaunch runs, when one is found.
    pub fn target(&self) -> Option<PathBuf> {
        let program = self
            .command
            .as_deref()
            .map_or_else(|| PathBuf::from(self.names.program), PathBuf::from);
        let executable = |path: &std::path::Path| {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        };
        if program.components().count() > 1 {
            return executable(&program).then_some(program);
        }
        std::env::split_paths(self.path.as_deref()?)
            .map(|directory| directory.join(&program))
            .find(|candidate| executable(candidate))
    }
}

/// Which file a program is: another file under the same name, or the same
/// path written again, is another program.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Program {
    path: PathBuf,
    /// Device, inode, and time of the last change to the contents.
    file: (u64, u64, i64, i64),
}

impl Program {
    fn at(path: &std::path::Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let path = std::fs::canonicalize(path).ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        Some(Self {
            path,
            file: (meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec()),
        })
    }
}

/// What the session has read that a new process needs to continue it.
#[derive(Debug, Default)]
pub struct Session {
    initialize: Option<Vec<u8>>,
    /// Requests read and not yet answered, by id, in arrival order.
    pending: Vec<(Value, Vec<u8>)>,
    /// The bytes of the line rmcp is reading, handed to it already.
    partial: Vec<u8>,
    /// Bytes read from the descriptor and not yet handed to rmcp.
    unread: Vec<u8>,
    /// Standard input's flags before it was made non-blocking, restored
    /// before the image is replaced.
    stdin_flags: Option<rustix::fs::OFlags>,
}

impl Session {
    fn line(&mut self, line: Vec<u8>) {
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            return;
        };
        let method = message["method"].as_str();
        match (method, message.get("id")) {
            (Some("initialize"), Some(_)) => self.initialize = Some(line),
            (Some(_), Some(id)) => self.pending.push((id.clone(), line)),
            (Some("notifications/cancelled"), None) => {
                let id = &message["params"]["requestId"];
                self.pending.retain(|(pending, _)| pending != id);
            }
            _ => {}
        }
    }

    /// Only handshake clients need a preamble. For an inline client each
    /// pending request already carries its own version and capabilities.
    fn handover(&self, mut output: impl Write) -> io::Result<()> {
        if let Some(initialize) = &self.initialize {
            output.write_all(initialize)?;
            output
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")?;
        }
        for (_, line) in &self.pending {
            output.write_all(line)?;
        }
        output.write_all(&self.partial)?;
        output.write_all(&self.unread)
    }
}

/// Standard input as rmcp reads it, through the shared session.
pub struct Input {
    fd: AsyncFd<OwnedFd>,
    session: Arc<Mutex<Session>>,
    /// The flags to restore when the server ends.
    flags: rustix::fs::OFlags,
}

impl Input {
    /// Standard input, made non-blocking, after the bytes a previous
    /// process handed over. Fails when what was handed over cannot be
    /// read, or standard input cannot be polled (a regular file).
    #[allow(unsafe_code)]
    fn stdin(relaunch: &Relaunch) -> io::Result<(Self, Arc<Mutex<Session>>)> {
        let mut session = Session::default();
        if let Some(handover) = relaunch.handover {
            // SAFETY: borrowed only for the check, which reads no data; a
            // descriptor that is not open fails it.
            let open =
                rustix::io::fcntl_getfd(unsafe { std::os::fd::BorrowedFd::borrow_raw(handover) });
            if open.is_err() {
                return Err(io::Error::other(format!(
                    "{} names descriptor {handover}, which is not open",
                    relaunch.names.handover
                )));
            }
            // SAFETY: the descriptor is open (checked above), was handed
            // over by the process this one replaced, and is used only here.
            let mut file = File::from(unsafe { OwnedFd::from_raw_fd(handover) });
            file.read_to_end(&mut session.unread).map_err(|error| {
                io::Error::other(format!("the handed-over session cannot be read: {error}"))
            })?;
        }
        let fd = std::os::fd::AsFd::as_fd(&std::io::stdin()).try_clone_to_owned()?;
        let flags = rustix::fs::fcntl_getfl(&fd)?;
        rustix::fs::fcntl_setfl(&fd, flags | rustix::fs::OFlags::NONBLOCK)?;
        session.stdin_flags = Some(flags);
        let session = Arc::new(Mutex::new(session));
        // SAFETY: this privately owned duplicate stays open and unchanged
        // until AsyncFd is dropped.
        let fd = match unsafe { AsyncFd::register(fd) }.map_err(io::Error::from) {
            Ok(fd) => fd,
            Err(error) => {
                if let Err(restore) = rustix::fs::fcntl_setfl(std::io::stdin(), flags) {
                    return Err(io::Error::other(format!(
                        "register stdin: {error}, restore flags: {restore}"
                    )));
                }
                return Err(error);
            }
        };
        Ok((
            Self {
                fd,
                session: Arc::clone(&session),
                flags,
            },
            session,
        ))
    }
}

impl Drop for Input {
    /// The description is shared with whoever else holds standard input.
    fn drop(&mut self) {
        if let Err(error) = rustix::fs::fcntl_setfl(self.fd.get_ref(), self.flags) {
            eprintln!("cannot restore stdin flags after MCP session: {error}");
        }
    }
}

impl AsyncRead for Input {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            {
                let mut session = this
                    .session
                    .lock()
                    .expect("the session lock is not poisoned");
                if !session.unread.is_empty() {
                    let line_end = session
                        .unread
                        .iter()
                        .position(|byte| *byte == b'\n')
                        .map_or(session.unread.len(), |at| at + 1);
                    let take = line_end.min(buf.remaining());
                    let taken: Vec<u8> = session.unread.drain(..take).collect();
                    buf.put_slice(&taken);
                    session.partial.extend_from_slice(&taken);
                    if taken.last() == Some(&b'\n') {
                        let line = std::mem::take(&mut session.partial);
                        session.line(line);
                    }
                    return Poll::Ready(Ok(()));
                }
            }
            let mut guard = ready!(this.fd.poll_read_ready(cx))?;
            let mut session = this
                .session
                .lock()
                .expect("the session lock is not poisoned");
            let mut chunk = [0u8; 65536];
            match rustix::io::read(guard.get_inner(), &mut chunk) {
                Ok(0) => return Poll::Ready(Ok(())),
                Ok(n) => session.unread.extend_from_slice(&chunk[..n]),
                Err(rustix::io::Errno::AGAIN) => guard.clear_ready(),
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Poll::Ready(Err(error.into())),
            }
        }
    }
}

/// Notes that the request `id` is answered.
fn answered(session: &Mutex<Session>, id: &Value) {
    let mut session = session.lock().expect("the session lock is not poisoned");
    session.pending.retain(|(pending, _)| pending != id);
}

/// The replies being written, and whether the process is about to be
/// replaced. A reply is admitted to the output only while no relaunch is
/// under way, and a relaunch begins only when no reply is being written;
/// both are decided under one lock, so no reply starts between the last
/// check and the exec. A reply that waits for admission is not written by
/// this process: its request is still unanswered and is handed over.
#[derive(Debug, Default)]
pub struct Writes {
    state: Mutex<WriteState>,
    changed: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct WriteState {
    unwritten: usize,
    relaunching: bool,
}

/// One reply being written; dropped once it is.
pub struct Writing(Arc<Writes>);

impl Writes {
    fn state(&self) -> std::sync::MutexGuard<'_, WriteState> {
        self.state
            .lock()
            .expect("the write state lock is not poisoned")
    }

    /// Waits until `ready` holds for the state, then applies `then` under
    /// the same lock.
    async fn when(&self, ready: impl Fn(&WriteState) -> bool, then: impl FnOnce(&mut WriteState)) {
        let mut then = Some(then);
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self.state();
                if ready(&state) {
                    if let Some(then) = then.take() {
                        then(&mut state);
                    }
                    return;
                }
            }
            changed.await;
        }
    }

    /// Admits one reply to the output once no relaunch is under way.
    pub async fn admit(self: &Arc<Self>) -> Writing {
        self.when(|state| !state.relaunching, |state| state.unwritten += 1)
            .await;
        Writing(Arc::clone(self))
    }

    /// Waits until no reply is being written and stops admitting more.
    pub async fn hold_for_relaunch(&self) {
        self.when(
            |state| state.unwritten == 0,
            |state| state.relaunching = true,
        )
        .await;
    }

    /// The relaunch did not happen: replies are admitted again.
    pub fn abandon_relaunch(&self) {
        self.state().relaunching = false;
        self.changed.notify_waiters();
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.state().unwritten -= 1;
        self.0.changed.notify_waiters();
    }
}

/// The notification a relaunched process sends once the handed-over
/// `initialize` is answered: the client holds the tool list of the build
/// it started with.
fn tools_changed() -> rmcp::service::TxJsonRpcMessage<rmcp::RoleServer> {
    serde_json::from_value(serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/tools/list_changed",
    }))
    .expect("the tool list notification is a server message")
}

#[cfg(target_os = "linux")]
fn handover_file(_relaunch: &Relaunch) -> io::Result<File> {
    let fd = rustix::fs::memfd_create("mcp-handover", rustix::fs::MemfdFlags::CLOEXEC)?;
    Ok(File::from(fd))
}

#[cfg(not(target_os = "linux"))]
fn handover_file(relaunch: &Relaunch) -> io::Result<File> {
    let directory = relaunch
        .scratch
        .as_ref()
        .ok_or_else(|| io::Error::other("MCP relaunch has no private runtime directory"))?;
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
    }
    let (file, path) = tempfile::NamedTempFile::new_in(directory)?.into_parts();
    path.close()?;
    Ok(file)
}

fn prepare_handover(relaunch: &Relaunch, session: &Session) -> io::Result<File> {
    let mut file = handover_file(relaunch)?;
    session.handover(&mut file)?;
    file.rewind()?;
    Ok(file)
}

/// Replaces this process with the relaunch target, continuing the session;
/// returns only when it cannot, saying why, and the caller writes the
/// refusal instead.
fn replace(relaunch: &Relaunch, session: &Mutex<Session>, continuation: &OsStr) -> io::Error {
    use std::os::unix::process::CommandExt as _;
    let Some(program) = relaunch.target() else {
        return io::Error::other("no program to relaunch was found");
    };
    // Held until the image is replaced: no input is read meanwhile.
    let session = session.lock().expect("the session lock is not poisoned");
    let file = match prepare_handover(relaunch, &session) {
        Ok(file) => file,
        Err(error) => return error,
    };
    let mut command = std::process::Command::new(&program);
    command
        .args(&relaunch.arguments)
        .env(relaunch.names.handover, file.as_raw_fd().to_string())
        .env(relaunch.names.relaunched, continuation);
    // Keep the descriptor private through preparation and give it to the
    // replacement image only once the handover is ready.
    if let Err(error) = rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()) {
        return error.into();
    }
    if let Some(flags) = session.stdin_flags
        && let Err(error) = rustix::fs::fcntl_setfl(std::io::stdin(), flags)
    {
        return error.into();
    }
    let error = command.exec();
    if let Some(flags) = session.stdin_flags
        && let Err(restore) =
            rustix::fs::fcntl_setfl(std::io::stdin(), flags | rustix::fs::OFlags::NONBLOCK)
    {
        return io::Error::other(format!(
            "relaunch: {error}, restore nonblocking stdin: {restore}"
        ));
    }
    drop(session);
    error
}

/// The `_meta` key [`mark_refused`] sets and [`Transport`] removes.
const REFUSED: &str = "mcp-relaunch/refused";

/// Marks a tool `result` as the daemon's refusal of this server's protocol, so
/// [`Transport`] relaunches before writing it. The mark is in `_meta`, not
/// in the answer, so it holds whichever format the reply is written in.
/// A server relaunched as the installed program
/// ([`Relaunching::is_installed_program`]) does not mark its replies; it
/// says the daemon is not the installed build instead.
pub fn mark_refused(result: &mut rmcp::model::CallToolResult) {
    result
        .meta
        .get_or_insert_default()
        .insert(REFUSED.into(), Value::Bool(true));
}

/// Marks an error reply as the daemon's refusal of this server's protocol,
/// as [`mark_refused`] does for a tool result. Requests other than a tool
/// call (completion, resource reads) answer a refusal with an error; the
/// mark goes in the error's `data` object and is removed before writing.
/// Non-object `data` is kept under `"data"` beside the mark.
pub fn mark_refused_error(error: &mut rmcp::model::ErrorData) {
    let mut data = match error.data.take() {
        Some(Value::Object(object)) => object,
        None => serde_json::Map::new(),
        Some(other) => serde_json::Map::from_iter([("data".to_owned(), other)]),
    };
    data.insert(REFUSED.into(), Value::Bool(true));
    error.data = Some(Value::Object(data));
}

/// Removes a refusal mark from `item`, in either reply form, and reports
/// whether it was there.
pub(crate) fn take_refusal(item: &mut rmcp::service::TxJsonRpcMessage<rmcp::RoleServer>) -> bool {
    use rmcp::model::{JsonRpcMessage, ServerResult};
    match item {
        JsonRpcMessage::Response(reply) => {
            let ServerResult::CallToolResult(call) = &mut reply.result else {
                return false;
            };
            let Some(meta) = &mut call.meta else {
                return false;
            };
            let refused = meta.remove(REFUSED).is_some();
            if meta.is_empty() {
                call.meta = None;
            }
            refused
        }
        JsonRpcMessage::Error(error) => {
            let Some(Value::Object(data)) = &mut error.error.data else {
                return false;
            };
            let refused = data.remove(REFUSED).is_some();
            if data.is_empty() {
                error.error.data = None;
            }
            refused
        }
        _ => false,
    }
}

/// What a server serving standard input needs to relaunch.
#[derive(Clone)]
pub struct Relaunching {
    relaunch: Relaunch,
    continuation: OsString,
    session: Arc<Mutex<Session>>,
    writes: Arc<Writes>,
    /// The program found when this process started, which a relaunched
    /// process was just started as.
    started_as: Option<Program>,
}

impl Relaunching {
    /// This process was relaunched as the program that is installed now: a
    /// daemon that refuses its protocol is not the installed build, and
    /// relaunching would run the same program again. Asked at each refusal,
    /// since another program can be installed while a session lasts.
    pub fn is_installed_program(&self) -> bool {
        self.relaunch.previous.is_some()
            && self.started_as.is_some()
            && self.started_as
                == self
                    .relaunch
                    .target()
                    .and_then(|target| Program::at(&target))
    }
}

/// Standard input for an MCP server: through the session when it can
/// relaunch, or as it is.
pub enum Stdin {
    Relaunching(Input),
    Plain(tokio::io::Stdin),
}

impl AsyncRead for Stdin {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Relaunching(input) => Pin::new(input).poll_read(cx, buf),
            Self::Plain(stdin) => Pin::new(stdin).poll_read(cx, buf),
        }
    }
}

/// Standard input for a server that relaunches as `relaunch` says, in
/// the runtime that serves it. `continuation` names what the session runs
/// against (the daemon's socket or endpoint): a relaunched process given
/// another refuses to start, since the requests handed to it were meant
/// for that one. A terminal, or an input that cannot be polled (a regular
/// file), is served without relaunching; a relaunched process that cannot
/// read what was handed over fails, since the requests it holds would never
/// be answered.
pub fn open(
    relaunch: Relaunch,
    continuation: OsString,
) -> io::Result<(Stdin, Option<Relaunching>)> {
    use std::io::IsTerminal as _;
    if let Some(previous) = relaunch.previous.as_deref()
        && previous != continuation.as_os_str()
    {
        return Err(io::Error::other(
            "cannot continue the session against a different daemon",
        ));
    }
    if relaunch.handover.is_none() && std::io::stdin().is_terminal() {
        return Ok((Stdin::Plain(tokio::io::stdin()), None));
    }
    match Input::stdin(&relaunch) {
        Ok((input, session)) => Ok((
            Stdin::Relaunching(input),
            Some(Relaunching {
                started_as: relaunch.target().and_then(|target| Program::at(&target)),
                relaunch,
                continuation,
                session,
                writes: Arc::default(),
            }),
        )),
        Err(error) if relaunch.handover.is_some() => Err(io::Error::other(format!(
            "relaunched, but cannot continue the session: {error}"
        ))),
        Err(_) => Ok((Stdin::Plain(tokio::io::stdin()), None)),
    }
}

/// An rmcp server transport that relaunches this process when it writes a
/// reply marked by [`mark_refused`], and otherwise writes replies through
/// the session so that a relaunch hands over exactly the requests not yet
/// answered. Without [`Relaunching`] it is `inner` unchanged.
pub struct Transport<T> {
    inner: T,
    relaunching: Option<Relaunching>,
}

impl<T> Transport<T> {
    pub fn new(inner: T, relaunching: Option<Relaunching>) -> Self {
        Self { inner, relaunching }
    }
}

impl<T: rmcp::transport::Transport<rmcp::RoleServer>> rmcp::transport::Transport<rmcp::RoleServer>
    for Transport<T>
{
    type Error = T::Error;

    fn send(
        &mut self,
        mut item: rmcp::service::TxJsonRpcMessage<rmcp::RoleServer>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        use rmcp::model::{JsonRpcMessage, ServerResult};
        let refused = take_refusal(&mut item);
        let relaunching = self.relaunching.clone();
        let refused = refused
            && relaunching
                .as_ref()
                .is_some_and(|relaunching| !relaunching.is_installed_program());
        let (id, initialized) = match &item {
            JsonRpcMessage::Response(reply) => (
                serde_json::to_value(&reply.id).ok(),
                matches!(reply.result, ServerResult::InitializeResult(_)),
            ),
            JsonRpcMessage::Error(error) => (
                error
                    .id
                    .as_ref()
                    .and_then(|id| serde_json::to_value(id).ok()),
                false,
            ),
            _ => (None, false),
        };
        // A handed-over initialize was answered by the previous process.
        // Inline clients never initialize. Their first reply belongs to them.
        let item = if initialized
            && relaunching
                .as_ref()
                .is_some_and(|relaunching| relaunching.relaunch.handover.is_some())
        {
            tools_changed()
        } else {
            item
        };
        // Not written until awaited.
        let write = self.inner.send(item);
        async move {
            let writing = match &relaunching {
                Some(relaunching) if refused => {
                    // Every reply already admitted is written first; none is
                    // admitted after, so its request is handed over instead.
                    relaunching.writes.hold_for_relaunch().await;
                    let why = replace(
                        &relaunching.relaunch,
                        &relaunching.session,
                        &relaunching.continuation,
                    );
                    relaunching.writes.abandon_relaunch();
                    eprintln!(
                        "{} mcp: not relaunched ({why}); the daemon's refusal goes to the client",
                        relaunching.relaunch.names.program
                    );
                    Some(relaunching.writes.admit().await)
                }
                Some(relaunching) => Some(relaunching.writes.admit().await),
                None => None,
            };
            let written = write.await;
            if let (Some(relaunching), Some(id), true) = (&relaunching, &id, written.is_ok()) {
                answered(&relaunching.session, id);
            }
            drop(writing);
            written
        }
    }

    fn receive(
        &mut self,
    ) -> impl Future<Output = Option<rmcp::service::RxJsonRpcMessage<rmcp::RoleServer>>> + Send
    {
        self.inner.receive()
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}

#[cfg(test)]
mod tests;
