# git-identity

Which Git repository a directory belongs to, read the same way by Polylogue
and Sinex.

Polylogue joins sessions to repositories and Sinex attributes shell commands
to projects by these facts. When each product read them itself they
disagreed: one stored the `origin` URL with its credentials, one took only the
first-parent root commit, and two counted shallow-clone boundaries as roots,
so the products could name different repositories for one directory.

## What `observe_reusing(dir, deadline, known)` returns

The current `Identity`:

- `common_dir`: the repository's common directory, the same for every
  worktree of one repository;
- `root_commits`: every commit reachable from `HEAD` with no parent, sorted
  and without repeats, leaving out the boundary commits of a shallow clone;
- `head`: the commit `HEAD` names;
- `branch`: the checked-out branch, none when `HEAD` is detached;
- `remote`: the `origin` URL with any user and password removed from a
  `scheme://` URL. An scp-like `git@host:path` names no secret and is kept.

Two directories belong to the same repository when their root sets share a
commit. A set is used rather than one commit because it stays the same when
histories are merged in either direction; the first-parent root changes with
the direction of a merge. A boundary commit of a shallow clone has parents the
clone did not fetch, so it is not a root, and a shallow clone whose history
reaches no real root has an empty set rather than looking like a different
repository.

It needs Git 2.31 or newer, for `rev-parse --path-format=absolute`.

Git runs with the repository environment variables and `GIT_TRACE*` removed
and with replacement objects and lazy fetching off, so a caller's `GIT_DIR`
or a partial clone cannot change the answer or reach the network. Output goes
to a temporary file so a large answer never blocks Git, and every query
shares the one deadline. `Unavailable` says why no identity could be read:
not a repository with a commit, Git could not be started, the deadline
passed, an unreadable answer, or Git failed (its exit code and the last two
lines of its stderr, at most 512 bytes, as for dubious ownership, a corrupt
repository or a broken configuration). Only a query's expected "no" is an
answer rather than an error: `HEAD` not an ancestor, no `origin`, a detached
`HEAD`. Git runs with `LC_ALL=C` so a missing repository is recognized by its
message.

Two failures do not sink the identity. A remembered head Git cannot use
(collected, amended away) makes `observe_reusing` walk the full history. An
`origin` Git refuses to show (as with `transfer.credentialsInUrl=die`)
leaves `remote` empty and its reason in `remote_unavailable`, with the root
commits and branch read as usual.

`head` and `branch` are read together before and after the history walk;
when a checkout switches meanwhile the observation is repeated within the
same deadline, so an identity never pairs a commit with a branch it was not
seen on.

`without_credentials`, `root_set` and `repository_of` are the pieces callers
that already hold Git's output use.

It also returns the `KnownRoots` to keep for another observation; `known` is
none for the first. With the same HEAD and shallow
file contents, the roots are reused without walking history. A fast-forward
adds roots from the new history; an unrelated HEAD or changed shallow state
reads the full root set. Branch and remote remain fresh on every observation.
Persist only the returned roots and pass them back for the same repository.
An unavailable walk returns no cache result, never a false empty root set.

History walks use a private copy of the observed shallow boundaries, so a
concurrent fetch cannot change their meaning mid-walk. Replacement objects
and legacy graft files are ignored: reusable roots describe original commit
parents, not a mutable local rewrite of them.
