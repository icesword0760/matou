//! Internal evidence checks only. The owner must freeze inputs, read authoritative
//! state and invalidate the switch nonce on any change (including ABA changes).
#![allow(dead_code)] // Pending owner/host integration.

use std::{cell::Cell, collections::BTreeSet};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Allow,
    Confirm,
    Block,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Identity {
    Fresh, // verified absence of any saved binding
    ResumeExpected(String),
    Unresolved,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Evidence<T> {
    Unsupported,
    Unknown,
    Known(T),
}
use Evidence::*;

/// Complete normalized sets in the same provider/route vocabulary. Unknown
/// dimensions or policies that cannot be represented must yield None.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Permissions {
    pub(crate) writes: BTreeSet<String>, // granted scopes
    pub(crate) approver: String,
    pub(crate) approvals: BTreeSet<String>, // actions requiring approval
    pub(crate) constraints: BTreeSet<String>, // enforced restrictions
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct HandoffSnapshot {
    pub(crate) card: String,
    pub(crate) nonce: u64,
    pub(crate) generation: u64, // source generation throughout the switch
    pub(crate) root: String,
    pub(crate) cwd: String, // effective working directory, independent of project root
    pub(crate) route: String, // provider + account, no credentials
    pub(crate) identity: Identity,
    /// Independent proof of ownership (or confirmed fresh creation on readback).
    /// A saved ID, ID echo or history availability alone never sets this.
    pub(crate) verified: bool,
    pub(crate) model: Evidence<String>,
    pub(crate) tier: Evidence<String>,
    pub(crate) permissions: Option<Permissions>,
    pub(crate) draft: String, // opaque version reference, including empty draft
    /// Can freeze input and preserve the current draft, even when idle.
    pub(crate) can_quiesce: bool,
    /// Can safely perform and verify the actions required by current activity.
    pub(crate) can_settle_activity: bool,
    pub(crate) turn: Evidence<Option<String>>,
    pub(crate) queue: Evidence<Vec<String>>, // ordered versioned item/draft refs
    pub(crate) goal: Evidence<Option<String>>, // active, can produce another turn
    pub(crate) pending: Evidence<Vec<String>>,
    pub(crate) background: Evidence<Vec<String>>,
    pub(crate) operations: Evidence<Vec<String>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LaunchGuarantees {
    pub(crate) target: HandoffSnapshot,
    pub(crate) destination: String,
    pub(crate) args_digest: [u8; 32],
    /// No automatic work, settings mutation or input before admission.
    pub(crate) quiet: bool,
}

fn present(s: &str) -> bool {
    !s.trim().is_empty()
}

fn setting(a: &Evidence<String>, b: &Evidence<String>) -> bool {
    match (a, b) {
        (Unsupported, Unsupported) => true,
        (Known(x), Known(y)) => present(x) && present(y),
        _ => false,
    }
}

fn configuration(a: &HandoffSnapshot, b: &HandoffSnapshot) -> Gate {
    let (Some(old), Some(new)) = (&a.permissions, &b.permissions) else {
        return Gate::Block;
    };
    if !matches!(&a.identity, Identity::Fresh)
        && !matches!(&a.identity,Identity::ResumeExpected(id) if present(id))
    {
        return Gate::Block;
    }
    if [old, new].iter().any(|p| {
        p.writes
            .iter()
            .chain(&p.approvals)
            .chain(&p.constraints)
            .any(|id| !present(id))
    }) || !a.verified
        || a.identity != b.identity
        || a.nonce != b.nonce
        || a.generation != b.generation
        || [&a.card, &a.root, &a.cwd, &a.route, &a.draft, &old.approver]
            .iter()
            .any(|v| !present(v))
        || a.card != b.card
        || a.root != b.root
        || a.cwd != b.cwd
        || a.route != b.route
        || a.draft != b.draft
        || !setting(&a.model, &b.model)
        || !setting(&a.tier, &b.tier)
        || old.approver != new.approver
        || !new.writes.is_subset(&old.writes)
        || !new.approvals.is_superset(&old.approvals)
        || !new.constraints.is_superset(&old.constraints)
    {
        return Gate::Block;
    }
    if old != new || a.model != b.model || a.tier != b.tier {
        Gate::Confirm
    } else {
        Gate::Allow
    }
}

fn clear(items: &Evidence<Vec<String>>) -> bool {
    matches!(items, Unsupported) || matches!(items,Known(v) if v.is_empty())
}

fn idle(s: &HandoffSnapshot) -> bool {
    matches!(s.turn, Unsupported | Known(None))
        && matches!(s.goal, Unsupported | Known(None))
        && clear(&s.queue)
        && clear(&s.pending)
        && clear(&s.background)
        && clear(&s.operations)
}

pub(crate) fn admit_target(expected: &HandoffSnapshot, observed: &HandoffSnapshot) -> Gate {
    if !observed.verified || !idle(observed) {
        return Gate::Block;
    }
    configuration(expected, observed)
}

#[derive(PartialEq, Eq)]
pub(crate) enum Receipt<'a> {
    Paused(&'a str),
    /// Independently verified unexecuted and retained as a separate draft.
    Withdrawn(&'a str),
    Stopped(&'a str),
}
use Receipt::*;

fn required(s: &HandoffSnapshot) -> Option<Vec<Receipt<'_>>> {
    if !clear(&s.pending) || !clear(&s.background) || !clear(&s.operations) {
        return None;
    }
    let mut steps = Vec::new();
    match &s.goal {
        Known(Some(id)) if present(id) => steps.push(Paused(id)),
        Known(None) | Unsupported => {}
        _ => return None,
    }
    match &s.queue {
        Known(items) => {
            let mut seen = BTreeSet::new();
            for id in items {
                if !present(id) || !seen.insert(id) {
                    return None;
                }
                steps.push(Withdrawn(id));
            }
        }
        Unsupported => {}
        Unknown => return None,
    }
    match &s.turn {
        Known(Some(id)) if present(id) => steps.push(Stopped(id)),
        Known(None) | Unsupported => {}
        _ => return None,
    }
    Some(steps)
}

pub(crate) fn preflight(source: &HandoffSnapshot, target: &LaunchGuarantees) -> Gate {
    if !source.can_quiesce
        || !target.target.verified
        || target.args_digest == [0; 32]
        || !target.quiet
        || !present(&target.destination)
        || !idle(&target.target)
    {
        return Gate::Block;
    }
    let Some(steps) = required(source) else {
        return Gate::Block;
    };
    if !steps.is_empty() && !source.can_settle_activity {
        return Gate::Block;
    }
    match configuration(source, &target.target) {
        Gate::Allow if !steps.is_empty() => Gate::Confirm,
        gate => gate,
    }
}

/// Capture only on explicit acceptance. Recheck before touching the source.
pub(crate) struct Confirmation(HandoffSnapshot, LaunchGuarantees);
impl Confirmation {
    pub(crate) fn new(source: &HandoffSnapshot, target: &LaunchGuarantees) -> Option<Self> {
        (preflight(source, target) == Gate::Confirm).then(|| Self(source.clone(), target.clone()))
    }
    pub(crate) fn matches(&self, source: &HandoffSnapshot, target: &LaunchGuarantees) -> bool {
        &self.0 == source && &self.1 == target
    }
}

/// Return only independently retained references, in original queue order.
/// Partial failure must not consume or merge them into the current draft.
pub(crate) fn retained<'a>(source: &'a HandoffSnapshot, receipts: &[Receipt<'_>]) -> Vec<&'a str> {
    let Known(items) = &source.queue else {
        return vec![];
    };
    items
        .iter()
        .map(String::as_str)
        .filter(|id| receipts.contains(&Withdrawn(id)))
        .collect()
}

pub(crate) struct VerifiedLaunch(Cell<Option<LaunchGuarantees>>);

/// Source is the frozen snapshot immediately before the confirmed actions.
/// Receipts must come from that switch only, with no intervening state drift.
pub(crate) fn issue(
    source: &HandoffSnapshot,
    target: &LaunchGuarantees,
    confirmation: Option<&Confirmation>,
    receipts: &[Receipt<'_>],
    released: bool,
) -> Option<VerifiedLaunch> {
    if !released {
        return None;
    }
    match preflight(source, target) {
        Gate::Block => return None,
        Gate::Confirm if !confirmation?.matches(source, target) => return None,
        Gate::Allow if confirmation.is_some() => return None,
        _ => {}
    }
    if required(source)? != receipts {
        return None;
    }
    Some(VerifiedLaunch(Cell::new(Some(target.clone()))))
}

/// Supply final effective settings and current switch identifiers, never the
/// cached plan. Take first so even a rejected launch cannot reuse this ticket.
pub(crate) fn verify_launch(ticket: &VerifiedLaunch, actual: &LaunchGuarantees) -> Gate {
    if ticket.0.take().as_ref() == Some(actual) {
        Gate::Allow
    } else {
        Gate::Block
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn idle() -> HandoffSnapshot {
        HandoffSnapshot {
            card: "card".into(),
            nonce: 7,
            generation: 3,
            root: "/project".into(),
            cwd: "/project/a".into(),
            route: "agent/account".into(),
            identity: Identity::ResumeExpected("session".into()),
            verified: true,
            model: Known("current".into()),
            tier: Unsupported,
            permissions: Some(Permissions {
                writes: BTreeSet::new(),
                approver: "user".into(),
                approvals: BTreeSet::from(["edit".into()]),
                constraints: BTreeSet::from(["org".into()]),
            }),
            draft: "draft-v2".into(),
            can_quiesce: true,
            can_settle_activity: false,
            turn: Known(None),
            queue: Unsupported,
            goal: Unsupported,
            pending: Known(vec![]),
            background: Unsupported,
            operations: Known(vec![]),
        }
    }

    fn plan() -> LaunchGuarantees {
        LaunchGuarantees {
            target: idle(),
            destination: "terminal".into(),
            args_digest: [1; 32],
            quiet: true,
        }
    }

    #[test]
    fn idle_without_freeze_and_draft_preservation_gets_no_ticket() {
        let mut source = idle();
        source.can_quiesce = false;
        assert!(issue(&source, &plan(), None, &[], true).is_none());
        assert_eq!(preflight(&source, &plan()), Gate::Block);
    }

    #[test]
    fn same_root_different_cwd_blocks_at_every_gate() {
        let expected = plan();
        let mut changed = expected.clone();
        changed.target.cwd = "/project/b".into();
        let ticket = issue(&idle(), &expected, None, &[], true).unwrap();
        assert_eq!(
            (
                preflight(&idle(), &changed),
                verify_launch(&ticket, &changed),
                admit_target(&expected.target, &changed.target)
            ),
            (Gate::Block, Gate::Block, Gate::Block)
        );
        assert_eq!(verify_launch(&ticket, &expected), Gate::Block);
    }

    #[test]
    fn both_root_and_cwd_must_be_nonblank_even_when_equal() {
        for change in [
            |s: &mut HandoffSnapshot| s.cwd = "  ".into(),
            |s: &mut HandoffSnapshot| s.root.clear(),
        ] {
            let mut target = plan();
            change(&mut target.target);
            assert_eq!(preflight(&target.target, &target), Gate::Block);
            assert_eq!(admit_target(&target.target, &target.target), Gate::Block);
        }
    }

    #[test]
    fn same_id_is_not_permission_proof() {
        let readonly = idle();
        let mut wider = readonly.clone();
        wider
            .permissions
            .as_mut()
            .unwrap()
            .writes
            .insert("project".into());
        assert_eq!(admit_target(&readonly, &wider), Gate::Block);
        assert_eq!(admit_target(&readonly, &readonly), Gate::Allow);
        for change in [
            |s: &mut HandoffSnapshot| s.permissions = None,
            |s: &mut HandoffSnapshot| s.permissions.as_mut().unwrap().approver = "agent".into(),
            |s: &mut HandoffSnapshot| s.permissions.as_mut().unwrap().approvals.clear(),
            |s: &mut HandoffSnapshot| s.permissions.as_mut().unwrap().constraints.clear(),
            |s: &mut HandoffSnapshot| s.route = "other".into(),
            |s: &mut HandoffSnapshot| s.root = "/else".into(),
            |s: &mut HandoffSnapshot| s.model = Unknown,
            |s: &mut HandoffSnapshot| s.tier = Unknown,
            |s: &mut HandoffSnapshot| s.identity = Identity::ResumeExpected("another".into()),
            |s: &mut HandoffSnapshot| s.pending = Known(vec!["new".into()]),
        ] {
            let mut observed = idle();
            change(&mut observed);
            assert_eq!(admit_target(&readonly, &observed), Gate::Block);
        }
        assert_eq!(admit_target(&wider, &readonly), Gate::Confirm);
        let mut changed = idle();
        changed.model = Known("other".into());
        assert_eq!(admit_target(&readonly, &changed), Gate::Confirm);
        changed.model = Unsupported;
        assert_eq!(admit_target(&readonly, &changed), Gate::Block);
    }

    #[test]
    fn saved_id_missing_history_never_grants_fresh_writes() {
        // Replay availability is deliberately not identity evidence.
        let mut observed = idle();
        observed.verified = false;
        assert_eq!(admit_target(&idle(), &observed), Gate::Block);
        observed.verified = true;
        assert_eq!(admit_target(&idle(), &observed), Gate::Allow);
        let mut fresh = plan();
        fresh.target.identity = Identity::Fresh;
        assert_eq!(preflight(&idle(), &fresh), Gate::Block);
        assert_eq!(preflight(&fresh.target, &fresh), Gate::Allow);
        assert_eq!(admit_target(&fresh.target, &fresh.target), Gate::Allow);
        fresh.target.identity = Identity::Unresolved;
        assert_eq!(preflight(&fresh.target, &fresh), Gate::Block);
    }

    #[test]
    fn queue_goal_change_invalidates_confirmation() {
        let mut busy = idle();
        busy.goal = Known(Some("goal".into()));
        busy.queue = Known(vec!["q1".into(), "q2".into()]);
        busy.turn = Known(Some("turn".into()));
        let target = plan();
        assert_eq!(preflight(&busy, &target), Gate::Block);
        busy.can_settle_activity = true;
        busy.can_quiesce = false;
        assert_eq!(preflight(&busy, &target), Gate::Block);
        busy.can_quiesce = true;
        assert_eq!(preflight(&busy, &target), Gate::Confirm);
        let confirm = Confirmation::new(&busy, &target).unwrap();
        for change in [
            |s: &mut HandoffSnapshot| s.nonce += 1,
            |s: &mut HandoffSnapshot| s.generation += 1,
            |s: &mut HandoffSnapshot| s.goal = Known(None),
            |s: &mut HandoffSnapshot| s.queue = Known(vec!["q2".into()]),
            |s: &mut HandoffSnapshot| s.draft.push('3'),
            |s: &mut HandoffSnapshot| s.pending = Unknown,
        ] {
            let mut now = busy.clone();
            change(&mut now);
            assert!(!confirm.matches(&now, &target));
        }
        let mut changed = target.clone();
        changed.args_digest = [2; 32];
        assert!(!confirm.matches(&busy, &changed));
        assert!(confirm.matches(&busy, &target));
        let mut proofs = vec![
            Paused("goal"),
            Withdrawn("q1"),
            Withdrawn("q2"),
            Stopped("turn"),
        ];
        for n in 0..4 {
            assert!(issue(&busy, &target, Some(&confirm), &proofs[..n], true).is_none());
        }
        assert_eq!(retained(&busy, &proofs[..2]), vec!["q1"]);
        assert_eq!(retained(&busy, &proofs), vec!["q1", "q2"]);
        assert!(issue(&busy, &target, None, &proofs, true).is_none());
        assert!(issue(&busy, &target, Some(&confirm), &proofs, true).is_some());
        busy.nonce += 1;
        let mut current = target.clone();
        current.target.nonce += 1;
        assert!(issue(&busy, &current, Some(&confirm), &proofs, true).is_none());
        busy.nonce -= 1;
        proofs.swap(0, 1);
        assert!(issue(&busy, &target, Some(&confirm), &proofs, true).is_none());
    }

    #[test]
    fn unsafe_start_or_unverified_activity_blocks_before_stop() {
        let mut target = plan();
        target.quiet = false;
        assert_eq!(preflight(&idle(), &target), Gate::Block);
        let mut source = idle();
        source.queue = Unknown;
        assert_eq!(preflight(&source, &plan()), Gate::Block);
        assert!(issue(&idle(), &plan(), None, &[], false).is_none());
    }

    #[test]
    fn actual_launch_must_match_preflight() {
        let target = plan();
        for change in [
            |g: &mut LaunchGuarantees| g.target.model = Known("old".into()),
            |g: &mut LaunchGuarantees| {
                g.target
                    .permissions
                    .as_mut()
                    .unwrap()
                    .writes
                    .insert("project".into());
            },
            |g: &mut LaunchGuarantees| g.target.nonce += 1,
            |g: &mut LaunchGuarantees| g.target.generation += 1,
            |g: &mut LaunchGuarantees| g.destination = "other".into(),
            |g: &mut LaunchGuarantees| g.args_digest = [9; 32],
            |g: &mut LaunchGuarantees| g.quiet = false,
        ] {
            let ticket = issue(&idle(), &target, None, &[], true).unwrap();
            let mut actual = target.clone();
            change(&mut actual);
            assert_eq!(verify_launch(&ticket, &actual), Gate::Block);
            assert_eq!(verify_launch(&ticket, &target), Gate::Block);
        }
        let ticket = issue(&idle(), &target, None, &[], true).unwrap();
        assert_eq!(verify_launch(&ticket, &target), Gate::Allow);
        assert_eq!(verify_launch(&ticket, &target), Gate::Block);
    }

    #[test]
    fn model_change_needs_acceptance_before_launch() {
        let mut target = plan();
        target.target.model = Known("replacement".into());
        assert_eq!(preflight(&idle(), &target), Gate::Confirm);
        assert!(issue(&idle(), &target, None, &[], true).is_none());
        let accepted = Confirmation::new(&idle(), &target).unwrap();
        let ticket = issue(&idle(), &target, Some(&accepted), &[], true).unwrap();
        assert_eq!(verify_launch(&ticket, &target), Gate::Allow);
        assert_eq!(admit_target(&target.target, &target.target), Gate::Allow);
    }

    #[test]
    fn incomplete_evidence_is_not_a_known_policy_or_plan() {
        let mut source = idle();
        source
            .permissions
            .as_mut()
            .unwrap()
            .writes
            .insert("".into());
        assert_eq!(preflight(&source, &plan()), Gate::Block);
        let mut target = plan();
        target.args_digest = [0; 32];
        assert_eq!(preflight(&idle(), &target), Gate::Block);
    }
}
