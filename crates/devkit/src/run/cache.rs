/// The counters of the host's shared sccache server, when the development
/// shell routes compilations through it. A run never starts or stops that
/// server. The counters are the server's, so a run that overlaps other
/// builds reports theirs too. A server that does not answer, or answers
/// with fewer counts than at the start (it was restarted), is reported as
/// a run the cache did not serve.
pub(super) struct CompilerCache {
    before: Option<CacheCounts>,
}

#[derive(Clone, Copy, Default)]
struct CacheCounts {
    hits: u64,
    misses: u64,
    not_cacheable: u64,
}

impl CacheCounts {
    /// The server's counters, or `None` when it does not answer.
    fn read() -> Option<Self> {
        let client = std::env::var_os("SCCACHE_CLIENT")
            .filter(|client| !client.is_empty())
            .unwrap_or_else(|| "sccache".into());
        let output = std::process::Command::new(client)
            .args(["--show-stats", "--stats-format", "json"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let stats: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
        let stats = &stats["stats"];
        let total = |counts: &serde_json::Value| {
            counts["counts"].as_object().map_or(0, |counts| {
                counts.values().filter_map(|n| n.as_u64()).sum::<u64>()
            })
        };
        Some(Self {
            hits: total(&stats["cache_hits"]),
            misses: total(&stats["cache_misses"]),
            not_cacheable: stats["requests_not_cacheable"].as_u64().unwrap_or(0)
                + stats["non_cacheable_compilations"].as_u64().unwrap_or(0),
        })
    }
}

impl CompilerCache {
    pub(super) fn start() -> Option<Self> {
        let wrapper = std::env::var_os("RUSTC_WRAPPER")?;
        if !wrapper.to_string_lossy().contains("sccache") {
            return None;
        }
        Some(Self {
            before: CacheCounts::read(),
        })
    }

    pub(super) fn report(self) {
        let socket = std::env::var("SCCACHE_SERVER_UDS").unwrap_or_default();
        let (Some(before), Some(after)) = (self.before, CacheCounts::read()) else {
            eprintln!(
                "compiler cache: the server at {socket} did not answer; this run compiled without it"
            );
            return;
        };
        if after.hits < before.hits
            || after.misses < before.misses
            || after.not_cacheable < before.not_cacheable
        {
            eprintln!(
                "compiler cache: the server at {socket} restarted during this run; its counts are lost"
            );
            return;
        }
        eprintln!(
            "compiler cache (the host's shared server): {} hits, {} misses, {} not cacheable",
            after.hits - before.hits,
            after.misses - before.misses,
            after.not_cacheable - before.not_cacheable
        );
    }
}
