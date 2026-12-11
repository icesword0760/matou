use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, mpsc},
    thread,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{HistoryGapKind, HistoryItemKind, HistoryOffset, HistoryPage, gap_for_io};
use crate::{
    conversation::ProviderId,
    dsh_catalog::{CatalogError, FrozenIndex, FrozenTranscript},
};

const PAGE_ROWS: usize = 100;
const PAGE_BYTES: usize = 128 * 1024;
const ROW_BYTES: usize = 32 * 1024;
const PAGE_SCAN_ROWS: usize = 256;
const PAGE_SCAN_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    pub id: String,
    pub kind: HistoryItemKind,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayBinding {
    pub snapshot: String,
    pub provider: ProviderId,
    pub session_id: String,
    pub generation: u64,
    pub read_on_mount: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum CursorSource {
    Transcript,
    Panel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCursor {
    provider: ProviderId,
    source: CursorSource,
    snapshot: String,
    position: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayPosition {
    Latest,
    Before(ReplayCursor),
    From(ReplayCursor),
}

impl ReplayPosition {
    fn cursor(&self) -> Option<&ReplayCursor> {
        match self {
            Self::Before(cursor) | Self::From(cursor) => Some(cursor),
            Self::Latest => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayScope {
    Timeline { snapshot: String },
    Panel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayRequest {
    pub id: u64,
    pub scope: ReplayScope,
    pub position: ReplayPosition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayPage {
    pub snapshot: String,
    pub rows: Vec<HistoryRow>,
    pub earlier: Option<ReplayCursor>,
    pub later: Option<ReplayCursor>,
    pub oldest: Option<ReplayCursor>,
    pub gap: Option<HistoryGapKind>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum HistoryResult {
    Page(ReplayPage),
    Failed(HistoryGapKind),
    Legacy {
        page: HistoryPage,
        tail: HistoryOffset,
    },
}

enum Source {
    Dsh(FrozenTranscript),
    Empty,
    Unavailable(HistoryGapKind),
}

pub(crate) struct ReplaySource {
    id: String,
    provider: ProviderId,
    source: Source,
}

impl ReplaySource {
    pub(crate) fn dsh(root: Option<&Path>, cwd: &Path, saved: Option<&str>) -> Arc<Self> {
        let source = match (root, saved) {
            (_, None) => Source::Empty,
            (Some(root), Some(id)) => match FrozenTranscript::capture(root, cwd, id) {
                Ok(transcript) => Source::Dsh(transcript),
                Err(error) => Source::Unavailable(catalog_gap(error)),
            },
            (None, Some(_)) => Source::Unavailable(HistoryGapKind::MissingTranscript),
        };
        Arc::new(Self {
            id: Uuid::new_v4().to_string(),
            provider: ProviderId::Dsh,
            source,
        })
    }

    pub(crate) fn binding(&self, session_id: String, generation: u64) -> ReplayBinding {
        ReplayBinding {
            snapshot: self.id.clone(),
            provider: self.provider,
            session_id,
            generation,
            read_on_mount: !matches!(self.source, Source::Empty),
        }
    }

    pub(crate) fn timeline(self: &Arc<Self>, snapshot: &str) -> Option<Snapshot> {
        (self.id == snapshot).then(|| Snapshot {
            id: self.id.clone(),
            source: self.clone(),
            scope: CursorSource::Transcript,
            live: Vec::new(),
            live_gap: None,
        })
    }
}

pub(crate) struct Snapshot {
    id: String,
    source: Arc<ReplaySource>,
    scope: CursorSource,
    live: Vec<HistoryRow>,
    live_gap: Option<HistoryGapKind>,
}

impl Snapshot {
    fn cursor(&self, position: usize) -> ReplayCursor {
        ReplayCursor {
            provider: self.source.provider,
            source: self.scope,
            snapshot: self.id.clone(),
            position,
        }
    }

    fn matches(&self, position: &ReplayPosition) -> bool {
        position
            .cursor()
            .is_none_or(|cursor| *cursor == self.cursor(cursor.position))
    }
}

fn catalog_gap(error: CatalogError) -> HistoryGapKind {
    match error {
        CatalogError::Missing => HistoryGapKind::MissingTranscript,
        CatalogError::InvalidId => HistoryGapKind::InvalidCursor,
        CatalogError::ReadLimit => HistoryGapKind::OversizedRecord,
        CatalogError::Corrupt | CatalogError::UnsupportedEvent => HistoryGapKind::CorruptRecord,
        CatalogError::Io(error) => gap_for_io(&error),
    }
}

/// Clip text before it enters a page. JSON escaping can enlarge it further,
/// so the complete serialized row is also charged to the response budget.
pub(crate) fn bound_row(row: &mut HistoryRow) -> bool {
    fn truncate(value: &mut Value) -> bool {
        let Value::String(text) = value else {
            return false;
        };
        if text.len() <= ROW_BYTES {
            return false;
        }
        let mut end = ROW_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        true
    }
    let shortened = truncate(&mut row.payload);
    let shortened_content = row.payload.get_mut("content").is_some_and(truncate);
    shortened || shortened_content
}

struct Job {
    card: String,
    request: ReplayRequest,
    snapshot: Arc<Snapshot>,
}

pub(crate) struct ReplayReply {
    pub card: String,
    pub request: ReplayRequest,
    pub result: HistoryResult,
}

#[derive(Default)]
pub(crate) struct ReplayReads {
    worker: Option<(mpsc::SyncSender<Job>, mpsc::Receiver<ReplayReply>)>,
    panels: HashMap<String, Arc<Snapshot>>,
    pending: usize,
}

impl ReplayReads {
    pub(crate) fn pending(&self) -> bool {
        self.pending != 0
    }

    pub(crate) fn replies(&mut self) -> Vec<ReplayReply> {
        let Some((_, receiver)) = &self.worker else {
            return Vec::new();
        };
        let replies: Vec<_> = receiver.try_iter().collect();
        self.pending = self.pending.saturating_sub(replies.len());
        replies
    }

    pub(crate) fn remove(&mut self, card: &str) {
        self.panels.remove(card);
    }

    pub(crate) fn read(
        &mut self,
        card: &str,
        request: ReplayRequest,
        source: impl FnOnce() -> Option<(Arc<ReplaySource>, Vec<HistoryRow>, Option<HistoryGapKind>)>,
    ) -> Result<(), HistoryGapKind> {
        let snapshot = match &request.scope {
            ReplayScope::Timeline { snapshot } => source()
                .and_then(|(source, _, _)| source.timeline(snapshot))
                .map(Arc::new),
            ReplayScope::Panel if request.position.cursor().is_none() => {
                if let Some((source, live, live_gap)) = source() {
                    self.remove(card);
                    Some(Arc::new(Snapshot {
                        id: Uuid::new_v4().to_string(),
                        source,
                        scope: CursorSource::Panel,
                        live,
                        live_gap,
                    }))
                } else {
                    None
                }
            }
            ReplayScope::Panel => self.panels.get(card).cloned(),
        };
        let snapshot = snapshot
            .filter(|snapshot| snapshot.matches(&request.position))
            .ok_or(HistoryGapKind::InvalidCursor)?;
        if self.worker.is_none() {
            let (sender, jobs) = mpsc::sync_channel::<Job>(8);
            let (outgoing, receiver) = mpsc::channel();
            thread::Builder::new()
                .name("conversation-history".into())
                .spawn(move || {
                    let mut indexes = VecDeque::new();
                    for Job {
                        card,
                        request,
                        snapshot,
                    } in jobs
                    {
                        let result = read_page(&snapshot, &request.position, &mut indexes);
                        if outgoing
                            .send(ReplayReply {
                                card,
                                request,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .map_err(|_| HistoryGapKind::UnreadableTranscript)?;
            self.worker = Some((sender, receiver));
        }
        let Some((sender, _)) = &self.worker else {
            unreachable!()
        };
        let panel = matches!(request.scope, ReplayScope::Panel);
        sender
            .try_send(Job {
                card: card.to_owned(),
                request,
                snapshot: snapshot.clone(),
            })
            .map_err(|_| HistoryGapKind::UnreadableTranscript)?;
        self.pending += 1;
        if panel {
            // Only one open panel range per card is needed for continued paging.
            self.panels.insert(card.to_owned(), snapshot);
        }
        Ok(())
    }
}

fn read_page(
    snapshot: &Snapshot,
    position: &ReplayPosition,
    indexes: &mut VecDeque<(String, FrozenIndex)>,
) -> HistoryResult {
    let (mut disk, mut source_gap) = match &snapshot.source.source {
        Source::Empty => (None, None),
        Source::Unavailable(gap) => (None, Some(*gap)),
        Source::Dsh(file) => {
            let id = &snapshot.source.id;
            if let Some(at) = indexes.iter().position(|(key, _)| key == id) {
                let cached = indexes.remove(at).unwrap();
                indexes.push_back(cached);
                (indexes.back_mut().map(|(_, index)| index), None)
            } else {
                match file.index() {
                    Ok(index) => {
                        if indexes.len() == 4 {
                            indexes.pop_front();
                        }
                        indexes.push_back((id.clone(), index));
                        (indexes.back_mut().map(|(_, index)| index), None)
                    }
                    Err(error) => (None, Some(catalog_gap(error))),
                }
            }
        }
    };
    if let Some(index) = disk.as_deref_mut()
        && let Err(error) = index.verify()
    {
        disk = None;
        source_gap = Some(catalog_gap(error));
    }
    // A previously valid cursor may not move to a different result set after
    // the old file becomes unreadable.
    if position.cursor().is_some()
        && matches!(snapshot.source.source, Source::Dsh(_))
        && let Some(gap) = source_gap
    {
        return HistoryResult::Failed(gap);
    }
    let disk_len = disk.as_ref().map_or(0, |index| index.len());
    let total = disk_len + snapshot.live.len();
    let backwards = matches!(position, ReplayPosition::Latest | ReplayPosition::Before(_));
    let mut boundary = position
        .cursor()
        .map_or(if backwards { total } else { 0 }, |c| c.position);
    if boundary > total {
        return HistoryResult::Failed(HistoryGapKind::InvalidCursor);
    }
    let origin = boundary;
    let mut rows = Vec::new();
    let mut bytes = PAGE_BYTES - 2048;
    let mut gap = source_gap.or(snapshot.live_gap);
    let mut read_bytes = 0;
    for _ in 0..PAGE_SCAN_ROWS {
        if rows.len() == PAGE_ROWS
            || (backwards && boundary == 0)
            || (!backwards && boundary == total)
        {
            break;
        }
        let at = if backwards { boundary - 1 } else { boundary };
        let result = if let Some(index) = disk.as_deref_mut().filter(|_| at < disk_len) {
            let cost = index.read_cost(at);
            if read_bytes != 0 && read_bytes + cost > PAGE_SCAN_BYTES {
                break;
            }
            read_bytes += cost;
            index.read(at)
        } else {
            Ok(Some(snapshot.live[at - disk_len].clone()))
        };
        match result {
            Ok(Some(mut row)) => {
                if bound_row(&mut row) {
                    gap.get_or_insert(HistoryGapKind::OversizedRecord);
                }
                let row_size = |row: &HistoryRow| {
                    serde_json::to_vec(row).map_or(PAGE_BYTES, |bytes| bytes.len() + 1)
                };
                let mut size = row_size(&row);
                // Optional call metadata must never displace an otherwise readable result.
                if at < disk_len
                    && size > PAGE_BYTES - 2048
                    && row.kind == HistoryItemKind::ToolResult
                    && let Some(object) = row.payload.as_object_mut()
                    && object.remove("input").is_some()
                {
                    size = row_size(&row);
                }
                if size > PAGE_BYTES - 2048 {
                    gap.get_or_insert(HistoryGapKind::OversizedRecord);
                } else if size > bytes {
                    break;
                } else {
                    bytes -= size;
                    rows.push(row);
                }
            }
            Ok(None) => {}
            Err(CatalogError::ReadLimit) => {
                gap.get_or_insert(HistoryGapKind::OversizedRecord);
            }
            Err(error) => {
                if position.cursor().is_some() {
                    if let Some(index) = disk.as_deref_mut() {
                        index.release_frame();
                    }
                    return HistoryResult::Failed(catalog_gap(error));
                }
                gap = Some(catalog_gap(error));
                break;
            }
        }
        boundary = if backwards { at } else { at + 1 };
    }
    if let Some(index) = disk {
        index.release_frame();
    }
    if backwards {
        rows.reverse();
    }
    let (start, end) = if backwards {
        (boundary, origin)
    } else {
        (origin, boundary)
    };
    HistoryResult::Page(ReplayPage {
        snapshot: snapshot.id.clone(),
        rows,
        earlier: (start > 0 && start < end).then(|| snapshot.cursor(start)),
        later: (end < total && start < end).then(|| snapshot.cursor(end)),
        oldest: (start > 0).then(|| snapshot.cursor(0)),
        gap,
    })
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, OpenOptions},
        io::Write,
        path::PathBuf,
    };

    use ruzstd::encoding::{CompressionLevel, compress_to_vec};
    use serde_json::json;

    use super::*;
    use crate::dsh_catalog::encode_project_path;

    struct Transcript {
        _root: tempfile::TempDir,
        root: PathBuf,
        cwd: PathBuf,
        file: PathBuf,
        compressed: bool,
    }

    impl Transcript {
        fn new(compressed: bool, wrong_cwd: bool) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("sessions");
            let cwd = temp.path().join("项目");
            let path = root
                .join(encode_project_path(&cwd.to_string_lossy()))
                .join("saved");
            fs::create_dir_all(&path).unwrap();
            let file = path.join(if compressed {
                "session.v4.jsonl.zstd"
            } else {
                "session.v4.jsonl"
            });
            let header = json!({
                "type": "session", "version": 4, "id": "saved", "createdAt": 0,
                "cwd": if wrong_cwd { temp.path().join("other") } else { cwd.clone() },
            });
            let fixture = Self {
                _root: temp,
                root,
                cwd,
                file,
                compressed,
            };
            fixture.append(&header);
            fixture
        }

        fn encode(&self, bytes: &[u8]) -> Vec<u8> {
            if self.compressed {
                compress_to_vec(bytes, CompressionLevel::Fastest)
            } else {
                bytes.to_vec()
            }
        }

        fn bytes(&self, bytes: &[u8]) {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.file)
                .unwrap()
                .write_all(bytes)
                .unwrap();
        }

        fn append(&self, row: &Value) {
            self.bytes(&self.encode(format!("{row}\n").as_bytes()));
        }

        fn source(&self, id: Option<&str>) -> Arc<ReplaySource> {
            ReplaySource::dsh(Some(&self.root), &self.cwd, id)
        }
    }

    fn record(kind: &str, seq: usize, text: &str) -> Value {
        json!({"type":kind,"seq":seq,"surfaceOp":"append","data":{"message":{"content":text,"toolName":"Read"}}})
    }

    fn into_page(result: HistoryResult) -> ReplayPage {
        let HistoryResult::Page(page) = result else {
            panic!("{result:?}")
        };
        page
    }

    #[test]
    fn replay_shows_only_visible_assistant_text() {
        let fixture = Transcript::new(false, false);
        let mut message = record("assistant/message", 1, "");
        message["data"]["message"]["content"] = json!([
            {"type": "reasoning", "text": "hidden reasoning"},
            {"type": "text", "text": "visible "},
            {"type": "image", "text": "hidden caption"},
            {"text": "reply"}
        ]);
        fixture.append(&message);
        message["seq"] = json!(2);
        message["data"]["message"]["content"] = json!([{"type": "reasoning", "text": "hidden"}]);
        fixture.append(&message);

        let source = fixture.source(Some("saved"));
        let snapshot = source.timeline(&source.id).unwrap();
        let page = into_page(read_page(
            &snapshot,
            &ReplayPosition::Latest,
            &mut VecDeque::new(),
        ));
        assert_eq!(page.rows[0].payload, "visible reply");
        assert_eq!(page.rows.len(), 1);
    }

    #[test]
    fn replay_pairs_interleaved_tool_results_with_frozen_call_arguments() {
        let fixture = Transcript::new(true, false);
        for (seq, id) in [(1, "a"), (2, "b")] {
            fixture.append(&json!({"seq":seq,"type":"tool/call","data":{"callId":id,"name":id,"arguments":"{\"path\":\"report.md\"}"}}));
        }
        for (seq, id) in [(3, "b"), (4, "a"), (5, "unknown")] {
            fixture.append(&json!({"seq":seq,"surfaceOp":"append","type":"tool/result","data":{"message":{"toolCallId":id,"content":"done"}}}));
        }
        fixture.append(&json!({"seq":6,"type":"tool/call","data":{"callId":"big","name":"large","arguments":{"body":"x".repeat(PAGE_BYTES)}}}));
        fixture.append(&json!({"seq":7,"surfaceOp":"append","type":"tool/result","data":{"message":{"toolCallId":"big","content":"still readable"}}}));
        let source = fixture.source(Some("saved"));
        let snapshot = source.timeline(&source.id).unwrap();
        let page = into_page(read_page(
            &snapshot,
            &ReplayPosition::Latest,
            &mut VecDeque::new(),
        ));
        assert_eq!(page.rows.len(), 4);
        for (row, name) in page.rows.iter().zip(["b", "a"]) {
            assert_eq!(
                row.payload,
                json!({"name":name,"input":{"path":"report.md"},"content":"done"})
            );
        }
        assert_eq!(
            page.rows[3].payload,
            json!({"name":"large","content":"still readable"})
        );
        assert!(page.gap.is_none());
        assert_eq!(page.rows[2].payload, json!({"name":null,"content":"done"}));
    }

    #[test]
    fn replay_freezes_complete_plain_records_and_zstd_frames_and_pages_stably() {
        for compressed in [false, true] {
            let fixture = Transcript::new(compressed, false);
            fixture.append(&record("developer/message", 0, "hidden"));
            for seq in 1..=205 {
                fixture.append(&record("user/message", seq, "same message"));
            }
            fixture.append(&record("approval/asked", 206, "never actionable"));
            fixture.append(&record("tool/result", 207, "tool output"));
            let encoded = fixture.encode(
                format!("{}\n", record("assistant/message", 208, "after recovery")).as_bytes(),
            );
            let cut = if compressed {
                encoded.len() - 5
            } else {
                encoded.len() - 1
            };
            fixture.bytes(&encoded[..cut]);

            let source = fixture.source(Some("saved"));
            let snapshot = source.timeline(&source.id).unwrap();
            // The provider completes a record and replaces an old surface range
            // after the snapshot is captured but before indexing starts.
            fixture.bytes(&encoded[cut..]);
            let mut replacement = record("user/message", 209, "after replace");
            replacement["surfaceOp"] = json!({"op":"replace","startSeq":205,"endSeq":205});
            replacement["sourceEventSeqs"] = json!([205]);
            fixture.append(&replacement);

            let mut cache = VecDeque::new();
            let latest = into_page(read_page(&snapshot, &ReplayPosition::Latest, &mut cache));
            assert_eq!(latest.rows.len(), 100);
            assert_eq!(latest.rows[0].id, "dsh:saved:107");
            assert_eq!(latest.rows[98].id, "dsh:saved:205");
            assert_eq!(latest.rows[99].kind, HistoryItemKind::ToolResult);
            assert_eq!(latest.rows[99].payload["content"], "tool output");
            assert!(latest.gap.is_none());
            let before = ReplayPosition::Before(latest.earlier.unwrap());
            let earlier = into_page(read_page(&snapshot, &before, &mut cache));
            assert_eq!(earlier.rows[0].id, "dsh:saved:7");
            assert_eq!(earlier.rows[99].id, "dsh:saved:106");
            assert_eq!(earlier.rows[0].payload, earlier.rows[1].payload);
            assert_ne!(earlier.rows[0].id, earlier.rows[1].id);
            assert_eq!(
                earlier,
                into_page(read_page(&snapshot, &before, &mut cache))
            );
            let oldest = into_page(read_page(
                &snapshot,
                &ReplayPosition::Before(earlier.earlier.unwrap()),
                &mut cache,
            ));
            assert_eq!(oldest.rows.len(), 6);
            assert!(oldest.earlier.is_none());

            let other = fixture.source(Some("saved"));
            let other = other.timeline(&other.id).unwrap();
            assert!(!other.matches(&before));
            let mut cursor = latest.later.unwrap_or_else(|| snapshot.cursor(100));
            cursor.source = CursorSource::Panel;
            assert!(!snapshot.matches(&ReplayPosition::From(cursor)));
        }
    }

    #[test]
    fn replay_rejects_a_rewritten_file_that_grew_before_indexing() {
        let fixture = Transcript::new(false, false);
        fixture.append(&record("user/message", 0, "old content"));
        let source = fixture.source(Some("saved"));
        let snapshot = source.timeline(&source.id).unwrap();
        let header = json!({
            "type":"session","version":4,"id":"saved","createdAt":0,"cwd":fixture.cwd,
        });
        let rewritten = record("user/message", 1, "new content".repeat(50).as_str());
        fs::write(&fixture.file, format!("{header}\n{rewritten}\n")).unwrap();
        let page = into_page(read_page(
            &snapshot,
            &ReplayPosition::Latest,
            &mut VecDeque::new(),
        ));
        assert!(page.rows.is_empty());
        assert_eq!(page.gap, Some(HistoryGapKind::CorruptRecord));
    }

    #[test]
    fn replay_distinguishes_empty_and_unavailable_and_limits_large_rows() {
        let fixture = Transcript::new(false, false);
        let wrong = Transcript::new(false, true);
        for (source, expected) in [
            (fixture.source(None), None),
            (
                fixture.source(Some("missing")),
                Some(HistoryGapKind::MissingTranscript),
            ),
            (
                wrong.source(Some("saved")),
                Some(HistoryGapKind::MissingTranscript),
            ),
        ] {
            let snapshot = source.timeline(&source.id).unwrap();
            let page = into_page(read_page(
                &snapshot,
                &ReplayPosition::Latest,
                &mut VecDeque::new(),
            ));
            assert!(page.rows.is_empty());
            assert_eq!(page.gap, expected);
        }
        fixture.append(&record("user/message", 0, "older"));
        fixture.append(&record("user/message", 1, &"大".repeat(400_000)));
        for seq in 2..=7 {
            fixture.append(&record("assistant/message", seq, &"大".repeat(15_000)));
        }
        let source = fixture.source(Some("saved"));
        let snapshot = source.timeline(&source.id).unwrap();
        let mut cache = VecDeque::new();
        let mut page = into_page(read_page(&snapshot, &ReplayPosition::Latest, &mut cache));
        let mut rows = Vec::new();
        loop {
            assert!(page.rows.len() <= PAGE_ROWS);
            assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES);
            assert_eq!(page.gap, Some(HistoryGapKind::OversizedRecord));
            rows.splice(0..0, page.rows);
            let Some(cursor) = page.earlier else { break };
            page = into_page(read_page(
                &snapshot,
                &ReplayPosition::Before(cursor),
                &mut cache,
            ));
        }
        assert_eq!(rows.first().unwrap().payload, "older");
        assert_eq!(rows.len(), 7);
        let latest = into_page(read_page(&snapshot, &ReplayPosition::Latest, &mut cache));
        let before = ReplayPosition::Before(latest.earlier.unwrap());
        fs::write(&fixture.file, b"{broken\n").unwrap();
        assert!(matches!(
            read_page(&snapshot, &before, &mut cache),
            HistoryResult::Failed(HistoryGapKind::CorruptRecord)
        ));
        let source = fixture.source(Some("saved"));
        let snapshot = source.timeline(&source.id).unwrap();
        let page = into_page(read_page(&snapshot, &ReplayPosition::Latest, &mut cache));
        assert!(page.rows.is_empty());
        assert_eq!(page.gap, Some(HistoryGapKind::CorruptRecord));
    }
}
