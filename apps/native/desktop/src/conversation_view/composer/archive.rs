//! The native exporter sees a fresh scratch directory, never a user path.
//! Only the desktop writes the approved destination, after verifying the ZIP.
use super::*;
use std::{
    fs::{self, File},
    io::{self, Seek},
    path::{Path, PathBuf},
};

pub(super) struct Pending {
    staging: tempfile::TempDir,
    destination: PathBuf,
    request_id: u64,
    scope: u64,
    connection: u64,
}

impl ConversationView {
    pub(super) fn archive_available(&self) -> bool {
        self.composer.archive.is_none() && self.permission_idle() && !self.locked()
    }

    fn archive_current(&self, op: &Submit) -> bool {
        self.archive_available()
            && self
                .composer
                .catalog
                .as_ref()
                .is_some_and(|c| c.provider == ProviderId::Dsh)
            && self
                .composer
                .lookup(&op.binding.key)
                .is_some_and(|e| e.kind == Kind::Archive)
            && self
                .input
                .authority
                .as_ref()
                .is_some_and(|d| d.generation == op.generation)
    }

    pub(super) fn choose_archive_path(&mut self, op: Submit, cx: &mut Context<Self>) {
        if !self.archive_current(&op) {
            self.composer.feedback = Some(
                self.strip_locale
                    .text(
                        "会话状态已变化，请重新选择",
                        "Session changed. Select the action again.",
                    )
                    .into(),
            );
            return;
        }
        let save = cx.prompt_for_new_path(Path::new(""), Some("Matou-DSH.zip"));
        cx.spawn(async move |view, cx| {
            let picked = save.await;
            let _ = view.update(cx, |v, cx| {
                let locale = v.strip_locale;
                let key = &op.binding.key;
                if !v.archive_scope(key.scope, key.connection) {
                    return;
                }
                let result = match picked {
                    Ok(Ok(Some(path))) => v.start_archive(op, path),
                    Ok(Ok(None)) => Some(locale.text("已取消导出", "Export canceled.")),
                    _ => Some(locale.text("无法打开保存窗口", "Could not open the save dialog.")),
                };
                if let Some(text) = result {
                    v.composer.feedback = Some(text.into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn archive_scope(&self, scope: u64, connection: u64) -> bool {
        self.composer.catalog.as_ref().is_some_and(|c| {
            c.provider == ProviderId::Dsh && c.connection == connection && c.scope == scope
        })
    }

    fn start_archive(&mut self, op: Submit, destination: PathBuf) -> Option<&'static str> {
        let locale = self.strip_locale;
        if !self.archive_current(&op) {
            return Some(locale.text(
                "会话状态已变化，请重新选择",
                "Session changed. Select the action again.",
            ));
        }
        if !destination.is_absolute()
            || !destination
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            return Some(locale.text("请用 .zip 扩展名保存", "Use a .zip extension."));
        }
        let Ok(staging) = tempfile::Builder::new()
            .prefix("matou-export-")
            .rand_bytes(24)
            .tempdir()
        else {
            return Some(locale.text(
                "无法创建临时目录",
                "Could not create a temporary directory.",
            ));
        };
        let folder = staging.path().file_name()?.to_str()?.to_owned();
        let key = op.binding.key;
        let pending = Pending {
            staging,
            destination,
            request_id: op.op_id,
            scope: key.scope,
            connection: key.connection,
        };
        if !self.composer.dispatch(
            locale,
            ComposerRequest::StageArchive {
                key,
                request_id: op.op_id,
                folder,
            },
        ) {
            return None;
        }
        self.composer.archive = Some(pending);
        Some(locale.text("正在准备会话日志…", "Preparing session logs…"))
    }

    pub(super) fn complete_archive(
        &mut self,
        scope: u64,
        request_id: u64,
        staged: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = &self.composer.archive else {
            return;
        };
        let connection = pending.connection;
        if pending.scope != scope
            || pending.request_id != request_id
            || !self.archive_scope(scope, connection)
        {
            return;
        }
        let Some(pending) = self.composer.archive.take() else {
            return;
        };
        let locale = self.strip_locale;
        if !staged {
            self.composer.feedback = Some(
                locale
                    .text(
                        "日志未保存，请检查会话状态后重试",
                        "Logs not saved. Check the session and try again.",
                    )
                    .into(),
            );
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move { save_zip(pending) })
                .await;
            let _ = view.update(cx, |v, cx| {
                if !v.archive_scope(scope, connection) || v.composer.archive.is_some() {
                    return;
                }
                let result = match saved {
                    Ok(false) => locale.text("会话日志已保存为 ZIP", "Session logs saved as ZIP."),
                    Ok(true) => locale.text(
                        "已保存 ZIP，部分附件缺失，详见包内清单",
                        "ZIP saved. See the list of missing attachments inside.",
                    ),
                    Err(_) => locale.text(
                        "未能验证或保存日志，请重新导出",
                        "Could not verify or save the logs. Export again.",
                    ),
                };
                v.composer.feedback = Some(result.into());
                cx.notify();
            });
        })
        .detach();
    }
}

// Read through the members for integrity checks without extracting any files.
fn save_zip(pending: Pending) -> io::Result<bool> {
    let path = pending.staging.path().join("session.zip");
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut archive = zip::ZipArchive::new(File::open(path)?)?;
    let mut root = false;
    let mut missing = false;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.enclosed_name().ok_or(io::ErrorKind::InvalidData)?;
        if name == Path::new("session.v4.jsonl") {
            root = entry.is_file() && entry.size() > 0;
        }
        missing |= name.ends_with("attachments-missing.txt");
        if io::copy(&mut entry, &mut io::sink())? != entry.size() {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    if !root {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut source = archive.into_inner();
    source.rewind()?;
    let parent = pending
        .destination
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    io::copy(&mut source, &mut file)?;
    file.as_file().sync_all()?;
    file.persist(&pending.destination)?;
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::{File, Pending, fs, save_zip};
    use std::io::Write;

    #[test]
    fn archive_validates_the_native_log_before_replacing_a_file_and_reports_missing_attachments() {
        let output = tempfile::tempdir().unwrap();
        let destination = output.path().join("chosen.zip");
        fs::write(&destination, b"old").unwrap();
        for (root, supplement, expected) in [
            ("other", None, None),
            ("session.v4.jsonl", Some("../outside"), None),
            (
                "session.v4.jsonl",
                Some("attachments-missing.txt"),
                Some(true),
            ),
            ("session.v4.jsonl", None, Some(false)),
        ] {
            let staging = tempfile::tempdir().unwrap();
            let path = staging.path().join("session.zip");
            let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
            for member in [Some(root), supplement].into_iter().flatten() {
                zip.start_file(member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"fixture").unwrap();
            }
            drop(zip.finish().unwrap());
            let bytes = fs::read(path).unwrap();
            let saved = save_zip(Pending {
                staging,
                destination: destination.clone(),
                request_id: 1,
                scope: 1,
                connection: 1,
            });
            assert_eq!(saved.ok(), expected);
            assert_eq!(
                fs::read(&destination).unwrap(),
                if expected.is_some() {
                    bytes
                } else {
                    b"old".to_vec()
                }
            );
        }
    }
}
