{
  pkgs,
  toolchain,
  packages ? [ ],
  environment ? { },
}:
let
  lib = pkgs.lib;
  llvmTools = "${toolchain}/lib/rustlib/${pkgs.stdenv.hostPlatform.rust.rustcTarget}/bin";
  installGitHooks = ''
    if [ -d .githooks ] && git rev-parse --is-inside-work-tree >/dev/null 2>&1 \
      && ! git config --get core.hooksPath >/dev/null; then
      git config --local core.hooksPath .githooks
    fi
  '';
  # The host's compiler cache serves every checkout, also for incremental
  # builds: a source path counts from its Git worktree, except where a crate
  # reads its own folder with env!, which is cached per worktree. Needs
  # sccache 0.23. SQLx macros read files and databases the cache cannot see.
  sccacheRustc = pkgs.writeShellScript "sccache-rustc" ''
    for compiler_arg in "$@"; do
      case "$compiler_arg" in sqlx=*|sqlx_macros=*|--extern=sqlx=*|--extern=sqlx_macros=*) exec "$@" ;; esac
    done
    export SCCACHE_BASEDIRS_GIT_ROOT=1 SCCACHE_ALLOW_INCREMENTAL=cache
    export SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH
    exec "$SCCACHE_CLIENT" "$@"
  '';

  # A shell can inherit an older client across a host switch. It rejects
  # incremental builds even when SCCACHE_ALLOW_INCREMENTAL is set.
  enableCache = ''
    if [ -x "''${SCCACHE_CLIENT:-}" ] &&
       cache_version=$("$SCCACHE_CLIENT" --version 2>/dev/null) &&
       [[ $cache_version =~ ^sccache\ ([0-9]+)\.([0-9]+)\.[0-9]+$ ]] &&
       (( BASH_REMATCH[1] > 0 || BASH_REMATCH[2] >= 23 )); then
      export RUSTC_WRAPPER=${sccacheRustc}
      # A server lost mid-run falls back to a local compilation.
      export SCCACHE_IGNORE_SERVER_IO_ERROR=1
    fi
    unset cache_version
  '';
in
{
  format = pkgs.mkShellNoCC {
    packages = [
      toolchain
      pkgs.git
      pkgs.diffutils
      (pkgs.writeShellScriptBin "check-staged" (builtins.readFile ./pre-commit))
    ];
    shellHook = installGitHooks;
  };
  default = pkgs.mkShell (
    environment
    // {
      packages =
        packages
        ++ (with pkgs; [
          toolchain
          git
          cargo-nextest
          cargo-llvm-cov
          cargo-fuzz
          cargo-deny
          mold
          pkg-config
        ]);
      RUST_SRC_PATH = "${toolchain}/lib/rustlib/src/rust/library";
      LLVM_COV = "${llvmTools}/llvm-cov";
      LLVM_PROFDATA = "${llvmTools}/llvm-profdata";
      TZDIR = "${pkgs.tzdata}/share/zoneinfo";
      CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C force-frame-pointers=yes -C link-arg=-fuse-ld=mold -C link-arg=-Wl,--compress-debug-sections=zlib";
      shellHook = ''
        # Where the host runs a shared compiler cache server (SCCACHE_DIR,
        # SCCACHE_SERVER_UDS and SCCACHE_CLIENT name it and its socket exists),
        # compilations go through it. The shell never starts, waits for or
        # stops a server: one started by a job's compilation would end with
        # that job. Without it, builds run uncached.
        if [ -n "''${SCCACHE_DIR:-}" ] && [ -S "''${SCCACHE_SERVER_UDS:-}" ] && [ -z "''${RUSTC_WRAPPER:-}" ]; then
          ${enableCache}
        fi
      ''
      + installGitHooks;
    }
  );
  compiler-cache = pkgs.runCommand "polylogue-compiler-cache" { } ''
    export SCCACHE_CLIENT=${pkgs.writeShellScript "mock-sccache" ''
      set -eu
      if [ "$1" = --version ]; then
        echo "sccache $VERSION"
        exit 0
      fi
      test "$SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS" = CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH
      test "$SCCACHE_BASEDIRS_GIT_ROOT" = 1
      test "$SCCACHE_ALLOW_INCREMENTAL" = cache
      exec env VIA_CACHE=1 "$@"
    ''}
    export VERSION
    for VERSION in 0.19.0 0.22.9 unknown; do
      ${enableCache}
      test -z "''${RUSTC_WRAPPER:-}"
    done
    for VERSION in 0.23.0 0.24.1 1.0.0; do
      unset RUSTC_WRAPPER
      ${enableCache}
      test "$RUSTC_WRAPPER" = ${sccacheRustc}
    done
    "$RUSTC_WRAPPER" bash -c 'test "$VIA_CACHE" = 1' rustc -C incremental=/checkout/state
    "$RUSTC_WRAPPER" bash -c 'test "$VIA_CACHE" = 1' rustc --crate-type lib
    "$RUSTC_WRAPPER" bash -c 'test -z "$VIA_CACHE"' rustc --extern sqlx=/lib/libsqlx.rlib
    touch "$out"
  '';
}
