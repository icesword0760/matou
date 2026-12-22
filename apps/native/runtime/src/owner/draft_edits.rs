//! Card-local provenance. Only the owner can create an append boundary.
//! Text interpretation belongs to submit, never to this edit path.
use super::{ConversationCard, ConversationFault, MAX_CONVERSATION_DRAFT};
use crate::protocol::DraftEdit;
use std::{collections::VecDeque, sync::Arc};

const INVALID: ConversationFault = ConversationFault("INVALID_REQUEST", "Invalid draft edit");
const HISTORY_LIMIT: usize = 32;

struct Snapshot {
    anchors: Vec<(uuid::Uuid, usize)>,
    group: u64,
    text: String,
    offsets: Vec<usize>,
    uncertain: Vec<usize>,
}

#[derive(Clone, Default)]
pub(super) struct History {
    undo: VecDeque<Arc<Snapshot>>,
    redo: VecDeque<Arc<Snapshot>>,
    pub(super) uncertain: Vec<usize>,
    // Older evidence can be unavailable even if the current text has no slash.
    legacy_risk: bool,
    // Only eviction from this generation can leave an unverified undo
    // below the snapshots. A restored base starts a fresh edit history.
    expired: bool,
    // Plain drafts need no text snapshots. Keep the possible direction and
    // depth independently from the bounded, verified part of the history.
    older_undo: usize,
    older_redo: usize,
    last_group: Option<u64>,
}

impl History {
    // Missing provenance only follows the actual restored slash bytes.
    // New paths elsewhere in this draft need no exception.
    pub(super) fn restored(text: &str) -> Self {
        Self {
            legacy_risk: true,
            uncertain: text.match_indices('/').map(|(i, _)| i).collect(),
            ..Self::default()
        }
    }

    fn save(&mut self, group: u64, text: &str, offsets: &[usize], anchors: &[(uuid::Uuid, usize)]) {
        self.redo.clear();
        self.older_redo = 0;
        if self.older_undo == 0 {
            self.expired = false;
        }
        if self.last_group.replace(group) == Some(group) {
            return;
        }
        if anchors.is_empty()
            && !self.expired
            && self.undo.is_empty()
            && offsets.is_empty()
            && self.uncertain.is_empty()
        {
            self.older_undo += 1;
            return;
        }
        if self.undo.len() == HISTORY_LIMIT {
            self.undo.pop_front();
            self.older_undo += 1;
            self.expired = true;
        }
        self.undo.push_back(Arc::new(Snapshot {
            group,
            anchors: anchors.to_vec(),
            text: text.into(),
            offsets: offsets.into(),
            uncertain: self.uncertain.clone(),
        }));
    }
}

// One predecessor, owned by this desktop pipe. Move the provenance along
// with the text so a racing range/undo is validated against its actual base.
pub(super) struct SubmittedDraft {
    generation: String,
    version: u64,
    text: String,
    offsets: Vec<usize>,
    history: History,
}

impl ConversationCard {
    pub(super) fn clear_submission(&mut self, local: bool) {
        let previous =
            (local && self.composer.subscribed() && !self.materials.occupied()).then(|| {
                SubmittedDraft {
                    generation: self.draft.generation.clone(),
                    version: self.draft.version,
                    text: std::mem::take(&mut self.draft.text),
                    offsets: std::mem::take(&mut self.append_offsets),
                    history: std::mem::take(&mut self.history),
                }
            });
        self.set_draft(String::new());
        self.composer.cleared = previous;
    }

    pub(super) fn edit_from_desktop(
        &mut self,
        generation: &str,
        version: u64,
        request_id: Option<u64>,
        composing: bool,
        text: String,
        edits: Option<&[DraftEdit]>,
    ) -> Result<(), ConversationFault> {
        // State-only IME messages can share the submitted version. A duplicate
        // of one sent before SubmitDraft cannot reopen the cleared draft.
        let fresh = request_id.is_some_and(|id| id > self.composer.last_edit);
        if let Some(id) = request_id.filter(|_| fresh && generation == self.draft.generation) {
            self.composer.last_edit = id;
        }
        let previous = self.composer.cleared.take();
        if let Err(fault) = self.validate_draft(Some(generation), Some(version), false) {
            let Some(base) = previous.filter(|base| {
                fresh
                    && generation == self.draft.generation
                    && generation == base.generation
                    && version == base.version
                    && version.checked_add(1) == Some(self.draft.version)
                    && !self.materials.occupied()
                    && edits.is_some_and(|ops| {
                        (composing || !ops.is_empty())
                            && !ops.iter().any(|op| matches!(op, DraftEdit::Restore))
                    })
            }) else {
                return Err(fault);
            };
            let next = self.draft.version.checked_add(1).ok_or(INVALID)?;
            self.draft.text = base.text;
            self.append_offsets = base.offsets;
            self.history = base.history;
            let result = self.edit_draft(text, edits);
            if result.is_err() {
                self.draft.text.clear();
                self.append_offsets.clear();
                self.history = History::default();
            } else {
                // Restoring even an unmarked IME base supersedes the clear.
                self.draft.version = next;
            }
            return result;
        }
        if self.materials.occupied() && edits.is_none() {
            return Err(ConversationFault::BUSY);
        }
        self.edit_draft(text, edits)
    }

    pub(super) fn edit_draft(
        &mut self,
        text: String,
        edits: Option<&[DraftEdit]>,
    ) -> Result<(), ConversationFault> {
        if text.len() > MAX_CONVERSATION_DRAFT {
            return Err(INVALID);
        }
        let old = &self.draft.text;
        if edits.is_none_or(<[DraftEdit]>::is_empty) && text == *old {
            return Ok(());
        }
        if self.materials.occupied()
            && edits.is_none_or(|ops| {
                !matches!(ops, [DraftEdit::Restore])
                    && ops.iter().any(|op| matches!(op, DraftEdit::Restore))
            })
        {
            return Err(ConversationFault::BUSY);
        }
        let next = self.draft.version.checked_add(1).ok_or(INVALID)?;
        match edits {
            Some([DraftEdit::Restore]) => {
                self.history = History::restored(&text);
                self.append_offsets.clear();
                for pos in &mut self.materials.anchors {
                    *pos = text.floor_char_boundary((*pos).min(text.len()));
                }
                self.materials.clear_stale_pending(next);
            }
            None => {
                // A legacy full snapshot cannot distinguish identical lines.
                let uncertain = self.history.legacy_risk
                    || self.history.expired
                    || !self.append_offsets.is_empty()
                    || !self.history.uncertain.is_empty()
                    || !self.history.undo.is_empty()
                    || !self.history.redo.is_empty();
                self.history = if uncertain {
                    History::restored(&text)
                } else {
                    History::default()
                };
                self.append_offsets.clear();
                self.materials.clear_stale_pending(next);
            }
            Some([op @ (DraftEdit::Undo { group } | DraftEdit::Redo { group })]) => {
                let h = &mut self.history;
                let undo = matches!(op, DraftEdit::Undo { .. });
                let (from, to, older, opposite) = if undo {
                    (
                        &mut h.undo,
                        &mut h.redo,
                        &mut h.older_undo,
                        &mut h.older_redo,
                    )
                } else {
                    (
                        &mut h.redo,
                        &mut h.undo,
                        &mut h.older_redo,
                        &mut h.older_undo,
                    )
                };
                if let Some(target) = from.back() {
                    if target.group != *group || target.text != text {
                        return Err(INVALID);
                    }
                    let anchors = self.materials.anchored();
                    let restored: Vec<_> = anchors
                        .iter()
                        .map(|(id, pos)| {
                            target
                                .anchors
                                .iter()
                                .find(|(k, _)| k == id)
                                .map(|(_, saved)| text.floor_char_boundary((*saved).min(text.len())))
                                .unwrap_or_else(|| text.floor_char_boundary((*pos).min(text.len())))
                        })
                        .collect();
                    self.materials.anchors = restored;
                    let target = from.pop_back().unwrap();
                    to.push_back(Arc::new(Snapshot {
                        group: *group,
                        anchors,
                        text: std::mem::take(&mut self.draft.text),
                        offsets: std::mem::take(&mut self.append_offsets),
                        uncertain: std::mem::take(&mut h.uncertain),
                    }));
                    self.append_offsets.clone_from(&target.offsets);
                    h.uncertain.clone_from(&target.uncertain);
                } else {
                    if *older == 0 || (undo && h.last_group.is_some_and(|id| id != *group)) {
                        return Err(INVALID);
                    }
                    for pos in &mut self.materials.anchors {
                        *pos = text.floor_char_boundary((*pos).min(text.len()));
                    }
                    *older -= 1;
                    *opposite += 1 + to.len();
                    h.expired |= !self.append_offsets.is_empty()
                        || !h.uncertain.is_empty()
                        || !to.is_empty();
                    if h.expired {
                        h.uncertain = History::restored(&text).uncertain;
                    }
                    self.append_offsets.clear();
                    to.clear();
                }
                h.last_group = if undo {
                    h.undo.back().map(|s| s.group)
                } else {
                    Some(*group)
                };
                self.materials.clear_stale_pending(next);
            }
            Some(ops) => {
                if ops.is_empty() || ops.len() > DraftEdit::LIMIT {
                    return Err(INVALID);
                }
                let mut history = self.history.clone();
                let mut anchors = self.materials.anchored();
                let mut offsets = self.append_offsets.clone();
                let mut buffer = std::borrow::Cow::Borrowed(old.as_str());
                let mut remaining = MAX_CONVERSATION_DRAFT * 2;
                for (i, op) in ops.iter().enumerate() {
                    let DraftEdit::Replace {
                        start,
                        end,
                        insert,
                        group,
                        grouped,
                    } = *op
                    else {
                        return Err(INVALID);
                    };
                    let removed = buffer.get(start..end).ok_or(INVALID)?;
                    remaining = remaining
                        .checked_sub(removed.len())
                        .and_then(|n| n.checked_sub(insert))
                        .ok_or(INVALID)?;
                    if buffer.len() - removed.len() + insert > MAX_CONVERSATION_DRAFT {
                        return Err(INVALID);
                    }
                    let added = if insert == 0 {
                        ""
                    } else {
                        text.get(op.inserted_range(&ops[i + 1..]).ok_or(INVALID)?)
                            .ok_or(INVALID)?
                    };
                    if removed != added || (grouped && !added.is_empty()) {
                        history.save(group, &buffer, &offsets, &anchors);
                    }
                    super::materials::Tray::edited(&mut anchors, std::slice::from_ref(op));
                    let unknown = &mut history.uncertain;
                    let first = unknown.partition_point(|&p| p < start);
                    let last = unknown.partition_point(|&p| p < end);
                    for p in &mut unknown[last..] {
                        *p = *p - end + start + insert;
                    }
                    unknown.drain(first..last);
                    // Only a selection spanning the join consumes it. Inserting
                    // and removing a separator at the join must not erase it.
                    let left = offsets.partition_point(|&p| p <= start);
                    let right = offsets.partition_point(|&p| p < end).max(left);
                    for p in &mut offsets[right..] {
                        *p = *p - end + start + insert;
                    }
                    offsets.drain(left..right);
                    offsets.dedup();
                    let size = buffer.len() - (end - start) + insert;
                    offsets.retain(|&p| p != 0 && p < size);
                    if i + 1 == ops.len() {
                        if text.get(..start) != Some(&buffer[..start])
                            || text.get(start + insert..) != Some(&buffer[end..])
                        {
                            return Err(INVALID);
                        }
                    } else {
                        buffer.to_mut().replace_range(start..end, added);
                    }
                }
                self.materials.anchors = anchors.into_iter().map(|(_, pos)| pos).collect();
                self.materials.apply_draft_edits(ops, next);
                self.history = history;
                self.append_offsets = offsets;
            }
        }
        self.draft.text = text;
        self.draft.version = next;
        Ok(())
    }
}

impl History {
    pub(super) fn reset_generation(&mut self) {
        self.legacy_risk |= self.expired || !self.undo.is_empty() || !self.redo.is_empty();
        self.expired = false;
        self.undo.clear();
        self.redo.clear();
        self.older_undo = 0;
        self.older_redo = 0;
        self.last_group = None;
    }
}

#[cfg(all(test, feature = "conversation-fake"))]
impl History {
    pub(super) fn retained(&self) -> usize {
        self.undo.len() + self.redo.len() + self.uncertain.len()
    }
}

// Only committed local text is checkpointed. A restored snapshot has no
// executable provenance; the normal restore path marks its slashes uncertain.
pub(super) fn edit_pending_permission(
    root: &std::path::Path,
    id: &str,
    mut record: super::ConversationModeRecord,
    card: Option<&mut ConversationCard>,
    action: super::ConversationAction,
) -> Vec<super::ConversationUpdate> {
    use super::{ConversationAction, ConversationUpdate::DraftEdited};
    let ConversationAction::EditDraft {
        view,
        request_id,
        generation,
        version,
        text,
        composing,
        edits,
    } = action
    else {
        unreachable!()
    };
    let base = card
        .as_ref()
        .map(|c| c.draft.clone())
        .unwrap_or_else(|| record.draft.clone().unwrap_or_default());
    let reject = |fault: ConversationFault| {
        vec![
            fault.update(),
            DraftEdited {
                request_id,
                draft: base.clone(),
                accepted: false,
            },
        ]
    };
    if generation != base.generation
        || version != base.version
        || record.draft.as_ref().is_some_and(|old| {
            old.version > version || (old.version == version && old.text != base.text)
        })
    {
        return reject(ConversationFault::STALE);
    }
    let changed = text != base.text || edits.as_ref().is_some_and(|ops| !ops.is_empty());
    if !view.fits(&text) || text.len() > MAX_CONVERSATION_DRAFT
        || edits
            .as_ref()
            .is_some_and(|ops| ops.len() > DraftEdit::LIMIT)
        || (composing && changed && edits.is_none())
    {
        return reject(INVALID);
    }
    let failed = ConversationFault("DRAFT_SAVE_FAILED", "未能保存草稿，请保留当前文字并重试");
    let draft = if let Some(card) = card {
        if card.materials.occupied()
            || card.quit_draft.changed_target
            || card.quit_draft.unknown
            || record.identity.as_ref().is_some_and(|old| {
                Some(old) != card.identity.as_ref().or(card.resume_expected.as_ref())
            })
        {
            return reject(ConversationFault::STALE);
        }
        let history = card.history.clone();
        let offsets = card.append_offsets.clone();
        // The base was checked above. Do not consume an edit id or a cleared
        // predecessor until the atomic replacement has succeeded.
        if let Err(fault) = card.edit_draft(text, edits.as_deref()) {
            return reject(fault);
        }
        if !composing {
            card.draft.view = view;
            record.draft = Some(card.draft.clone());
            if record.save(root, id).is_err() {
                card.draft = base.clone();
                card.history = history;
                card.append_offsets = offsets;
                return reject(failed);
            }
            card.quit_draft.changed(card.draft.text.is_empty() && card.draft.view.choice.is_none());
        }
        if let Some(request_id) = request_id {
            card.composer.last_edit = card.composer.last_edit.max(request_id);
        }
        card.composer.cleared = None;
        card.composing = composing;
        card.draft.clone()
    } else {
        let mut draft = base.clone();
        if changed || view != base.view {
            if composing {
                return reject(INVALID);
            }
            let Some(next) = version.checked_add(1) else {
                return reject(INVALID);
            };
            if changed { draft.version = next; }
            draft.view = view;
            draft.text = text;
            record.draft = Some(draft.clone());
            if record.save(root, id).is_err() {
                return reject(failed);
            }
        }
        draft
    };
    vec![DraftEdited {
        request_id,
        draft,
        accepted: true,
    }]
}
