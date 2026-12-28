# Cloud development environments

All three repositories use this directory's setup implementation. Include
`polylogue-sinex-common` in a product environment: each product fetches its Git
dependencies from it. The product's `dev/cloud/setup.sh` delegates here.
Run setup from the checkout you want to prepare:

```sh
bash dev/cloud/setup.sh
```

Command sandbox permissions and environment capabilities are separate.
Dependency downloads may require the command tool's normal reviewed approval
path, while retaining the inherited proxy and configured host allowlist.
Diagnose network and namespace errors in that command's effective sandbox
context. A proxy host-policy denial still requires the environment's normal
review/save path for the required hosts before retrying.

The default `CLOUD_BACKEND=nix` uses the repository's development shell. If
Nix is absent, installation requires a privileged Debian/Ubuntu setup phase.
An existing Nix installation can be used by an ordinary user. Local
`nix develop` remains the normal development route.

For a restricted x86_64 Linux cloud runtime with a read-only root filesystem,
select the native backend explicitly:

```sh
CLOUD_BACKEND=native bash dev/cloud/setup.sh
. ../.cloud/env.sh
```

The base image must provide Bash, Python 3.12 or newer, C and C++ compilers, Make,
pkg-config, Perl with its standard generator modules, Node.js 24 or newer and
`dbus-daemon`. Signals tests create their own private D-Bus session; they do
not need D-Bus development headers or an operator session bus.
The native backend downloads the SHA256-pinned artifacts in
`pins.json`: Rust with rustfmt and Clippy, nextest, CMake, TypeScript 7.0.2,
esbuild 0.27.2, PostgreSQL 18, TimescaleDB, pgvector 0.8.7 and NATS. The bootstrap also pins M4, Bison and Flex, which
PostgreSQL 18 requires even when building its release archives. Rust matches the product's `rust-toolchain.toml`.
PostgreSQL and TimescaleDB build into the user's prefix. The toolchain does
not need root, a writable `/nix`, user namespaces or PRoot.

On Debian 13 amd64, `CLOUD_NATIVE_BOOTSTRAP=debian13` selects the official
Debian generator packages pinned in `pins.json` and the official PostgreSQL
GitHub release tag archive instead of the GNU/PostgreSQL FTP artifacts. This
route needs `dpkg-deb` in the base image. For example:

```sh
CLOUD_BACKEND=native CLOUD_NATIVE_BOOTSTRAP=debian13 bash dev/cloud/setup.sh
```

It downloads exact package artifacts,
checks their SHA256 from the signed Debian index, and extracts files into the
owned prefix; it runs no package scripts or system installation. Bison's data
directory and M4 path are exported for the relocated tools. The default
`CLOUD_NATIVE_BOOTSTRAP=source` compiles the generator release archives.
Both routes build pgvector against the owned PostgreSQL headers with portable
compiler flags and use the same PostgreSQL/Timescale/pgvector/NATS smoke checks.
The extension pin is tracked separately from core toolchain pins, so changing
only pgvector rebuilds that extension while rechecking the existing core tools.

`CLOUD_PREFIX` selects the absolute writable prefix; its default is `.cloud`
beside the checkout. Downloads and build trees stay there for repeat setup.
The prefix must be on a filesystem supporting POSIX ACLs for the full test
suite. Setup creates private `tmp` under that prefix and exports it as
`TMPDIR` during installation and later commands. This keeps filesystem
oracles on the prepared workspace filesystem; a runtime's default tmpfs may
support user xattrs while rejecting POSIX ACLs.
`CLOUD_BUILD_JOBS` controls native compilation concurrency (default 2).
The frontend tools use the upstream npm tarballs directly, without npm install
scripts or changing workspace manifests. Their versions match the shared
development shell so the committed web-shell bundle remains reproducible.

To upgrade a native prefix missing `pg_stat_statements` or `btree_gist`,
rerun the native setup command above with the original `CLOUD_PREFIX` and
`CLOUD_NATIVE_BOOTSTRAP`, then source its `env.sh` again. Setup uses the
installed PostgreSQL headers and PGXS to build missing extensions from
the pinned PostgreSQL archive. This also works after removing the build
tree. Native setup fetches the archive if missing and reuses the core tools
and pgvector when their pins match. The usual locked Cargo fetch still runs.

Every native setup checks the installed tools and starts a throwaway
PostgreSQL cluster with TimescaleDB and `pg_stat_statements` preloaded.
It verifies that statement statistics record a `pg_trgm` similarity query,
tests a `btree_gist` exclusion constraint, creates and queries a TimescaleDB
hypertable, and checks pgvector dimensions, cosine distance and HNSW index
ordering. It also checks a throwaway NATS JetStream server. Both services
stop before setup returns. The native PostgreSQL build is for local test
sockets and omits ICU, Readline, zlib and TLS. Use it only for tests.

Setup fetches each existing Cargo workspace with `--locked`. It prepares the
committed dependency graph, without auto-linking a sibling common checkout.
Use `cargo xtask link-common` explicitly when changing shared crates; that
operation owns its patch and lock changes.

The repository's `AGENTS.md` owns startup discovery. From the checkout root,
source the existing `${CLOUD_PREFIX:-../.cloud}/env.sh` in every cloud command
shell before development commands. An existing prepared prefix is reused;
new and resumed tasks do not rerun installation just to initialize a shell.
If the prefix is absent, choose the appropriate backend from this guide.

One prefix serves every checkout of a multi-repository session. The Nix
backend keeps each checkout's development shell in `env.<checkout>.sh`, and
`env.sh` sources the one for the checkout holding the working directory, so
run setup once per included checkout. The native backend's tool set does not
depend on the checkout, and its `env.sh` holds it directly.

Explicit sourcing is the supported initialization route in Claude Code cloud
sessions and current Codex Cloud. Claude Code's command tool does not apply
`BASH_ENV`, so a variable pointing at `env.sh` initializes only the shells
that commands start themselves. Provider startup fields can point to the
repository instructions, which remain available in the checkout.
`CLOUD_PREBUILD=1` builds all test
binaries after fetching; the default leaves builds to the requested task.
Run `cargo xtask` commands directly in cloud sessions. Each test run owns its
throwaway services; no operator host services are required.

## Hosted sessions

For [Codex Cloud](https://learn.chatgpt.com/docs/environments/cloud-environments),
finish setup in the active environment, save and publish it. Choose the saved
environment for a **new** task. A resumed setup session can reuse its own
filesystem. A default task can have only the current repository, even when
a prepared multi-repository environment exists. With a CLI that supports
`codex exec --cloud --env`, use the saved launch ID from the provider.
A display name or a published version number need not be a launch ID.

Before installing anything in the new task, check the expected repositories
and the prepared shell. From the parent of the three product checkouts,
this exercises the common toolchain and cached dependencies offline.

```bash
(
    set -e
    for repo in polylogue-sinex-common sinex polylogue; do
        git -C "$repo" rev-parse --verify HEAD
    done
    cd polylogue-sinex-common
    . "${CLOUD_PREFIX:-../.cloud}/env.sh"
    rustc --version
    cargo test --frozen -p canonical-json
)
```

For the full Common workspace with cached dependencies, run from its root:

```sh
. "${CLOUD_PREFIX:-../.cloud}/env.sh"
unset CARGO_NET_OFFLINE
cargo nextest run --workspace --all-features --locked --offline --no-fail-fast
```

Keep `--offline` on the outer command. Exporting `CARGO_NET_OFFLINE=true`
also prevents child Cargo processes in devkit tests from checking out their
temporary local `file://` Git fixtures.

For Claude Code on the web, the shared product environment prepares the
included Nix shells in parallel during the setup window. It defers Cargo
downloads until the first time a shell sources `../.cloud/env.sh` in each
checkout. That step also finishes a shell that missed the setup deadline.
It takes a per-checkout lock so concurrent commands can share the result.
Check `/root/cloud-setup.log` for prewarming and the first command's output
for dependency failures. A successful setup exit alone does not establish
that all three checkouts are ready.

Include the common repository in scheduled tasks too. Their repository
selection can differ from the environment's. Allow access to the Nix
cache, GitHub, crates.io and npm. The product profile uses
`CARGO_INCREMENTAL=0` and `CARGO_PROFILE_DEV_DEBUG=line-tables-only` to
limit build output. `BASH_MAX_TIMEOUT_MS=1800000` allows a foreground build
to run for up to 30 minutes.

NixOS VM tests and operator-data benchmarks still need their host
capabilities and data.
