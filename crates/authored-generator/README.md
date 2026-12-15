# Authored history generator

`history(n)` is a proptest strategy for histories of up to `n` authored
records: new records, revisions, forks, conflict resolutions, withdrawals
of revisions and roots, and withdrawals of withdrawals.
`history_across_roots(n)` also resolves the current heads of two records
into the first by root, as one uniqueness slot's conflicting values are
resolved, and withdraws such resolvers, which brings back the other
record's head. Its records carry no slots; a product replaying it must
store the two records as holders of one slot of a single-valued kind. Every link names
an earlier record, so generated withdrawals never form a cycle.

Polylogue and Sinex use this crate as a development dependency. They replay
these histories into their stores and compare their stored current revisions with
`authored::History::states`, including arrival orders different from the
record order. `WITHDRAWAL` names the generated withdrawal kind; other
records use `note`.

The generator has its own crate so enabling a test strategy never changes
the runtime `authored` crate's features or brings proptest into a package.
Its tests retain an independent whole-history statement of which revisions are current
rule as their oracle.
