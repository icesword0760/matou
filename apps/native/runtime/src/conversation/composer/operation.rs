use crate::protocol::ConversationDraft;
use std::collections::{HashMap, hash_map::Entry};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    Registered,
    Rejected,
    Accepted,
    Applied,
    Unchanged,
    NoHistory,
    Failed,
    Unknown,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Registration {
    New,
    Existing(Progress),
    Conflict,
    Invalid,
}

#[derive(PartialEq, Eq)]
pub(crate) enum ExpectedEvidence {
    CorrelatedCompletion,
    AuthoritativeReadback,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) op_id: String,
    // Owner-issued identity includes the native session and connection generation.
    pub(crate) scope_id: String,
    // Canonical action and expected business value, never a display label.
    pub(crate) action: String,
    pub(crate) target: String,
    pub(crate) expected: ExpectedEvidence,
    // UTF-8 byte range. Menu actions leave this unset.
    pub(crate) consume: Option<Range<usize>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Event<'a> {
    // Local validation or definitive non-delivery, never a generic provider error.
    Rejected,
    Accepted,
    TurnEnded,
    Timeout,
    Disconnected,
    // Only action-specific outcomes from the provider qualify here.
    Applied,
    Unchanged,
    NoHistory,
    Failed,
    // Effective value from the authoritative source, never a cached or requested value.
    Readback(&'a str),
}

#[derive(Clone, Copy)]
pub(crate) struct OperationFact<'a> {
    pub(crate) op_id: &'a str,
    pub(crate) scope_id: &'a str,
    pub(crate) action: &'a str,
    pub(crate) native_id: Option<&'a str>,
    pub(crate) event: Event<'a>,
}

pub(crate) struct Operation {
    request: Request,
    source: ConversationDraft,
    native_id: Option<String>,
    progress: Progress,
}

impl Operation {
    // The owner retains this map across submissions. Only New permits a first write.
    pub(crate) fn register(
        operations: &mut HashMap<String, Self>,
        request: Request,
        source: &ConversationDraft,
    ) -> Registration {
        if [
            &request.op_id,
            &request.scope_id,
            &request.action,
            &request.target,
            &source.generation,
        ]
        .iter()
        .any(|key| key.trim().is_empty())
            || source.text.len() > 64 * 1024
            || request
                .consume
                .as_ref()
                .is_some_and(|r| r.is_empty() || source.text.get(r.clone()).is_none())
        {
            return Registration::Invalid;
        }
        match operations.entry(request.op_id.clone()) {
            Entry::Occupied(entry) => {
                let old = entry.get();
                if old.request == request && old.matches_source(source) {
                    Registration::Existing(old.progress)
                } else {
                    Registration::Conflict
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(Self {
                    request,
                    source: source.clone(),
                    native_id: None,
                    progress: Progress::Registered,
                });
                Registration::New
            }
        }
    }

    // Called from the trusted request mapping, never inferred from an unsolicited event.
    pub(crate) fn bind_native(&mut self, id: &str) -> bool {
        if id.trim().is_empty() {
            return false;
        }
        self.native_id.get_or_insert_with(|| id.to_owned()) == id
    }

    pub(crate) fn observe(&mut self, fact: &OperationFact<'_>) -> Progress {
        if !matches!(
            self.progress,
            Progress::Registered | Progress::Accepted | Progress::Unknown
        ) || fact.op_id != self.request.op_id
            || fact.scope_id != self.request.scope_id
            || fact.action != self.request.action
            || (fact.native_id.is_some() && fact.native_id != self.native_id.as_deref())
        {
            return self.progress;
        }

        self.progress = match fact.event {
            Event::Rejected => Progress::Rejected,
            Event::Accepted if self.progress == Progress::Unknown => Progress::Unknown,
            Event::Accepted => Progress::Accepted,
            Event::TurnEnded | Event::Timeout | Event::Disconnected => Progress::Unknown,
            Event::Readback(value)
                if self.request.expected == ExpectedEvidence::AuthoritativeReadback
                    && value == self.request.target =>
            {
                Progress::Applied
            }
            Event::Readback(_) => Progress::Unknown,
            _ if fact.native_id.is_none() => Progress::Unknown,
            Event::Applied if self.request.expected == ExpectedEvidence::CorrelatedCompletion => {
                Progress::Applied
            }
            Event::Applied => Progress::Unknown,
            Event::Unchanged => Progress::Unchanged,
            Event::NoHistory => Progress::NoHistory,
            Event::Failed => Progress::Failed,
        };
        self.progress
    }

    fn matches_source(&self, current: &ConversationDraft) -> bool {
        self.source.generation == current.generation
            && self.source.version == current.version
            && self.source.text == current.text
    }

    pub(crate) fn can_consume(&self, current: &ConversationDraft) -> bool {
        self.progress == Progress::Applied
            && self.request.consume.is_some()
            && self.matches_source(current)
    }

    pub(crate) fn consumable_range(&self, current: &ConversationDraft) -> Option<Range<usize>> {
        if self.can_consume(current) {
            self.request.consume.clone()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> ConversationDraft {
        ConversationDraft {
            view: Default::default(),
            generation: "a".into(),
            version: 3,
            text: "/compact 继续".into(),
        }
    }

    fn request() -> Request {
        Request {
            op_id: "op".into(),
            scope_id: "card-session-1".into(),
            action: "compact".into(),
            target: "boundary-2".into(),
            expected: ExpectedEvidence::CorrelatedCompletion,
            consume: Some(0..8),
        }
    }

    fn fact(event: Event<'_>) -> OperationFact<'_> {
        OperationFact {
            op_id: "op",
            scope_id: "card-session-1",
            action: "compact",
            native_id: Some("n"),
            event,
        }
    }

    fn registered() -> Operation {
        let mut ops = HashMap::new();
        assert_eq!(
            Operation::register(&mut ops, request(), &draft()),
            Registration::New
        );
        let mut op = ops.remove("op").unwrap();
        assert!(op.bind_native("n"));
        op
    }

    #[test]
    fn completed_before_ack_is_terminal() {
        let mut op = registered();
        let done = fact(Event::Applied);
        assert_eq!(op.observe(&done), Progress::Applied);
        assert_eq!(op.observe(&fact(Event::Accepted)), Progress::Applied);
        assert_eq!(op.observe(&done), Progress::Applied);
        assert_eq!(op.observe(&fact(Event::Failed)), Progress::Applied);
        assert_eq!(op.consumable_range(&draft()), Some(0..8));
    }

    #[test]
    fn new_generation_same_version_preserves_text() {
        let mut op = registered();
        op.observe(&fact(Event::Applied));
        let other_generation = ConversationDraft {
            generation: "b".into(),
            ..draft()
        };
        assert!(!op.can_consume(&other_generation));
        assert!(!op.can_consume(&ConversationDraft {
            version: 4,
            ..draft()
        }));
        assert!(!op.can_consume(&ConversationDraft {
            text: "新稿".into(),
            ..draft()
        }));
    }

    #[test]
    fn acceptance_and_turn_end_are_not_business_results() {
        let mut op = registered();
        assert_eq!(op.observe(&fact(Event::Accepted)), Progress::Accepted);
        assert!(!op.can_consume(&draft()));
        assert_eq!(op.observe(&fact(Event::TurnEnded)), Progress::Unknown);
        assert_eq!(op.observe(&fact(Event::Accepted)), Progress::Unknown);
        assert!(!op.can_consume(&draft()));
    }

    #[test]
    fn unrelated_results_cannot_settle_the_operation() {
        let mut op = registered();
        assert!(!op.bind_native("other"));
        let done = fact(Event::Applied);
        for unrelated in [
            OperationFact {
                op_id: "other",
                ..done
            },
            OperationFact {
                scope_id: "card-session-2",
                ..done
            },
            OperationFact {
                action: "model",
                ..done
            },
            OperationFact {
                native_id: Some("other"),
                ..done
            },
        ] {
            assert_eq!(op.observe(&unrelated), Progress::Registered);
        }
        assert!(!op.can_consume(&draft()));
        assert_eq!(op.observe(&done), Progress::Applied);
    }

    #[test]
    fn no_history_failure_and_rejection_are_distinct_and_final() {
        for (event, expected) in [
            (Event::NoHistory, Progress::NoHistory),
            (Event::Failed, Progress::Failed),
            (Event::Rejected, Progress::Rejected),
            (Event::Unchanged, Progress::Unchanged),
        ] {
            let mut op = registered();
            assert_eq!(op.observe(&fact(event)), expected);
            assert_eq!(op.observe(&fact(Event::Applied)), expected);
            assert!(!op.can_consume(&draft()));
        }
    }

    #[test]
    fn timeout_retry_only_returns_the_prior_result() {
        let mut ops = HashMap::new();
        assert_eq!(
            Operation::register(&mut ops, request(), &draft()),
            Registration::New
        );
        let op = ops.get_mut("op").unwrap();
        assert!(op.bind_native("n"));
        assert_eq!(op.observe(&fact(Event::Timeout)), Progress::Unknown);
        assert_eq!(
            Operation::register(&mut ops, request(), &draft()),
            Registration::Existing(Progress::Unknown)
        );
        let changed_evidence = Request {
            expected: ExpectedEvidence::AuthoritativeReadback,
            ..request()
        };
        assert_eq!(
            Operation::register(&mut ops, changed_evidence, &draft()),
            Registration::Conflict
        );
        let changed = Request {
            target: "boundary-3".into(),
            ..request()
        };
        assert_eq!(
            Operation::register(&mut ops, changed, &draft()),
            Registration::Conflict
        );
        assert_eq!(
            Operation::register(
                &mut ops,
                request(),
                &ConversationDraft {
                    generation: "b".into(),
                    ..draft()
                }
            ),
            Registration::Conflict
        );
        let op = ops.get_mut("op").unwrap();
        assert!(!op.can_consume(&draft()));
        assert_eq!(op.observe(&fact(Event::Applied)), Progress::Applied);
    }

    #[test]
    fn compact_requires_correlated_completion_even_with_matching_readback() {
        let mut op = registered();
        for native_id in [None, Some("n")] {
            let boundary = OperationFact {
                native_id,
                ..fact(Event::Readback("boundary-2"))
            };
            assert_eq!(op.observe(&boundary), Progress::Unknown);
            assert_eq!(op.consumable_range(&draft()), None);
        }
        assert_eq!(op.observe(&fact(Event::Applied)), Progress::Applied);
        assert_eq!(op.consumable_range(&draft()), Some(0..8));
    }

    #[test]
    fn setting_requires_authoritative_scoped_target_readback() {
        let mut ops = HashMap::new();
        let setting = Request {
            action: "model".into(),
            target: "model-b".into(),
            expected: ExpectedEvidence::AuthoritativeReadback,
            consume: Some(0..14),
            ..request()
        };
        let source = ConversationDraft {
            text: "/model model-b".into(),
            ..draft()
        };
        assert_eq!(
            Operation::register(&mut ops, setting, &source),
            Registration::New
        );
        let op = ops.get_mut("op").unwrap();
        assert!(op.bind_native("n"));
        let success = OperationFact {
            action: "model",
            ..fact(Event::Applied)
        };
        let verified = OperationFact {
            native_id: None,
            event: Event::Readback("model-b"),
            ..success
        };
        for wrong in [
            success,
            OperationFact {
                native_id: None,
                ..success
            },
            OperationFact {
                scope_id: "old",
                ..verified
            },
            OperationFact {
                event: Event::Readback("model-a"),
                ..verified
            },
        ] {
            assert_eq!(op.observe(&wrong), Progress::Unknown);
            assert!(!op.can_consume(&source));
        }
        assert_eq!(op.observe(&verified), Progress::Applied);
        assert!(op.can_consume(&source));
    }

    #[test]
    fn menu_does_not_consume_text_and_invalid_ranges_are_rejected() {
        let mut ops = HashMap::new();
        for range in [0..10, 2..2, 0..99] {
            let bad = Request {
                consume: Some(range),
                ..request()
            };
            assert_eq!(
                Operation::register(&mut ops, bad, &draft()),
                Registration::Invalid
            );
        }
        let menu = Request {
            consume: None,
            ..request()
        };
        assert_eq!(
            Operation::register(&mut ops, menu, &draft()),
            Registration::New
        );
        let op = ops.get_mut("op").unwrap();
        assert!(op.bind_native("n"));
        assert_eq!(op.observe(&fact(Event::Applied)), Progress::Applied);
        assert!(!op.can_consume(&draft()));
    }

    #[test]
    fn registration_checks_byte_limit_and_identity_before_writing() {
        let mut ops = HashMap::new();
        let mut source = ConversationDraft {
            text: "é".repeat(32768),
            ..draft()
        };
        source.text.push('x');
        assert_eq!(
            Operation::register(&mut ops, request(), &source),
            Registration::Invalid
        );
        source.text.pop();
        let missing = Request {
            scope_id: " ".into(),
            ..request()
        };
        assert_eq!(
            Operation::register(&mut ops, missing, &source),
            Registration::Invalid
        );
        assert_eq!(
            Operation::register(&mut ops, request(), &source),
            Registration::New
        );
        let op = ops.get_mut("op").unwrap();
        assert!(!op.bind_native(""));
        assert_eq!(op.observe(&fact(Event::Applied)), Progress::Registered);
        assert!(op.bind_native("n"));
        assert_eq!(op.observe(&fact(Event::Disconnected)), Progress::Unknown);
        assert!(!op.can_consume(&source));
    }
}
