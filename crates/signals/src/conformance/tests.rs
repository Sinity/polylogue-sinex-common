use crate::{HostPolicy, conformance};

#[test]
fn morning_outage_is_one_notification_and_sig_inhibit_folds() {
    conformance::morning_outage_is_one_notification_and_sig_inhibit_folds(HostPolicy::new);
}

#[test]
fn sig_inhibit_shipped_only() {
    conformance::sig_inhibit_shipped_only(HostPolicy::new);
}

#[test]
fn sig_away_summary_once() {
    conformance::sig_away_summary_once(HostPolicy::new);
}

#[test]
fn sig_on_screen_is_passive_not_seen() {
    conformance::sig_on_screen_is_passive_not_seen(HostPolicy::new);
}

#[test]
fn sig_snooze_rechecks_and_sig_outcomes_append_only() {
    conformance::sig_snooze_rechecks_and_sig_outcomes_append_only(HostPolicy::new);
}

#[test]
fn sig_external_notice_budgeted_and_cleared_by_key() {
    conformance::sig_external_notice_budgeted_and_cleared_by_key(HostPolicy::new);
}

#[test]
fn sig_forwarded_stale_holds() {
    conformance::sig_forwarded_stale_holds(HostPolicy::new);
}

#[test]
fn sig_forwarded_progress_at_firing_releases_at_later_dispatch() {
    conformance::sig_forwarded_progress_at_firing_releases_at_later_dispatch(HostPolicy::new);
}

#[test]
fn sig_forwarded_progress_behind_firing_holds() {
    conformance::sig_forwarded_progress_behind_firing_holds(HostPolicy::new);
}

#[test]
fn sig_deferral_bounded() {
    conformance::sig_deferral_bounded(HostPolicy::new);
}

#[test]
fn sig_own_notifications_excluded() {
    conformance::sig_own_notifications_excluded(HostPolicy::new);
}

#[test]
fn stored_budget_keeps_its_field_name() {
    conformance::stored_budget_keeps_its_field_name();
}

#[test]
fn stored_open_notice_keeps_its_dispatched_field_name() {
    conformance::stored_open_notice_keeps_its_dispatched_field_name(HostPolicy::new);
}

#[test]
fn an_overdue_forwarded_firing_is_due_now_and_does_not_hide_later_work() {
    conformance::an_overdue_forwarded_firing_is_due_now_and_does_not_hide_later_work(
        HostPolicy::new,
    );
}

#[test]
fn one_advance_applies_a_breakpoint_queued_inside_it() {
    conformance::one_advance_applies_a_breakpoint_queued_inside_it(HostPolicy::new);
}

#[test]
fn ending_quiet_or_deep_work_releases_held_notices_when_it_ends() {
    conformance::ending_quiet_or_deep_work_releases_held_notices_when_it_ends(HostPolicy::new);
}

#[test]
fn changing_settings_decides_held_notices_again() {
    conformance::changing_settings_decides_held_notices_again(HostPolicy::new);
}

#[test]
fn desktop_snooze_holds_a_shown_notice_until_the_snooze_ends() {
    conformance::desktop_snooze_holds_a_shown_notice_until_the_snooze_ends(HostPolicy::new);
}

#[test]
fn replay_neither_replaces_the_latest_notice_nor_repeats_a_clear() {
    use super::{Utc, at};
    use crate::{HostSettings, InterruptBudget, Outcome, ProducerNotice};
    let mut host = HostPolicy::new(
        HostSettings::default(),
        InterruptBudget {
            per_hour: 2,
            charged: vec![],
        },
    );
    let notice = |id: &str, key: &str, clear: Option<&str>| ProducerNotice {
        producer: "jobs".into(),
        id: id.into(),
        key: key.into(),
        title: id.into(),
        body: String::new(),
        reference: None,
        interrupt: false,
        clears: clear.map(str::to_owned),
    };
    let first = notice("one", "job", Some("other"));
    host.submit(first.clone(), at(10, 0));
    host.advance(at(10, 0), &Utc);
    host.submit(notice("two", "job", None), at(10, 1));
    let latest = host.advance(at(10, 1), &Utc).deliveries[0].id().to_owned();
    host.submit(notice("three", "other", None), at(10, 2));
    host.advance(at(10, 2), &Utc);
    host.submit(first, at(10, 3));
    let replay = host.advance(at(10, 3), &Utc);
    host.submit(notice("", "", Some("job")), at(10, 4));
    let cleared = host.advance(at(10, 4), &Utc);
    assert_eq!(cleared.outcomes[0].delivery, latest);
    assert_eq!(cleared.outcomes[0].outcome, Outcome::Cleared);
    assert!(replay.is_empty());
}
