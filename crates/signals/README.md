# signals

How Polylogue and Sinex tell the operator, and agents, about something they
did not ask for at that moment. A **watch rule** is a watched query with a
delivery rule. Both products use one rule schema, one evaluator, one interrupt budget and one design for desktop notifications, so
the operator's attention is spent by one set of rules on each host.

Each product supplies what is its own: what a rule's query can read (its
catalog), its occurrence keys, where rules and deliveries are stored, its
outlets, and its table of shipped rules (on each product's operations or
interfaces page).

## The rule

| Field | Meaning |
|---|---|
| `id`, `revision` | stable identity and revision. Rules are insert-only versions, and each delivery names the revision that fired |
| `name` | display label, unique per product |
| `query` | the watched query: `query:<hash>` or a saved query's name (a product may accept more, such as Sinex's `analysis:<recipe>`) |
| `fires` | `on_new`: each new matching row, once. `on_change` with `what` = `membership` (default), `ranking` or `top_k` (with `k`). `on_threshold` with `value` and `compare` (`<`, `>`): once per crossing into the condition. `at` a local time: once per logical day |
| `for` | how long a row must keep matching before the rule fires, judged against the read-time clock. A rule with `for` is a current-state rule |
| `min_change` | for `on_change`: how many rows must join or leave before a report (default 1) |
| `deliver` | `notice`; `value` (a number written to a configured target); `action` (a configured command run outside the daemon, with the triggering reference as its last argument); or `ask` with `instrument: NAME`, a notice that carries a self-report question and accepts an answer ([elicitation](#elicitation); decided target, not built) |
| `target` / `command` | for `value` and `action`: a name from the deployment's signal configuration. A rule can use only what the operator configured |
| `interrupt` | whether a notice is shown as a desktop notification. Default `false` for every author, so whether a rule interrupts never depends on who wrote it; shipped rules declare their own |
| `quiet_hours` | when interrupting notices wait; the global quiet hours apply when the rule names none |
| `rate_limit` | a count per window; deliveries past it go to the next brief, marked "rate limit" |
| `fresh_within` | how old a triggering fact may be and still interrupt; default the rule's own window (`for`, the threshold's window) or 15 minutes for rules that fire on single rows. An older fact, such as one a device held while it was offline, is delivered passively ([late facts](#the-decision-function)); decided target, not built: `Rule` does not accept it yet |
| `scope` | optional: the repository, session or source the notices concern, for sending to a brief |
| `to` | optional recipients besides the operator's inbox: `session:REF`, `@alias` or `role:NAME`; a session query is frozen into its sessions when the rule is written |
| `enabled` | on or off |
| author, `via` | computed by the daemon, never supplied |

Every author may write, revise, enable and withdraw rules, agents included.
A rule is an authored record, written through each product's own surface:

- Polylogue stores a rule as a `notice_rule` annotation. `save NAME --watch`
  writes a watch, `note RULE-JSON --as notice_rule` on the watched selection
  writes any rule, and `edit` and `withdraw` revise and take it back.
- Sinex stores a rule as a `signal.rule` event, written and inspected today <!-- plain-words: allow (Sinex event kind) -->
  with `sinexctl watch add|list|enable|disable|remove`.

How a product waits on a query, replays a rule over history, and lets the
operator acknowledge or defer a delivery is that product's interface (Sinex:
`--wait`, `read --view backtest`, `judge`); the semantics are this crate's.

- A **watch** is a rule with `fires: on_change` and `deliver: notice`; there is
  no second watch mechanism.
- **`follow`** is the same evaluator delivered to an open connection, with
  nothing recorded and no baseline: rows already matching are its first
  messages. **`wait`** is follow with an exit, and **`backtest`** replays a
  rule over stored history (below).
- **Shipped rules** are data in the product's code, listed and read like
  authored rules, with no author record. An authored rule with the same name
  replaces the shipped one; withdrawing it brings the shipped one back;
  disabling is an authored revision with `enabled: false`. Shipped rules count
  as the operator's for the interrupt budget. Only a shipped rule declares an
  `urgency` (`critical` only where captured data is being lost now) or
  `inhibits` other rules; an authored revision of a shipped rule loses both.
- No delivery starts or resumes an agent session (default; open operator
  question): every agent run traces to an explicit address or launch. The
  product names its agent launchers, and `refuse_agent_launchers` refuses a
  configured action command that is one of them, at startup.

## Evaluation

Each statement is tested by the conformance suite that
each product runs against its own catalog and occurrence keys.

- **Logical occurrences.** Each row a rule sees carries a stable occurrence ID
  and a condition period (one stretch of it), keyed by the product
  (Polylogue: the logical work session; Sinex: the citation). A trigger is the pair (rule identity and revision,
  occurrence and period), and a trigger fires at most once. Re-parsing,
  replaying or re-importing, which produce new readings of the same
  occurrence, never fire again.
- **No self-amplification.** A rule's input never includes deliveries made by
  watch rules, or text a product injected into an agent session, so a recap
  of a notice cannot fire a notice.
- **Baseline.** Rows observed before a rule starts that were already eligible
  form its baseline and never fire. A new revision cancels the rule's pending
  work and takes the current matches as a new baseline without replaying them.
  `replace_rule` takes the owner's captured observation instant explicitly.
  Fresh adoption must not precede the evaluator checkpoint. A scheduled
  revision starts at that instant, even if the checkpoint has not advanced
  during idle time. Adoption does not advance or fire the old revision.
  Identical active-revision retries preserve the
  original baseline and held occurrences, including a retry whose frozen
  observation now precedes the checkpoint; a changed body requires a newer
  revision. Observations for a revision cannot precede its adoption. Withdrawing
  a rule cancels its pending work.
- **Causality.** Only observed rows count. A row becomes eligible at the later
  of its observation and a known effective start. When the start is unknown,
  observation supplies eligibility for scheduling, baselines and matching.
  An explicit future start or end contributes a wakeup only after the evaluator
  sees the row. A `for` duration begins at eligibility, and an end at or before
  the deadline prevents a present-state reminder.
- **Current and historical.** A current-state rule (any rule with `for`, and
  any rule over live state) rechecks at dispatch (the moment the host policy
  decides a notice and passes it on; `AdvanceOutput` in code is what one advance
  dispatches) that the row still matches; a
  reminder whose condition stopped being true before dispatch is cancelled. A
  historical rule's match survives the row's later end.
- **Duration.** A `for` rule fires at its deadline with no new data, and fires
  nothing if the row stops matching first. A new period of the same
  occurrence rearms it.
- **Changes.** `on_change` compares complete evaluations of the watched query;
  the first is the baseline. Membership compares row sets, ranking compares
  order, `top_k` compares the first `k`. A change of scores alone, or of the
  displayed page alone, never fires. Each report says which of the three
  changed.
- **Minimum change and cooldown.** An `on_change` rule reports only when at
  least `min_change` rows joined or left. After a report, further changes
  within one hour wait and are summarised in the next report, largest change
  first. The cooldown is measured from the kept baseline's run time, so it
  survives restarts with no other record.
- **Thresholds.** `on_threshold` fires on a false-to-true crossing; the first
  sample is the baseline; recovery rearms it.
- **Incomplete while catching up.** A rule evaluated while the data it reads
  is behind (the product's status is not up to date for it) reports
  `incomplete`, never a change and never a firing.
- **Dispatch rechecks.** At dispatch the host policy rechecks that the rule is
  enabled at that revision, that a current-state condition has not cleared,
  that the producer is up to date, the quiet hours and the interrupt budget.
- **Quiet hours.** An interrupting delivery inside quiet hours is held to
  their end; a passive notice is not held. The delivery's basis (the rows and
  their observation) is fixed when it matched, not when it is released. Rate
  limits count actual routings.
- **Downtime.** After the daemon was down, the evaluator takes in what was
  observed during the downtime without dispatching anything for past
  instants, then evaluates overdue work at the resumed clock: a current
  condition still true is delivered once, now; a condition that ended during
  the downtime is not delivered.
- **Rebuilding a lost checkpoint.** `Evaluator::rebuild` starts from the
  rules and the triggers of the deliveries already stored, then replays
  stored observations; it never produces a delivery identity that exists. A
  threshold rule whose condition is already true when rebuilt cannot tell a
  missed crossing from its baseline and reports `rearmed_late`.
- **Partition invariance.** Advancing the evaluator through any partition of
  a time interval produces the same output as one advance over it.

## Reports and the host deliverer

The evaluator never shows anything. Each advance produces **reports**: a rule
fired (`Fired`, with its basis fixed at match time), a current-state
condition cleared (`Cleared`), a rule's active revision (`Rule`) or
withdrawal (`Withdrawn`), a delivery retracted (`Retracted`), and the
product's **progress** (`Progress`: up to date as of an instant, except the
rules whose data is behind).

A product whose writer refuses a delivery because its cited basis changed (a
privacy policy epoch, a cited reading archived by a replay) calls
`Evaluator::retract(delivery, at)`. At `at`, after the observations up to
then, the evaluator forgets that one firing and reports `Retracted`; the host
policy drops its held or dispatched copy and dispatches again any consequences folded
under it. The same evaluation fires the trigger again, under the same
identity and from the current rows, if the rule still finds it: an
occurrence still in a new-row rule's result, including a current-state
condition still true. A threshold, change or daily firing is keyed by its
crossing, change or day, so it fires again only on a new one. The rule's
other deliveries are untouched, and budget and rate-limit charges of an
earlier dispatch stand.

The **host policy** (`HostPolicy`) is the one deliverer on a host. It takes in
reports from every product's evaluator and notices from other producers,
holds what must wait, rechecks at dispatch, applies the rate limits and the
interrupt budget, and dispatches each notice:

- **Standalone,** a product advances its evaluator with its own host policy
  (`Evaluator::advance`), at every causal boundary of both, so any partition
  of an interval gives the same output.
- **Primary mode,** Polylogue advances without a host (`Evaluator::reports`)
  and sends its reports to Sinex as ordinary facts; Sinex's host policy takes
  them in with its own. A forwarded current-state notice whose producer has
  not confirmed being up to date through the instant it fired is held as
  `incomplete`, never shown; once the producer has, the notice is dispatched at
  any later dispatch, since an ended condition arrives as `Cleared`. Polylogue shows one notice itself: Sinex being unreachable or
  refusing its writes, because that path is what is broken.
- **Other producers** (`sinexctl notify`) submit a `ProducerNotice`: a
  delivery of the implicit rule `producer:<name>` with author class
  `producer`, inside the budget and passive unless it asks to interrupt. A
  notice with the same `key` replaces the earlier notification in place;
  `clears: KEY` closes it.

There is no transfer of attempts between owners and no per-effect policy
callback: deliveries travel as facts, conditions end with `Cleared`, and the
policy decides once, at dispatch.

## The decision function

`decide(notice, attention) → show | send-away | hold(until, reason) |
passive(reason)` is a pure function. Every delivery stores the decision, the
attention it was taken under and its holds, so "why did this interrupt me"
and "why didn't it" are both answered by the record (`Delivery::why`:
`held 11m (deep work) · budget 2 of 4 this hour · shown`). The first rule
that applies decides:

1. Not interrupting: `passive (rule is passive)`.
2. Folded into an open root cause: `passive (caused by delivery:X)`.
3. Late (decided target, not built; `decide` skips this step): the
   triggering fact's own time is older than the rule's
   `fresh_within` when the rule fires (it arrived late, for example from a
   producer that held it while out of contact): `passive (late, held N)`.
   The delivery is recorded and states its lateness; a week of held facts
   never becomes a wall of interruptions on reconnection.
4. `critical`: shown now, and also sent away if the operator is away and an
   away command is configured. Never held, never deferred.
5. An agent's or producer's notice with the budget spent:
   `passive (interrupt budget spent)`.
6. Inside quiet hours (the rule's own, else the host's) or an explicit
   `quiet until T`: held until their end.
7. The subject is on screen (one of the notice's references is in the
   focused window): `passive (on screen)`, never counted as seen.
8. The operator is away: sent away when an away command exists, otherwise
   held until presence returns and released into one summary.
9. Deep work: held for the next breakpoint, at most 25 minutes from when it
   first waited (`DeepWorkDeferral`: agents and producers, all notices, or
   never). Only agents' and producers' notices wait (default; open operator
   question).
10. Otherwise shown.

**Attention** is the deliverer's snapshot: an explicit quiet period,
presence, the focused window's references, deep work, whether a breakpoint
happens now, the budget used, whether an away command exists, and the
deep-work setting. Products feed it as timed `AttentionInput` facts, which
apply at their instant like evaluations. Every input has an unknown value,
`unknown` presence never counts as away, and with every input unknown
dispatch is quiet hours and the budget alone: attention only removes
interruptions.

Value and action deliveries are not dispatched; their decision is `run`.

## Inhibition and grouping

A shipped rule may declare `inhibits: [rule names]` of its own product, in
the scope `host` or `source` (the delivery's `scope`). While it has an open
current-state occurrence (held or shown), interrupting deliveries of those
rules are recorded and dispatched `passive (caused by delivery:X)`, and the
product renders them as lines of the root's notification. When the root
clears, inhibited occurrences that are still current are shown at once as one
grouped notification. Inhibition never changes whether a delivery is
recorded, only whether it interrupts. Authored rules neither inhibit nor are
exempt.

Notifications are grouped as before: one per occurrence, updated with
`replaces_id`; a rule's further open occurrences fold into one summary
notification. **Summaries** (`Summary`) stand for several deliveries and are
replaced in place by the next of their kind: the budget summary (notices held
passive in the last hour), the away summary at the operator's return (each
notice once, as held, sent away, cleared or acknowledged), and the
consequences of a cleared root.

## Outcomes

A delivery never changes. What happens to it later is an **outcome**
appended to it: an outlet's attempt (`unknown`, `delivered`,
`not_sent:<reason>`), `shown`, `updated`, `closed` (expired, dismissed,
cleared, replaced), `opened` (via desktop, web or CLI), `acknowledged`,
`snoozed until T`, `acted` (a rule-supplied action chosen, with its key),
`released` (a snoozed or folded notice dispatched again),
`cleared`, and `seen` (displayed to an explicit consumer; previews, on-screen
suppression and agent reads never count). `DeliveryState::fold` gives a
delivery's state.

Acts go through the host policy: `acknowledge` (a held notice is dispatched
passive), `snooze(delivery, until)` (at `until` a current-state notice is
shown again only if its condition still holds; a historical one as is). Only a
notice that interrupted and whose notification has not closed, cleared or been
acknowledged can be snoozed. `HostPolicy::apply_receipt` applies what the
desktop deliverer reports: Snooze holds the notice for `SNOOZE` (one hour, the
button's label), Acknowledge acknowledges it, and every other event appends its
outcomes.

- **Releasing holds.** A notice held for quiet hours or deep work is decided
  again whenever the attention it was held under changes: quiet ending early
  (`quiet off`), deep work ending, presence changing, a breakpoint, or new
  settings (`HostPolicy::set_settings`). One whose reason ended is dispatched
  at that instant.

## Watches, wait and backtest

- A **watch** is a rule with `fires: on_change` and `deliver: notice`; the
  product supplies the query that defines "changed" for a reference.
- **`Wait`** returns at the instant `Follow` with the same arguments would
  emit its first message (or, with `until: empty`, at the first complete
  evaluation with no rows), or at its required timeout with the last
  evaluation. It records nothing.
- **`backtest`** replays rules over stored observations and attention facts:
  the deliveries they would have made, each with the decision it would have
  received. For a rule enabled at one revision throughout, it equals what the
  live evaluator and host policy produced. It writes nothing.

## Desktop notifications

Desktop notifications are part of the design and are built as one coherent channel, not as an add-on. (ruling 2026-10-28, cc:ee52794c-8a9e-43b6-9fbc-9749c7e78e8f:3ae3257e-e70a-433a-be97-d1222670c284).

- **Transport:** the freedesktop Notifications interface
  (`org.freedesktop.Notifications`, specification 1.2) on the session bus,
  for notices whose decision interrupts and for summaries. `Outlets::of`
  maps a decision to the desktop, the away command, or both.
- **Content:** summary `<subject> · <what>` on one line; the body is the
  evidence and the folded consequences; `app_name` the product,
  `category` `<product>.<rule>`, `desktop-entry` the product's web app,
  `x-<product>-delivery` the delivery ID, `transient` for notices that should
  not stay in the server's history, `resident` for current-state notices
  that their condition closes.
- **One notification per occurrence,** replaced in place; a cleared
  condition closes it (`CloseNotification`).
- **Urgency:** `normal`; `critical` (no expiry) only for critical notices.
- **Actions,** when the server reports the `actions` capability: `default`
  (Open), `snooze`, `acknowledge`, and rule-supplied actions (Live sessions:
  Approve, Deny). The `ActivationToken` the server sends before
  `ActionInvoked` comes with the Open event; the deliverer runs the
  deployment's open command with the reference as its last argument and the
  token in `XDG_ACTIVATION_TOKEN`, so focus moves under Wayland's activation
  rules. Without the capability the body names the command to run.
- **Own notifications:** Sinex's D-Bus source marks a captured notification
  carrying an `x-<product>-delivery` hint as a signal origin
  (`signal_origin`), so no rule reads the products' own notifications.
- **Outcome:** an attempt starts `unknown`; a returned notification ID records
  `delivered`; an error records `not_sent:<reason>`, including
  `no_notification_server`. A `not_sent` desktop attempt is retried once
  under the same identity when the notification service appears. A
  `delivered` notice is never shown again automatically, and an `unknown`
  attempt (no answer within the deadline) is not resent. A slow notification
  server never holds a writer.
- **Away command:** a command named in deployment configuration receives each
  sent-away notice as JSON on standard input, with a deadline. Exit 0 records
  `delivered`.

## Elicitation

Decided target (2026-11-01), not built. Elicitation is a signal with an
answer, so whatever the operator decides about prompts is configuration, not
a second mechanism. Which prompts may be sent, and when, is an open operator
question; until it is answered no `ask` rule is enabled and nothing is asked.

- An **instrument** is a named, revisioned, short question set that the
  product declares as an authored record: items with an `id`, a `prompt`, an
  answer type (`scale(min, max, labels)`, `choice`, `multi`, `duration`,
  `text`, skip allowed) and an `expires_after` (default 30 minutes). An
  instrument may declare `max_per_day`; it is the instrument's own limit,
  because answer quality, not attention, sets it.
- A **prompt** is a delivery of a rule with `deliver: ask` and an
  instrument. Its trigger is the rule's ordinary `fires`: `on_new` over a
  product unit for event-triggered prompts, `at` with a declared `jitter`
  window for random-time ones. Its `interrupt` and the decision function apply
  unchanged.
- An **answer** is the product's own self-report record with the prompt
  delivery as its parent; the delivery gains the outcome `answered`. Answer
  channels, in the order the notification server allows: notification
  actions for scale and choice items (one click), inline reply where the
  server reports that capability, the web inbox, the product's CLI, and MCP
  elicitation in a harness that supports it.
- A prompt not answered by `expires_after` gets the outcome `missed`, and an
  answer after it is recorded as `late`. A missed prompt is never imputed.
- Instruments are for the operator's self-reports only. An agent that needs
  the operator pings `@operator` in its product; that ping is an
  agent-authored notice under the budget.

## Configuration

Deployment configuration (the products' Nix modules, configuration file or
environment) names the value targets, action commands and the away command;
a rule can reach only those. Quiet hours, the interrupt budget and the
deep-work deferral are changeable settings of the deliverer's product.

## Rust interface and product adoption

`Rule` contains only authored fields. Products stamp `ActiveRule.version`,
`author`, `via` and, for shipped rules, `shipped`, and set `live` when the
query reads current state. `Rule::validate` checks deployment target and
command names; `effective_rules` overlays authored rules on shipped defaults
by product and name. `Rule` derives JSON Schema for help and schema
rendering. `fires` serializes as `"on_new"`,
`{"on_change":{"what":"membership","k":null}}`,
`{"on_threshold":{"value":10,"compare":">"}}` or `{"at":{"minute":600}}`.
Durations accept milliseconds or strings such as `20m`; quiet hours are
`{"from":1320,"to":480}` in local civil minutes, resolved through the query
language's `DaySetting` by `DayCalendar`.

A product queues a complete `Evaluation` for each watched query, with all
pages joined in query order. Its `at` is the observation checkpoint, and each
`Row` names the logical `Occurrence` and period, its original observation,
its optional effective start and end, a reference, and evidence. Unknown
starts are `null` in checkpoints and firing evidence. Existing numeric
starts still read and serialize as numbers. Delivered signals and injected
context are marked by `Origin` and excluded before any mode evaluates. A
newly installed query is incomplete until its first
complete evaluation. The deterministic delivery ID hashes the product, rule
ID and revision, occurrence and period.

`Evaluator::observed_row` looks up an occurrence in the revision's last
complete answer. A product can reuse its observation times while attaching
fresh evidence to each sample. `HostPolicy::submit_fired` reports whether the
host accepted a single firing. This lets a forwarding adapter keep the
original report citation when a duplicate arrives. Batch `absorb` uses the
same decision.

Products persist the `Evaluator` checkpoint with the reports it produced, and
the deliverer's `HostPolicy` atomically with the deliveries, outcomes and
summaries each advance returns. Both expose their complete serialized state
through `JsonSchema`. Runtime wakeups combine the evaluator's and host
policy's `next_due`; neither is a polling interval. The host policy's
`next_due` is never before its clock: work that became due while no advance
ran (a forwarded firing for an earlier instant, a hold released while time
only passed) is due now, and an advance dispatches it at the advance's
instant. One `HostPolicy::advance(at)` visits every queued attention fact and
hold end before `at` at its own instant.

Products execute `value` and `action` deliveries through the configured target
and command, outside their writer, with an unknown `DeliveryReceipt` committed
before the effect. Interrupting notices and summaries go to
[`signal_delivery::run`](../signal-delivery/README.md) through a channel,
never through a writer lock; desktop acts come back as receipts, which the
product passes to its host policy (`HostPolicy::apply_receipt`) and records
the outcomes returned. A chosen rule-supplied action is recorded `acted`; the
product carries it out through its operation table as the operator's act with
`via: desktop`. Neither product declares a rule-supplied action yet.
