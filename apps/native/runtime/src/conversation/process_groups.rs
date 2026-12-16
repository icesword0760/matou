use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound::{Excluded, Included};

use super::{EventMeta, ProviderId, TimelineItemId, TurnEndReason};

/// Scoped to a card's in-memory timeline. Stable when members are appended,
/// settled, updated, or removed in favor of a request card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessGroupId {
    pub generation: u64,
    pub anchor_sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessGroupStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    /// The segment closed, but at least one tool has no confirmed outcome.
    Unknown,
}

#[derive(Debug, Clone)]
pub struct ProcessGroupMember {
    pub item_id: TimelineItemId,
    pub sequence: u64,
}

#[derive(Debug)]
pub struct ProcessGroup<'a> {
    pub id: ProcessGroupId,
    pub members: &'a [ProcessGroupMember],
    pub status: ProcessGroupStatus,
    /// Bounded, single-line text from a structured terminal event.
    pub reason: Option<&'a str>,
    pub full_reason: Option<&'a str>,
}

pub(super) struct EndDetail {
    short: String,
    full: String,
}

type Position = (u64, u64);

#[derive(Default)]
pub(super) struct ProcessGroups {
    segments: BTreeMap<Position, Segment>,
    turn_starts: HashMap<(u64, String), u64>,
    turn_ends: HashMap<(u64, String), u64>,
    assistant_boundaries: HashMap<TimelineItemId, u64>,
    represented_by_request: HashSet<(u64, String)>,
    latest_generation: u64,
    pub(super) layout_revision: u64,
}

#[derive(Default)]
struct Segment {
    boundary: Boundary,
    id: Option<ProcessGroupId>,
    members: Vec<ProcessGroupMember>,
}

#[derive(Default)]
pub(super) enum Boundary {
    #[default]
    VisibleRow,
    // Both are outside the group, but can precede a terminal turn frame
    // without taking away its status from the last group.
    Error,
    Background,
    TurnStart,
    TurnEnd(TurnEndReason, Option<EndDetail>),
    LocalStop,
}

impl ProcessGroups {
    pub(super) fn observe_generation(&mut self, generation: u64) {
        self.latest_generation = self.latest_generation.max(generation);
    }

    pub(super) fn start_turn(&mut self, meta: &EventMeta, turn_id: String) {
        let key = (meta.generation, turn_id);
        if self.turn_starts.contains_key(&key) {
            return;
        }
        self.turn_starts.insert(key, meta.sequence);
        self.cut(meta, Boundary::TurnStart);
    }

    pub(super) fn end_turn(
        &mut self,
        meta: &EventMeta,
        turn_id: String,
        reason: TurnEndReason,
        detail: Option<String>,
    ) {
        let key = (meta.generation, turn_id);
        let reason_text =
            detail.and_then(|full| one_line(&full, 160).map(|short| EndDetail { short, full }));
        if let Some(sequence) = self.turn_ends.get(&key) {
            // An idle notification can close the engine before its provider
            // sends the authoritative failed or interrupted turn result.
            let Some(segment) = self.segments.get_mut(&(meta.generation, *sequence)) else {
                return;
            };
            let authoritative = match &segment.boundary {
                Boundary::LocalStop => true,
                Boundary::TurnEnd(TurnEndReason::Completed, _)
                    if meta.provider == ProviderId::Dsh =>
                {
                    reason != TurnEndReason::Completed
                }
                Boundary::TurnEnd(previous, None) => *previous == reason && reason_text.is_some(),
                _ => false,
            };
            if authoritative {
                segment.boundary = Boundary::TurnEnd(reason, reason_text);
            }
            return;
        }
        let latest_start = self
            .segments
            .range((meta.generation, 0)..=(meta.generation, meta.sequence))
            .rev()
            .find(|(_, segment)| matches!(segment.boundary, Boundary::TurnStart))
            .map(|(position, _)| position.1);
        if latest_start.is_some() && self.turn_starts.get(&key).copied() != latest_start {
            return;
        }
        self.turn_ends.insert(key, meta.sequence);
        self.cut(meta, Boundary::TurnEnd(reason, reason_text));
    }

    pub(super) fn stop_turn_locally(&mut self, meta: &EventMeta, turn_id: String) {
        let key = (meta.generation, turn_id);
        if self.turn_ends.contains_key(&key) {
            return;
        }
        self.turn_ends.insert(key, meta.sequence);
        self.cut(meta, Boundary::LocalStop);
    }

    pub(super) fn assistant_visible(&mut self, id: &TimelineItemId, meta: &EventMeta) {
        if let Some(&previous) = self.assistant_boundaries.get(id) {
            if previous <= meta.sequence {
                return;
            }
            self.remove_assistant_boundary(id);
        }
        self.assistant_boundaries.insert(id.clone(), meta.sequence);
        self.cut(meta, Boundary::VisibleRow);
    }

    pub(super) fn remove_assistant_boundary(&mut self, id: &TimelineItemId) {
        if let Some(previous) = self.assistant_boundaries.remove(id) {
            let position = (id.generation, previous);
            if let Some(old) = self.segments.remove(&position) {
                let preceding = self.segment_before(position);
                let segment = self.segments.entry(preceding).or_default();
                segment.id = segment.id.or(old.id);
                if !old.members.is_empty() {
                    self.layout_revision += 1;
                }
                segment.members.extend(old.members);
            }
        }
    }

    pub(super) fn cut(&mut self, meta: &EventMeta, boundary: Boundary) {
        self.cut_at(meta.generation, meta.sequence, boundary);
    }

    pub(super) fn cut_at(&mut self, generation: u64, sequence: u64, boundary: Boundary) {
        let position = (generation, sequence);
        if self.segments.contains_key(&position) {
            return;
        }
        let preceding = self.segment_before(position);
        let mut following = Segment {
            boundary,
            ..Segment::default()
        };
        if let Some(segment) = self.segments.get_mut(&preceding) {
            let index = segment
                .members
                .partition_point(|member| member.sequence < sequence);
            if index < segment.members.len() {
                self.layout_revision += 1;
                following.members = segment.members.split_off(index);
                following.id =
                    if index == 0 || segment.id.is_some_and(|id| id.anchor_sequence >= sequence) {
                        segment.id.take()
                    } else {
                        Some(ProcessGroupId {
                            generation,
                            anchor_sequence: following.members[0].sequence,
                        })
                    };
                if index > 0 && segment.id.is_none() {
                    segment.id = Some(ProcessGroupId {
                        generation,
                        anchor_sequence: segment.members[0].sequence,
                    });
                }
            }
        }
        self.segments.insert(position, following);
    }

    pub(super) fn add(&mut self, item_id: TimelineItemId, sequence: u64) {
        let generation = item_id.generation;
        let position = self.segment_before((generation, sequence));
        let segment = self.segments.entry(position).or_default();
        segment.id.get_or_insert(ProcessGroupId {
            generation,
            anchor_sequence: sequence,
        });
        let index = segment
            .members
            .partition_point(|member| member.sequence < sequence);
        segment
            .members
            .insert(index, ProcessGroupMember { item_id, sequence });
    }

    pub(super) fn represented_by_request(&self, generation: u64, tool_id: &str) -> bool {
        self.represented_by_request
            .contains(&(generation, tool_id.to_owned()))
    }

    pub(super) fn represent_by_request(
        &mut self,
        meta: &EventMeta,
        tool_id: String,
        member_sequence: Option<u64>,
    ) {
        self.represented_by_request
            .insert((meta.generation, tool_id));
        if let Some(sequence) = member_sequence {
            let position = self.segment_before((meta.generation, sequence));
            if let Some(segment) = self.segments.get_mut(&position)
                && let Ok(index) = segment
                    .members
                    .binary_search_by_key(&sequence, |member| member.sequence)
            {
                segment.members.remove(index);
                self.layout_revision += 1;
            }
        }
    }

    pub(super) fn get(
        &self,
        generation: u64,
        sequence: u64,
        settled: impl Fn(&TimelineItemId) -> bool,
    ) -> Option<ProcessGroup<'_>> {
        let position = self.segment_before((generation, sequence));
        let segment = self.segments.get(&position)?;
        segment
            .members
            .binary_search_by_key(&sequence, |member| member.sequence)
            .ok()?;
        let mut next = self
            .segments
            .range((Excluded(position), Included((generation, u64::MAX))));
        let following = next.next().map(|(_, segment)| segment);
        let closed = following.is_some() || generation < self.latest_generation;
        let mut terminal = following;
        while terminal.is_some_and(|segment| {
            segment.members.is_empty()
                && matches!(segment.boundary, Boundary::Background | Boundary::Error)
        }) {
            terminal = next.next().map(|(_, segment)| segment);
        }
        let (status, detail) = match terminal.map(|segment| &segment.boundary) {
            Some(Boundary::LocalStop) => (ProcessGroupStatus::Interrupted, None),
            Some(Boundary::TurnEnd(TurnEndReason::Failed, detail)) => {
                (ProcessGroupStatus::Failed, detail.as_ref())
            }
            Some(Boundary::TurnEnd(TurnEndReason::Interrupted, detail)) => {
                (ProcessGroupStatus::Interrupted, detail.as_ref())
            }
            _ if !closed => (ProcessGroupStatus::Running, None),
            _ if segment
                .members
                .iter()
                .all(|member| settled(&member.item_id)) =>
            {
                (ProcessGroupStatus::Completed, None)
            }
            _ => (ProcessGroupStatus::Unknown, None),
        };
        Some(ProcessGroup {
            id: segment.id?,
            members: &segment.members,
            status,
            reason: detail.map(|detail| detail.short.as_str()),
            full_reason: detail.map(|detail| detail.full.as_str()),
        })
    }

    fn segment_before(&self, position: Position) -> Position {
        let first = (position.0, 0);
        self.segments
            .range(first..position)
            .next_back()
            .map_or(first, |(&position, _)| position)
    }
}

/// Group headers use only bounded, whitespace-normalized structured strings.
pub fn one_line(text: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let mut result = String::new();
    let mut length = 0;
    for part in text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
    {
        if !result.is_empty() {
            result.push(' ');
            length += 1;
        }
        for c in part.chars() {
            if length >= max_chars {
                let prefix: String = result.chars().take(max_chars - 1).collect();
                return Some(format!("{}…", prefix.trim_end()));
            }
            result.push(c);
            length += 1;
        }
    }
    (!result.is_empty()).then_some(result)
}
