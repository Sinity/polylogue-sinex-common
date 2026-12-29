#!/usr/bin/env bash
# Run in a disposable product checkout for both scheduled checks and adoption.
set -euo pipefail
export GIT_TERMINAL_PROMPT=0

nix flake lock --override-input common "github:Sinity/polylogue-sinex-common/$GITHUB_SHA"
jq -e --arg rev "$GITHUB_SHA" '.nodes[.nodes.root.inputs.common].locked.rev == $rev' flake.lock

source_url="git+https://github.com/Sinity/polylogue-sinex-common?branch=master"
updated=false
while IFS= read -r -d '' lock; do
  manifest="${lock%Cargo.lock}Cargo.toml"
  [ -f "$lock" ] && [ -f "$manifest" ] || continue
  metadata=$(cargo metadata --manifest-path "$manifest" --format-version 1 --no-deps)
  mapfile -t crates < <(jq -r --arg url "$source_url" '[.packages[].dependencies[]
    | select(((.source // "") | split("#")[0]) == $url)
    | .name] | unique | .[]' <<<"$metadata")
  [ "${#crates[@]}" -gt 0 ] || continue
  updated=true
  # Keep all registry selections. A targeted Cargo update alone can
  # change unrelated transitive dependencies even on a code-only bump.
  if grep -Fq "$source_url#" "$lock"; then
    source='git\+https://github\.com/Sinity/polylogue-sinex-common\?branch=master#'
    sed -i -E "s|($source)[0-9a-f]{40}|\1$GITHUB_SHA|g" "$lock"
    if grep -Fq "$source_url#$GITHUB_SHA" "$lock" &&
       cargo update --workspace --locked --manifest-path "$manifest"; then
      continue
    fi
    git restore -- "$lock"
  fi
  args=()
  for crate in "${crates[@]}"; do args+=(-p "$crate"); done
  cargo update --manifest-path "$manifest" "${args[@]}" --precise "$GITHUB_SHA"
  if ! grep -Fq "$source_url#$GITHUB_SHA" "$lock"; then
    echo "$lock does not pin $GITHUB_SHA" >&2
    exit 1
  fi
done < <(git ls-files -z -- Cargo.lock '**/Cargo.lock')
if ! "$updated"; then
  echo "no workspace follows polylogue-sinex-common's master branch" >&2
  exit 1
fi
