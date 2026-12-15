# Authored history generator

`history(n)` is a proptest strategy for histories of up to `n` authored
records: new records, revisions, forks, conflict resolutions, resolutions
of the current heads of two records into the first by root (as one
uniqueness slot's conflicting values are resolved), withdrawals of
revisions and roots, and withdrawals of withdrawals. Withdrawing such a
resolver brings back the other record's head. Every link names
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
