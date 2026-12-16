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
  # sccache hashes every CARGO_* variable, so a target directory chosen per
  # checkout through CARGO_TARGET_DIR would make every checkout miss the
  # others' entries; the compiler never reads it.
  sccacheRustc = pkgs.writeShellScript "sccache-rustc" ''
    # Cargo has already chosen incrementality for this particular crate.
    # Keep those units local, including when Cargo chose it by profile.
    for compiler_arg in "$@"; do
      case "$compiler_arg" in incremental=*|-Cincremental=*|sqlx=*|sqlx_macros=*|--extern=sqlx=*|--extern=sqlx_macros=*) exec "$@" ;; esac
    done
    # sccache rejects an inherited 1 even for rustc -vV. Match the
    # environment of a non-incremental job for its cacheable dependencies.
    if [ "''${CARGO_INCREMENTAL:-}" = 1 ]; then
      export CARGO_INCREMENTAL=0
    fi
    unset CARGO_TARGET_DIR
    exec "''${SCCACHE_CLIENT:-${lib.getExe pkgs.sccache}}" "$@"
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
          sccache
          pkg-config
        ]);
      RUST_SRC_PATH = "${toolchain}/lib/rustlib/src/rust/library";
      LLVM_COV = "${llvmTools}/llvm-cov";
      LLVM_PROFDATA = "${llvmTools}/llvm-profdata";
      TZDIR = "${pkgs.tzdata}/share/zoneinfo";
      CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C force-frame-pointers=yes -C link-arg=-fuse-ld=mold -C link-arg=-Wl,--compress-debug-sections=zlib";
      shellHook = ''
        # Where the host runs a shared compiler cache server (SCCACHE_DIR and
        # SCCACHE_SERVER_UDS name it and its socket exists), compilations go
        # through it. The shell never starts, waits for or stops a server: one
        # started by a job's compilation would end with that job. Without it,
        # builds run uncached.
        if [ -n "''${SCCACHE_DIR:-}" ] && [ -S "''${SCCACHE_SERVER_UDS:-}" ] && [ -z "''${RUSTC_WRAPPER:-}" ]; then
          if [ -x "''${SCCACHE_CLIENT:-${lib.getExe pkgs.sccache}}" ]; then
            export RUSTC_WRAPPER=${sccacheRustc}
            # A server lost mid-run falls back to a local compilation.
            export SCCACHE_IGNORE_SERVER_IO_ERROR=1
          fi
        fi
      ''
      + installGitHooks;
    }
  );
  compiler-cache = pkgs.runCommand "polylogue-compiler-cache" { } ''
    export CARGO_INCREMENTAL=1 CARGO_TARGET_DIR=/checkout/target
    export SCCACHE_CLIENT=${pkgs.writeShellScript "mock-sccache" ''
      set -eu
      test "$CARGO_INCREMENTAL" = 0
      test -z "''${CARGO_TARGET_DIR+x}"
      exec env VIA_CACHE=1 "$@"
    ''}
    local_unit='test -z "$VIA_CACHE" && test "$CARGO_INCREMENTAL" = 1 && test "$CARGO_TARGET_DIR" = /checkout/target'
    cached_unit='test "$VIA_CACHE" = 1'
    ${sccacheRustc} bash -c "$local_unit" rustc -C incremental=/checkout/state
    ${sccacheRustc} bash -c "$local_unit" rustc -Cincremental=/checkout/state
    ${sccacheRustc} bash -c "$cached_unit" rustc --crate-type lib
    ${sccacheRustc} bash -c "$cached_unit" rustc -vV
    CARGO_INCREMENTAL=0 ${sccacheRustc} bash -c "$cached_unit" rustc --crate-type lib
    ${sccacheRustc} bash -c "$local_unit" rustc --extern sqlx=/lib/libsqlx.rlib
    touch "$out"
  '';
}
