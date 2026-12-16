use super::*;
#[test]
fn unknown_account_cannot_be_authorized() {
    assert!(!known(" "));
}

use ProviderId::*;
fn context(provider: ProviderId) -> Context {
    Context {
        target: Target {
            user: "u".into(),
            workspace: "w".into(),
            card: "c".into(),
            session: "s".into(),
            account: "a".into(),
            route: "r".into(),
            provider,
            label: "工作账号".into(),
        },
        limits: Limits {
            mime: vec!["image/png".into(), "application/pdf".into()],
            bytes: 4096,
            count: 3,
            literal: true,
        },
        files: vec![],
    }
}
fn source(id: &str) -> Source {
    Source {
        id: id.into(),
        card: id.into(),
        title: "同名".into(),
        provider: Codex,
        account: "a".into(),
        workspace: "w".into(),
        user: "u".into(),
        read: true,
        share: true,
        messages: vec![
            Message {
                id: "1".into(),
                version: 1,
                role: Role::User,
                text: "旧问题".into(),
            },
            Message {
                id: "2".into(),
                version: 1,
                role: Role::User,
                text: "新问题".into(),
            },
            Message {
                id: "3".into(),
                version: 1,
                role: Role::Assistant,
                text: "/compact 答复".into(),
            },
        ],
    }
}
fn quote(group: Group) -> Selection {
    Selection::Quote {
        source: "other".into(),
        group,
        ids: vec!["3".into()],
    }
}
#[test]
fn authorization_precedes_search_counts_and_manual_ids() {
    let ctx = context(Codex);
    let mut sources = vec![source("other"), source("second")];
    for i in 0..8 {
        let mut s = source("other");
        match i {
            0 => s.workspace.clear(),
            1 => s.account = "b".into(),
            2 => s.user.clear(),
            3 => s.read = false,
            4 => s.share = false,
            5 => s.card = "c".into(),
            6 => s.id = "s".into(),
            _ => s.account.clear(),
        }
        assert!(preview(&ctx, &quote(Group::Same), std::slice::from_ref(&s)).is_err());
        assert!(candidates(&ctx, &[s], Group::Same, "同名").is_empty());
    }
    let list = candidates(&ctx, &sources, Group::Same, "同");
    assert_eq!(list.len(), 2);
    assert_ne!(list[0].id, list[1].id);
    sources[0].provider = Claude;
    assert_eq!(candidates(&ctx, &sources, Group::Same, "").len(), 1);
    assert!(preview(&ctx, &quote(Group::Same), &sources).is_err());
    assert_eq!(candidates(&ctx, &sources, Group::Other, "").len(), 1);
    let mut draft = MaterialDraft::default();
    let p = preview(&ctx, &quote(Group::Other), &sources).unwrap();
    assert_eq!(p.summary().count, 1);
    draft.add(p).unwrap();
    let out = draft.prepare(&ctx, &sources, "op").unwrap();
    let value = out.blocks()[0]["text"].as_str().unwrap();
    assert!(value.contains("/compact 答复") && !value.contains("问题"));
    sources[0].share = false;
    assert!(draft.review(&ctx, &sources).is_err());
    assert!(draft.prepare(&ctx, &sources, "op").is_err());
    sources[0].share = true;
    sources[0].messages[2].text.push('!');
    assert!(draft.prepare(&ctx, &sources, "op").is_err());
}
fn png() -> Vec<u8> {
    STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap()
}
#[test]
fn image_only_native_blocks_and_restart() {
    for provider in [Claude, Codex, Antigravity, Dsh] {
        let mut ctx = context(provider);
        let mut draft = MaterialDraft::default();
        let id = draft
            .add(preview(&ctx, &Selection::Clipboard(png().into()), &[]).unwrap())
            .unwrap();
        let saved = draft.save();
        let mut restored = MaterialDraft::restore(saved);
        assert_eq!(
            restored.prepare(&ctx, &[], "x").err(),
            Some(Error::Reattach)
        );
        let out = draft.prepare(&ctx, &[], "op").unwrap();
        let b = &out.blocks()[0];
        if provider == Antigravity {
            let parsed: agent_client_protocol::v1::schema::ContentBlock =
                serde_json::from_value(b.clone()).unwrap();
            assert!(matches!(
                parsed,
                agent_client_protocol::v1::schema::ContentBlock::Image(_)
            ));
        }
        let data = STANDARD.encode(png());
        assert_eq!(b["type"], "image");
        match provider {
            Claude => assert_eq!(
                b["source"],
                json!({"type":"base64","media_type":"image/png","data":data})
            ),
            Codex => assert_eq!(b["url"], format!("data:image/png;base64,{data}")),
            Antigravity | Dsh => assert_eq!(
                *b,
                json!({"type":"image","data":data,"mimeType":"image/png"})
            ),
        }
        draft.finish("op", false);
        assert!(draft.prepare(&ctx, &[], "retry").is_ok());
        draft.finish("retry", false);
        ctx.target.card.push('2');
        assert!(draft.prepare(&ctx, &[], "op2").is_err());
        ctx.target.card.pop();
        ctx.limits.mime.clear();
        assert!(draft.prepare(&ctx, &[], "op3").is_err());
        assert!(draft.remove(id));
    }
}
#[test]
fn local_paths_and_whole_batch_failure() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("素材 1.png");
    std::fs::write(&file, png()).unwrap();
    let mut ctx = context(Codex);
    ctx.files.push(Grant {
        selected: None,
        root: dir.path().into(),
        path: file.clone(),
        reference: true,
        attach: true,
    });
    let mut d = MaterialDraft::default();
    d.add(preview(&ctx, &Selection::Path(file.clone()), &[]).unwrap())
        .unwrap();
    d.add(preview(&ctx, &Selection::File(file.clone()), &[]).unwrap())
        .unwrap();
    let out = d.prepare(&ctx, &[], "send").unwrap();
    assert!(
        out.blocks()[0]["text"]
            .as_str()
            .unwrap()
            .contains("素材 1.png")
    );
    assert_eq!(out.blocks()[1]["type"], "image");
    d.finish("send", false);
    ctx.files[0].reference = false;
    assert!(d.prepare(&ctx, &[], "retry").is_err());
    ctx.files[0].reference = true;
    let mut changed = png();
    changed[45] ^= 1;
    std::fs::write(&file, changed).unwrap();
    assert!(d.prepare(&ctx, &[], "retry").is_err());
    assert_eq!(d.save().len(), 2);
}

#[test]
fn default_group_pins_ids_even_after_new_questions_and_rejects_forged_ids() {
    let ctx = context(Codex);
    let mut sources = [source("other")];
    let pick = |ids| Selection::Quote {
        source: "other".into(),
        group: Group::Same,
        ids,
    };
    for ids in [vec!["bogus".into()], vec!["3".into(), "3".into()]] {
        assert!(preview(&ctx, &pick(ids), &sources).is_err());
    }
    let p = preview(&ctx, &pick(vec![]), &sources).unwrap();
    assert_eq!(p.summary().count, 2);
    let mut d = MaterialDraft::default();
    let id = d.add(p).unwrap();
    sources[0].messages.push(Message {
        id: "4".into(),
        version: 1,
        role: Role::User,
        text: "后来的消息".into(),
    });
    let mut restored = MaterialDraft::restore(d.save());
    assert!(restored.prepare(&ctx, &sources, "1").is_err());
    let p = preview(&ctx, restored.selection(id).unwrap(), &sources).unwrap();
    assert_eq!(p.summary().count, 2);
    restored.replace(id, p).unwrap();
    let out = restored.prepare(&ctx, &sources, "2").unwrap();
    assert_eq!(out.ids, [id]);
    assert!(!out.blocks()[0]["text"].as_str().unwrap().contains("后来的"));
    restored.finish("2", false);
    sources[0].messages[2].version += 1;
    assert!(restored.prepare(&ctx, &sources, "3").is_err());
    sources[0].messages.remove(2);
    assert!(restored.prepare(&ctx, &sources, "4").is_err());
}
#[test]
fn explicit_text_range_excludes_unselected_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("选择.txt");
    std::fs::write(&path, "前选择后").unwrap();
    let mut ctx = context(Claude);
    ctx.files.push(Grant {
        selected: None,
        path: path.clone(),
        root: dir.path().into(),
        reference: false,
        attach: true,
    });
    assert!(preview(&ctx, &Selection::File(path.clone()), &[]).is_err());
    let select = |range| Selection::Text {
        path: path.clone(),
        range,
    };
    assert!(preview(&ctx, &select(1..5), &[]).is_err());
    let mut d = MaterialDraft::default();
    d.add(preview(&ctx, &select(3..9), &[]).unwrap()).unwrap();
    assert_eq!(
        d.prepare(&ctx, &[], "a").unwrap().blocks()[0]["text"],
        "文件选段：选择"
    );
}
#[test]
fn no_implicit_upload_or_directory_walk() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let dir = root.path().join("目录");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("hidden"), "secret").unwrap();
    let mut ctx = context(Dsh);
    ctx.files.push(Grant {
        selected: None,
        path: dir.clone(),
        root: root.path().into(),
        reference: true,
        attach: true,
    });
    assert!(preview(&ctx, &Selection::File(dir.clone()), &[]).is_err());
    let p = preview(&ctx, &Selection::Path(dir.clone()), &[]).unwrap();
    assert!(!p.summary().text.as_ref().unwrap().contains("hidden"));
    ctx.files[0].root = external.path().into();
    assert!(preview(&ctx, &Selection::Path(dir.clone()), &[]).is_err());
    #[cfg(unix)]
    {
        let link = root.path().join("link");
        std::os::unix::fs::symlink(external.path(), &link).unwrap();
        ctx.files[0].path = link.clone();
        ctx.files[0].root = root.path().into();
        assert!(preview(&ctx, &Selection::Path(link), &[]).is_err());
    }
}
#[test]
fn native_pdf_only_when_supported() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("doc.pdf");
    std::fs::write(&path, b"%PDF-1.4\n%%EOF").unwrap();
    for provider in [Claude, Codex, Dsh, Antigravity] {
        let mut ctx = context(provider);
        ctx.files.push(Grant {
            selected: None,
            root: root.path().into(),
            path: path.clone(),
            reference: true,
            attach: true,
        });
        let p = preview(&ctx, &Selection::File(path.clone()), &[]);
        if provider == Claude {
            let mut d = MaterialDraft::default();
            d.add(p.unwrap()).unwrap();
            let out = d.prepare(&ctx, &[], "pdf").unwrap();
            assert_eq!(out.blocks()[0]["type"], "document");
        } else {
            assert_eq!(p.err(), Some(Error::Unsupported))
        }
    }
}
#[test]
fn limits_route_changes_and_late_receipts_fail_closed() {
    let mut ctx = context(Antigravity);
    let mut d = MaterialDraft::default();
    for _ in 0..2 {
        d.add(preview(&ctx, &Selection::Clipboard(png().into()), &[]).unwrap())
            .unwrap();
    }
    ctx.limits.count = 1;
    assert!(d.prepare(&ctx, &[], "a").is_err());
    ctx.limits.count = 2;
    ctx.limits.bytes = png().len();
    assert!(d.prepare(&ctx, &[], "b").is_err());
    ctx.limits.bytes *= 2;
    ctx.target.route.push('2');
    assert!(d.prepare(&ctx, &[], "c").is_err());
    ctx.target.route.pop();
    d.prepare(&ctx, &[], "d").unwrap();
    d.finish("c", true);
    assert!(d.states().all(|(_, s)| s == State::Transferring));
    d.finish("d", true);
    assert!(d.prepare(&ctx, &[], "e").is_err());
    assert!(d.states().all(|(_, s)| s == State::Delivered));
}

#[test]
fn saved_metadata_is_redacted_and_unknown_transfer_cannot_be_replayed() {
    let ctx = context(Codex);
    let sources = [source("other")];
    let mut d = MaterialDraft::default();
    let id = d
        .add(preview(&ctx, &quote(Group::Same), &sources).unwrap())
        .unwrap();
    d.add(preview(&ctx, &Selection::Clipboard(png().into()), &[]).unwrap())
        .unwrap();
    d.prepare(&ctx, &sources, "uncertain").unwrap();
    let data = serde_json::to_string(&d.save()).unwrap();
    for private in ["compact", "同名", "工作账号", &STANDARD.encode(png())] {
        assert!(!data.contains(private))
    }
    let mut restored = MaterialDraft::restore(serde_json::from_str(&data).unwrap());
    assert!(
        restored
            .replace(id, preview(&ctx, &quote(Group::Same), &sources).unwrap())
            .is_err()
    );
    assert!(restored.prepare(&ctx, &sources, "again").is_err());
}

#[test]
fn rejected_replacement_does_not_bind_a_restored_draft() {
    let ctx = context(Codex);
    let sources = [source("other")];
    for delivered in [false, true] {
        let mut d = MaterialDraft::default();
        let id = d
            .add(preview(&ctx, &quote(Group::Same), &sources).unwrap())
            .unwrap();
        d.prepare(&ctx, &sources, "op").unwrap();
        if delivered {
            d.finish("op", true)
        }
        let mut restored = MaterialDraft::restore(d.save());
        let before = serde_json::to_vec(&restored.save()).unwrap();
        assert!(
            restored
                .replace(id, preview(&ctx, &quote(Group::Same), &sources).unwrap())
                .is_err()
        );
        assert!(restored.target.is_none());
        assert_eq!(before, serde_json::to_vec(&restored.save()).unwrap());
    }
}

#[test]
fn corrupt_rasters_never_become_attachments() {
    let mut ctx = context(Dsh);
    ctx.limits
        .mime
        .extend(["image/gif", "image/jpeg", "image/webp"].map(String::from));
    let mut damaged = png();
    damaged[44] ^= 1;
    let mut huge = png();
    huge[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
    for data in [
        b"GIF89a".to_vec(),
        b"GIF87a;".to_vec(),
        b"RIFF1234WEBP".to_vec(),
        vec![255, 216, 255, 217],
        png()[..42].to_vec(),
        damaged,
        huge,
    ] {
        assert!(preview(&ctx, &Selection::Clipboard(data.into()), &[]).is_err());
    }
    assert!(preview(&ctx, &Selection::Clipboard(png().into()), &[]).is_ok());
}

#[test]
fn route_confirmation_is_atomic_and_preserves_two_anchors() {
    let mut ctx = context(Codex);
    let mut sources = [source("other")];
    let mut d = MaterialDraft::default();
    let a = d
        .add(preview(&ctx, &Selection::Clipboard(png().into()), &sources).unwrap())
        .unwrap();
    let b = d
        .add(preview(&ctx, &quote(Group::Same), &sources).unwrap())
        .unwrap();
    let old = ctx.target.clone();
    ctx.target.route = "new".into();
    assert!(d.prepare(&ctx, &sources, "old").is_err());
    let batch = d.repreview(&ctx, &sources).unwrap();
    assert_eq!(batch.rows().count(), 2);
    assert!(batch.rows().all(|(_, p)| p.destination() == &ctx.target));
    assert!(d.prepare(&ctx, &sources, "still_old").is_err());
    let before = serde_json::to_vec(&d.save()).unwrap();
    sources[0].share = false;
    assert!(d.reconfirm(batch, &ctx, &sources).is_err());
    assert!(d.target.as_ref() == Some(&old));
    assert_eq!(before, serde_json::to_vec(&d.save()).unwrap());
    sources[0].share = true;
    for field in 0..3 {
        let mut wrong = context(Codex);
        match field {
            0 => wrong.target.card.push('2'),
            1 => wrong.target.workspace.push('2'),
            _ => wrong.target.user.push('2'),
        }
        assert!(d.repreview(&wrong, &sources).is_err());
        let restored = MaterialDraft::restore(d.save());
        assert!(restored.repreview(&wrong, &sources).is_err());
    }
    let batch = d.repreview(&ctx, &sources).unwrap();
    d.reconfirm(batch, &ctx, &sources).unwrap();
    let out = d.prepare(&ctx, &sources, "ok").unwrap();
    assert_eq!(out.ids, [a, b]);
    assert!(d.repreview(&ctx, &sources).is_err());
    d.finish("ok", true);
    assert!(d.repreview(&ctx, &sources).is_err());
}

#[test]
fn stale_batch_cannot_overwrite_a_new_selection() {
    let ctx = context(Codex);
    let sources = [source("other")];
    let mut d = MaterialDraft::default();
    let id = d
        .add(preview(&ctx, &quote(Group::Same), &sources).unwrap())
        .unwrap();
    let batch = d.repreview(&ctx, &sources).unwrap();
    d.replace(
        id,
        preview(&ctx, &Selection::Clipboard(png().into()), &[]).unwrap(),
    )
    .unwrap();
    assert!(d.reconfirm(batch, &ctx, &sources).is_err());
    assert_eq!(
        d.prepare(&ctx, &sources, "image").unwrap().blocks()[0]["type"],
        "image"
    );
}

#[cfg(unix)]
#[test]
fn selected_object_cannot_be_replaced_before_preview() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("chosen.png");
    std::fs::write(&path, png()).unwrap();
    let selected = std::fs::File::open(&path).unwrap();
    let mut ctx = context(Codex);
    ctx.files
        .push(Grant::original(root.clone(), path.clone(), selected).unwrap());
    let other = root.join("other.png");
    std::fs::write(&other, png()).unwrap();
    std::fs::rename(other, &path).unwrap();
    assert!(preview(&ctx, &Selection::File(path), &[]).is_err());
}

#[cfg(unix)]
#[test]
fn path_only_rejects_permission_change() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("中文 空格");
    std::fs::write(&path, "private").unwrap();
    let mut ctx = context(Codex);
    ctx.files.push(Grant {
        selected: None,
        root,
        path: path.clone(),
        reference: true,
        attach: false,
    });
    let mut draft = MaterialDraft::default();
    draft
        .add(preview(&ctx, &Selection::Path(path.clone()), &[]).unwrap())
        .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0)).unwrap();
    assert!(draft.prepare(&ctx, &[], "send").is_err());
}

#[test]
fn desktop_image_snapshot_rechecks_file_and_does_not_persist_bytes() {
    use crate::protocol::DesktopImage;
    let dir = tempfile::Builder::new().prefix("matou-photos-").tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("选中.png");
    std::fs::write(&file, png()).unwrap();
    let ctx = context(Codex);
    let image = DesktopImage::selected(file.clone()).unwrap();
    let selection = image.selection(&root).unwrap();
    let mut draft = MaterialDraft::default();
    let p = preview(&ctx, &selection, &[]).unwrap();
    assert_eq!(p.summary().name,"选中.png");
    draft.add(p).unwrap();
    assert!(draft.save()[0].selection.is_none());
    assert!(draft.review(&ctx,&[]).is_ok());
    std::fs::write(file,b"changed").unwrap();
    assert!(draft.review(&ctx,&[]).is_err());
}
