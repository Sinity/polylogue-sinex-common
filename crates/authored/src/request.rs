//! Atomic requests: one request carries several writes, numbered
//! `<request>.<n>`, which are placed together or not at all.
//!
//! A [`Plan`] places each write against the product's links plus the
//! request's own earlier writes: explicit bases are checked for staleness,
//! uniqueness slots turn a write into a revision of the record that holds the
//! slot, and withdrawals must name records that exist. The product then
//! commits [`Planned::records`] in one transaction and recomputes its stored
//! current revisions for [`Planned::affected_roots`]. A plan that refused any write
//! never yields records.
use crate::current_revisions::{CurrentRevisions, CurrentRevisionsError, Links, affected_roots};
use crate::record::{Header, IdentityError, Revision, Target};
use crate::uniqueness::{Holders, Unique, UniqueSlot, WhenHeld};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// The ID of the n-th of `count` writes in a request (n from 1): the request
/// ID in its written form, followed by `.<n>` when the request has several
/// writes. The written form escapes `%`, `.` and `@` as `%25`, `%2E` and
/// `%40`, so a write ID never contains `@`, a request of one write never
/// contains `.`, and distinct (request, n, count) never share an ID whatever
/// characters the request ID holds. A request ID without those characters
/// is its own written form.
pub fn write_id(request: &str, n: usize, count: usize) -> String {
    let mut id = String::with_capacity(request.len());
    for c in request.chars() {
        match c {
            '%' => id.push_str("%25"),
            '.' => id.push_str("%2E"),
            '@' => id.push_str("%40"),
            c => id.push(c),
        }
    }
    numbered(id, n, count)
}

/// Appends a write's number to an ID already in written form.
fn numbered(mut id: String, n: usize, count: usize) -> String {
    if count != 1 {
        id.push('.');
        id.push_str(&n.to_string());
    }
    id
}

/// What a write naming a base that is no longer current does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnStale {
    /// Refuse the request, naming the current heads. Commands from the CLI,
    /// MCP and the web refuse.
    Refuse,
    /// Write it anyway as another head, a visible conflict. Markup and
    /// imports fork, so the order of arrival cannot change the result.
    Fork,
}

/// How a request arrived, computed by the product: the author and channel
/// come from the authenticated caller, never from the request's content, and
/// every record of the request carries them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    pub author: String,
    pub via: String,
    /// The writer's clock, Unix milliseconds.
    pub at: i64,
    pub on_stale: OnStale,
}

/// One write of a request, after the product has validated its shape.
#[derive(Debug, Clone, PartialEq)]
pub struct Write<B> {
    pub kind: String,
    pub key: Option<String>,
    pub value: Option<serde_json::Value>,
    /// The product's own part of the record.
    pub body: B,
    /// Explicit bases: the write is a revision of these revisions, all of one
    /// record or of records holding one of the write's slots.
    pub revises: Vec<Revision>,
    pub withdraws: Vec<Target>,
    /// The slots of the written content, from the kind's
    /// [`Uniqueness`](crate::Uniqueness); `None` for a kind with many.
    pub unique: Option<Unique>,
}

/// One planned record: its header, the product's body and the slots it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Record<B> {
    pub header: Header,
    pub body: B,
    pub slots: Vec<UniqueSlot>,
}

/// Where a write went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placed {
    /// A record was written; `revised` is empty for a new record.
    Written {
        revision: Revision,
        revised: Vec<Revision>,
    },
    /// The slot already says this; nothing was written.
    Already { heads: Vec<Revision> },
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal<E> {
    #[error("{base} is not current; current: {}", list(.heads))]
    Stale {
        base: Revision,
        heads: Vec<Revision>,
    },
    #[error("base {0} does not exist")]
    UnknownBase(Revision),
    #[error("withdrawal target {0} does not exist")]
    UnknownTarget(Target),
    #[error("one revision revises one record, or records holding one slot; bases name several: {}", list(.0))]
    BasesSpanRoots(Vec<Revision>),
    #[error("the slot is held by several records: {}", list(.holders))]
    Ambiguous { holders: Vec<Revision> },
    #[error("the slot is held by another record: {}", list(.holders))]
    SlotTaken { holders: Vec<Revision> },
    #[error("the request declared {declared} writes and carries {written}")]
    Count { declared: usize, written: usize },
    #[error("write {0} of this request was refused")]
    Abandoned(usize),
    #[error("withdrawals of {0} form a cycle")]
    Cycle(Revision),
    #[error("reading links failed")]
    Links(E),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

fn list(revisions: &[Revision]) -> String {
    revisions
        .iter()
        .map(Revision::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl<E> From<CurrentRevisionsError<E>> for Refusal<E> {
    fn from(error: CurrentRevisionsError<E>) -> Self {
        match error {
            CurrentRevisionsError::Source(error) => Refusal::Links(error),
            CurrentRevisionsError::Cycle(revision) => Refusal::Cycle(revision),
        }
    }
}

/// A refusal with the number (from 1) of the write that caused it.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("write {write}: {refusal}")]
pub struct Refused<E> {
    pub write: usize,
    pub refusal: Refusal<E>,
}

/// A request placed in full, ready to commit in one transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned<B> {
    pub records: Vec<Record<B>>,
    /// One entry per write, in order.
    pub placed: Vec<Placed>,
    /// The roots whose stored current revisions the commit must recompute.
    pub affected_roots: BTreeSet<String>,
}

/// Places the writes of one request in order. Each write sees the earlier
/// ones, so a later write may revise or withdraw an earlier write's record.
pub struct Plan<'a, S: Holders, B> {
    request: String,
    count: usize,
    arrival: Arrival,
    view: Overlay<'a, S>,
    bodies: Vec<B>,
    placed: Vec<Placed>,
    refused: Option<usize>,
}

impl<'a, S: Holders, B> Plan<'a, S, B> {
    /// A plan for request `request` of `count` writes over the product's
    /// current links. `request` is in written form: the request ID passed
    /// through [`write_id`] as a request of one write, or the ID of one write
    /// the product numbered itself. A write whose ID is not a valid ID is
    /// refused.
    pub fn new(
        request: impl Into<String>,
        count: usize,
        arrival: Arrival,
        store: &'a mut S,
    ) -> Self {
        Self {
            request: request.into(),
            count,
            arrival,
            view: Overlay {
                store,
                pending: Vec::new(),
            },
            bodies: Vec::new(),
            placed: Vec::new(),
            refused: None,
        }
    }

    /// Places the next write. After any refusal the request is abandoned:
    /// later writes and [`Plan::finish`] are refused too.
    pub fn add(&mut self, write: Write<B>) -> Result<Placed, Refused<S::Error>> {
        let n = self.placed.len() + 1;
        if let Some(first) = self.refused {
            return Err(Refused {
                write: n,
                refusal: Refusal::Abandoned(first),
            });
        }
        match self.place(n, write) {
            Ok(placed) => {
                self.placed.push(placed.clone());
                Ok(placed)
            }
            Err(refusal) => {
                self.refused = Some(n);
                Err(Refused { write: n, refusal })
            }
        }
    }

    fn place(&mut self, n: usize, write: Write<B>) -> Result<Placed, Refusal<S::Error>> {
        if n > self.count {
            return Err(Refusal::Count {
                declared: self.count,
                written: n,
            });
        }
        let id = numbered(self.request.clone(), n, self.count);
        Revision::first(id.as_str())?;
        for target in &write.withdraws {
            if !self.exists(target)? {
                return Err(Refusal::UnknownTarget(target.clone()));
            }
        }
        let slots = write
            .unique
            .as_ref()
            .map(|unique| unique.slots.clone())
            .unwrap_or_default();
        let (root, revised) = if !write.revises.is_empty() {
            let root = self.check_bases(&write.revises, &slots)?;
            if self.arrival.on_stale == OnStale::Refuse {
                let revised_roots: BTreeSet<&str> = write
                    .revises
                    .iter()
                    .map(|base| base.root.as_str())
                    .collect();
                let holders = self.current_holders(&slots)?;
                let others: Vec<Revision> = holders
                    .into_values()
                    .flatten()
                    .filter(|holder| !revised_roots.contains(holder.root.as_str()))
                    .collect();
                if !others.is_empty() {
                    return Err(Refusal::SlotTaken { holders: others });
                }
            }
            let mut revised = write.revises.clone();
            revised.sort();
            revised.dedup();
            (root, revised)
        } else if let Some(unique) = &write.unique {
            let holders = self.current_holders(&unique.slots)?;
            match holders.len() {
                0 => (id.clone(), Vec::new()),
                1 => {
                    let (root, heads) = holders.into_iter().next().expect("one holder");
                    if unique.when_held == WhenHeld::Already {
                        return Ok(Placed::Already { heads });
                    }
                    // Every head of the record is revised, which also
                    // resolves a conflict.
                    let heads = CurrentRevisions::new(&mut self.view).heads(&root)?;
                    (root, heads)
                }
                _ if self.shared_slot(&unique.slots, holders.keys())?.is_some() => {
                    // Several records hold one slot (each written first where
                    // the other was not yet seen): a conflict. An equal write
                    // is already there on every channel. Otherwise a forking
                    // channel adds another record; a refusing one revises
                    // every head of every holder, which resolves the conflict
                    // into the first record.
                    if unique.when_held == WhenHeld::Already {
                        return Ok(Placed::Already {
                            heads: holders.into_values().flatten().collect(),
                        });
                    }
                    if self.arrival.on_stale == OnStale::Fork {
                        (id.clone(), Vec::new())
                    } else {
                        let mut graph = CurrentRevisions::new(&mut self.view);
                        let mut heads = Vec::new();
                        for root in holders.keys() {
                            heads.extend(graph.heads(root)?);
                        }
                        heads.sort();
                        let root = holders.into_keys().next().expect("several holders");
                        (root, heads)
                    }
                }
                _ if self.arrival.on_stale == OnStale::Fork => (id.clone(), Vec::new()),
                _ => {
                    return Err(Refusal::Ambiguous {
                        holders: holders.into_values().flatten().collect(),
                    });
                }
            }
        } else {
            (id.clone(), Vec::new())
        };
        let header = Header {
            root,
            rev: id,
            kind: write.kind,
            key: write.key,
            value: write.value,
            author: self.arrival.author.clone(),
            via: self.arrival.via.clone(),
            at: Some(self.arrival.at),
            revises: revised.iter().cloned().collect(),
            withdraws: write.withdraws.into_iter().collect(),
        };
        let revision = header.revision();
        self.view.pending.push((header, slots));
        self.bodies.push(write.body);
        Ok(Placed::Written { revision, revised })
    }

    fn exists(&mut self, target: &Target) -> Result<bool, Refusal<S::Error>> {
        let revisions = self.view.revisions(target.root()).map_err(Refusal::Links)?;
        Ok(match target {
            Target::Root(_) => !revisions.is_empty(),
            Target::Revision(revision) => revisions.contains(revision),
        })
    }

    /// Checks that the bases exist, share one root or one slot of the
    /// write, and (when refusing stale writes) are current. Returns the root
    /// the revision belongs to: the bases' root, or for bases of several
    /// records holding one slot, the first of them, so one revision naming
    /// every head resolves the conflict.
    fn check_bases(
        &mut self,
        bases: &[Revision],
        slots: &[UniqueSlot],
    ) -> Result<String, Refusal<S::Error>> {
        let roots: BTreeSet<String> = bases.iter().map(|base| base.root.clone()).collect();
        if roots.len() > 1 && self.shared_slot(slots, roots.iter())?.is_none() {
            let mut bases = bases.to_vec();
            bases.sort();
            return Err(Refusal::BasesSpanRoots(bases));
        }
        let root = roots.first().expect("bases are not empty").clone();
        for base in bases {
            if !self.exists(&Target::Revision(base.clone()))? {
                return Err(Refusal::UnknownBase(base.clone()));
            }
        }
        if self.arrival.on_stale == OnStale::Refuse {
            let mut graph = CurrentRevisions::new(&mut self.view);
            for base in bases {
                if !graph.current(base)? {
                    return Err(Refusal::Stale {
                        base: base.clone(),
                        heads: graph.heads(&base.root)?,
                    });
                }
            }
        }
        Ok(root)
    }

    /// A slot of the write that every one of `roots` holds with a current
    /// revision, if any: those records are then one slot's conflicting
    /// values, not records about different things.
    fn shared_slot<'r>(
        &mut self,
        slots: &[UniqueSlot],
        roots: impl Iterator<Item = &'r String>,
    ) -> Result<Option<UniqueSlot>, Refusal<S::Error>> {
        let roots: BTreeSet<&String> = roots.collect();
        for slot in slots {
            let holding: BTreeSet<String> = self
                .current_holders(std::slice::from_ref(slot))?
                .into_keys()
                .collect();
            if roots.iter().all(|root| holding.contains(*root)) {
                return Ok(Some(slot.clone()));
            }
        }
        Ok(None)
    }

    /// The current records holding any of the slots, grouped by root.
    fn current_holders(
        &mut self,
        slots: &[UniqueSlot],
    ) -> Result<BTreeMap<String, Vec<Revision>>, Refusal<S::Error>> {
        let mut holders = BTreeSet::new();
        for slot in slots {
            holders.extend(self.view.holders(slot).map_err(Refusal::Links)?);
        }
        let mut graph = CurrentRevisions::new(&mut self.view);
        let mut by_root: BTreeMap<String, Vec<Revision>> = BTreeMap::new();
        for holder in holders {
            if graph.current(&holder)? {
                by_root.entry(holder.root.clone()).or_default().push(holder);
            }
        }
        Ok(by_root)
    }

    /// The placed request. Refused when any write was refused or fewer
    /// writes than declared were added.
    pub fn finish(self) -> Result<Planned<B>, Refused<S::Error>> {
        if let Some(first) = self.refused {
            return Err(Refused {
                write: first,
                refusal: Refusal::Abandoned(first),
            });
        }
        if self.placed.len() != self.count {
            return Err(Refused {
                write: self.placed.len(),
                refusal: Refusal::Count {
                    declared: self.count,
                    written: self.placed.len(),
                },
            });
        }
        let Plan {
            mut view,
            bodies,
            placed,
            ..
        } = self;
        // Pending holds only written records; report the caller's write
        // number, which also counts writes placed as already present.
        let written = placed
            .iter()
            .enumerate()
            .filter(|(_, placed)| matches!(placed, Placed::Written { .. }))
            .map(|(index, _)| index + 1);
        let mut roots = BTreeSet::new();
        for (index, write) in (0..view.pending.len()).zip(written) {
            let header = view.pending[index].0.clone();
            roots.extend(affected_roots(&mut view, &header).map_err(|error| Refused {
                write,
                refusal: Refusal::Links(error),
            })?);
        }
        let records = view
            .pending
            .into_iter()
            .zip(bodies)
            .map(|((header, slots), body)| Record {
                header,
                body,
                slots,
            })
            .collect();
        Ok(Planned {
            records,
            placed,
            affected_roots: roots,
        })
    }
}

/// The product's links with the request's earlier writes added.
struct Overlay<'a, S> {
    store: &'a mut S,
    pending: Vec<(Header, Vec<UniqueSlot>)>,
}

impl<S: Holders> Links for Overlay<'_, S> {
    type Error = S::Error;

    fn revisions(&mut self, root: &str) -> Result<Vec<Revision>, Self::Error> {
        let mut found = self.store.revisions(root)?;
        found.extend(
            self.pending
                .iter()
                .filter(|(header, _)| header.root == root)
                .map(|(header, _)| header.revision()),
        );
        Ok(found)
    }

    fn revisers(&mut self, revision: &Revision) -> Result<Vec<Revision>, Self::Error> {
        let mut found = self.store.revisers(revision)?;
        found.extend(
            self.pending
                .iter()
                .filter(|(header, _)| header.revises.contains(revision))
                .map(|(header, _)| header.revision()),
        );
        Ok(found)
    }

    fn withdrawers(&mut self, target: &Target) -> Result<Vec<Revision>, Self::Error> {
        let mut found = self.store.withdrawers(target)?;
        found.extend(
            self.pending
                .iter()
                .filter(|(header, _)| header.withdraws.contains(target))
                .map(|(header, _)| header.revision()),
        );
        Ok(found)
    }

    fn revises(&mut self, revision: &Revision) -> Result<Vec<Revision>, Self::Error> {
        match self
            .pending
            .iter()
            .find(|(header, _)| &header.revision() == revision)
        {
            Some((header, _)) => Ok(header.revises.iter().cloned().collect()),
            None => self.store.revises(revision),
        }
    }

    fn withdraws(&mut self, record: &Revision) -> Result<Vec<Target>, Self::Error> {
        match self
            .pending
            .iter()
            .find(|(header, _)| &header.revision() == record)
        {
            Some((header, _)) => Ok(header.withdraws.iter().cloned().collect()),
            None => self.store.withdraws(record),
        }
    }
}

impl<S: Holders> Holders for Overlay<'_, S> {
    fn holders(&mut self, slot: &UniqueSlot) -> Result<Vec<Revision>, Self::Error> {
        let mut found = self.store.holders(slot)?;
        found.extend(
            self.pending
                .iter()
                .filter(|(_, slots)| slots.contains(slot))
                .map(|(header, _)| header.revision()),
        );
        Ok(found)
    }
}

/// The content hash of a request, for idempotent retries. Object keys are
/// sorted before hashing, so the digest does not depend on how a map was
/// built or which serializer features a build enables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
pub struct RequestDigest(pub [u8; 32]);

impl RequestDigest {
    pub fn of<T: Serialize + ?Sized>(content: &T) -> Result<Self, serde_json::Error> {
        // The stored digest uses the JSON value accepted by serde_json.
        // Keep that normalization before encoding the untagged identity.
        let value = serde_json::to_value(content)?;
        let bytes = canonical_json::canonical_json(&value)
            .map_err(<serde_json::Error as serde::ser::Error>::custom)?;
        Ok(Self(*blake3::hash(&bytes).as_bytes()))
    }
}
