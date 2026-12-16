//! Deployment-owned targets. A rule can select a name, never a path or program.
use serde::{Deserialize, Serialize};
use signals::notifications::{NotificationConfig, RouteCommand};
use signals::{AttemptResult, Configuration, InvalidRule};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Write},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValueTarget {
    File { path: PathBuf },
    Loopback { url: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutletSettings {
    pub values: BTreeMap<String, ValueTarget>,
    pub actions: BTreeMap<String, RouteCommand>,
    pub away_command: Option<RouteCommand>,
    pub open_command: Option<RouteCommand>,
    pub deadline_ms: u64,
}
impl Default for OutletSettings {
    fn default() -> Self {
        Self {
            values: BTreeMap::new(),
            actions: BTreeMap::new(),
            away_command: None,
            open_command: None,
            deadline_ms: 5000,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Loopback {
    Allowed,
    Refused,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(transparent)]
pub struct Outlets(OutletSettings);
impl Outlets {
    pub fn new(
        settings: OutletSettings,
        launchers: &[&str],
        loopback: Loopback,
    ) -> Result<Self, InvalidRule> {
        if settings.deadline_ms == 0 {
            return Err(InvalidRule("outlet deadline must be positive".into()));
        }
        for name in settings.actions.keys().chain(settings.values.keys()) {
            if name.trim().is_empty() || name.trim() != name || name.chars().any(char::is_control) {
                return Err(InvalidRule("invalid outlet name".into()));
            }
        }
        for (name, command) in settings
            .actions
            .iter()
            .map(|(n, c)| (n.as_str(), c))
            .chain(settings.away_command.iter().map(|c| ("away", c)))
            .chain(settings.open_command.iter().map(|c| ("open", c)))
        {
            if !command.program.is_absolute()
                || command.program.as_os_str().as_encoded_bytes().contains(&0)
                || command.arguments.iter().any(|arg| arg.contains('\0'))
            {
                return Err(InvalidRule(format!(
                    "command {name} needs an absolute program and NUL-free arguments"
                )));
            }
            if command
                .program
                .file_name()
                .and_then(|f| f.to_str())
                .is_some_and(|f| launchers.contains(&f))
            {
                return Err(InvalidRule(format!("command {name} starts an agent")));
            }
        }
        for (name, target) in &settings.values {
            match target {
                ValueTarget::File { path } => {
                    if !path.is_absolute()
                        || path.file_name().is_none()
                        || path.as_os_str().as_encoded_bytes().contains(&0)
                    {
                        return Err(InvalidRule(format!(
                            "value {name} needs an absolute file path"
                        )));
                    }
                }
                ValueTarget::Loopback { url } => {
                    let uri = url
                        .parse::<http::Uri>()
                        .map_err(|error| InvalidRule(format!("value {name}: {error}")))?;
                    if matches!(loopback, Loopback::Refused)
                        || !matches!(uri.scheme_str(), Some("http" | "https"))
                        || uri.authority().is_none_or(|a| a.as_str().contains('@'))
                        || uri
                            .host()
                            .and_then(|h| {
                                h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()
                            })
                            .is_none_or(|ip| !ip.is_loopback())
                    {
                        return Err(InvalidRule(format!(
                            "value {name} requires support for an explicit loopback HTTP address"
                        )));
                    }
                }
            }
        }
        Ok(Self(settings))
    }

    pub fn configuration(&self) -> Configuration {
        Configuration {
            value_targets: self.0.values.keys().cloned().collect(),
            action_commands: self.0.actions.keys().cloned().collect(),
        }
    }
    fn deadline(&self) -> Duration {
        Duration::from_millis(self.0.deadline_ms)
    }
    pub fn notifications(&self) -> NotificationConfig {
        NotificationConfig {
            away_command: self.0.away_command.clone(),
            open_command: self.0.open_command.clone(),
            deadline: self.deadline(),
        }
    }
    pub async fn action(&self, name: &str, reference: &str) -> AttemptResult {
        match self.0.actions.get(name) {
            None => AttemptResult::NotSent("action_command_not_configured".into()),
            Some(command) => run(command, reference, None, Instant::now() + self.deadline()).await,
        }
    }
    pub async fn value<F: Future<Output = AttemptResult>>(
        &self,
        name: &str,
        bytes: Vec<u8>,
        post: impl FnOnce(String, Vec<u8>, Duration) -> F,
    ) -> AttemptResult {
        match self.0.values.get(name) {
            None => AttemptResult::NotSent("value_target_not_configured".into()),
            Some(ValueTarget::File { path }) => {
                file_value(path.clone(), bytes, self.deadline(), File::sync_all).await
            }
            Some(ValueTarget::Loopback { url }) => post(url.clone(), bytes, self.deadline()).await,
        }
    }
}

pub(super) async fn run(
    command: &RouteCommand,
    reference: &str,
    token: Option<&str>,
    deadline: Instant,
) -> AttemptResult {
    let mut process = tokio::process::Command::new(&command.program);
    process
        .args(&command.arguments)
        .arg(reference)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(token) = token {
        process.env("XDG_ACTIVATION_TOKEN", token);
    }
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!("cannot start outlet command: {error}");
            return AttemptResult::NotSent("action_spawn".into());
        }
    };
    match timeout_at(deadline, child.wait()).await {
        Ok(Ok(status)) if status.success() => AttemptResult::Delivered,
        Ok(Ok(_)) => AttemptResult::NotSent("action_exit".into()),
        failure => {
            eprintln!("outlet command did not finish: {failure:?}");
            if let Err(error) = child.start_kill() {
                eprintln!("cannot stop outlet command: {error}");
            }
            // Reaping must not extend the caller's deadline.
            tokio::spawn(async move {
                if let Err(error) = child.wait().await {
                    eprintln!("cannot reap outlet command: {error}");
                }
            });
            AttemptResult::Unknown
        }
    }
}

async fn file_value(
    path: PathBuf,
    bytes: Vec<u8>,
    timeout: Duration,
    sync: impl FnOnce(&File) -> io::Result<()> + Send + 'static,
) -> AttemptResult {
    let deadline = Instant::now() + timeout;
    let write = tokio::task::spawn_blocking(move || {
        let Some(parent) = path.parent() else {
            return AttemptResult::NotSent("value_file_parent".into());
        };
        let stage = || -> io::Result<_> {
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            file.write_all(&bytes)?;
            sync(file.as_file())?;
            Ok(file)
        };
        let file = match stage() {
            Ok(file) => file,
            Err(error) => {
                eprintln!("cannot stage value: {error}");
                return AttemptResult::NotSent("value_stage_write".into());
            }
        };
        // Blocking writes may outlive their waiter. Never publish a file
        // whose staging already exceeded the deadline.
        if Instant::now() >= deadline {
            return AttemptResult::Unknown;
        }
        if let Err(error) = file.persist(&path) {
            eprintln!("cannot replace value: {error}");
            return AttemptResult::NotSent("value_rename".into());
        }
        match File::open(parent).and_then(|dir| dir.sync_all()) {
            Ok(()) => AttemptResult::Delivered,
            Err(error) => {
                eprintln!("cannot sync value directory: {error}");
                AttemptResult::Unknown
            }
        }
    });
    match timeout_at(deadline, write).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => {
            eprintln!("value writer failed: {error}");
            AttemptResult::Unknown
        }
        Err(_) => AttemptResult::Unknown,
    }
}

#[cfg(test)]
mod tests;
