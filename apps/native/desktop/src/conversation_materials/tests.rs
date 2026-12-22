use super::*;
#[::core::prelude::v1::test]
fn pasted_path_is_not_an_image() {
    assert!(MaterialTray::paste(&gpui::ClipboardItem::new_string("file.png".into())).is_none());
}
#[::core::prelude::v1::test]
fn same_intent_for_files_and_memory_only_image() {
    let file = std::path::PathBuf::from("素材 1.png");
    assert!(
        matches!(MaterialTray::pick(vec![file.clone()]),Some(Intent::Files(v)) if v==[file.clone()])
    );
    assert!(
        matches!(MaterialTray::drop_files(&[file.clone()]),Some(Intent::Files(v)) if v==[file])
    );
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1, 2]);
    assert!(
        matches!(MaterialTray::paste(&gpui::ClipboardItem::new_image(&image)),Some(Intent::Images(v)) if v[0].bytes==[1,2])
    );
}

#[::core::prelude::v1::test]
fn revocation_redacts_even_stale_row_fields() {
    let mut row = Row {
        id: "1".into(),
        name: "private".into(),
        detail: Detail::FileExcerpt {
            text: "private".into(),
        },
        status: Status::Preview,
    };
    assert!(row.caption(InterfaceLocale::Chinese).contains("仅发送所选文字"));
    assert_eq!(row.excerpt(), Some("private"));
    for status in [Status::Denied, Status::Changed, Status::Reattach] {
        row.status = status;
        assert!(!row.caption(InterfaceLocale::Chinese).contains("private"));
        assert!(row.excerpt().is_none());
    }
}

#[::core::prelude::v1::test]
fn path_preview_exposes_the_full_selection_outside_the_truncated_header() {
    let mut row = Row {
        id: "path".into(),
        name: format!(r"D:\{}\资料 第二份.txt", "long folder name".repeat(5)),
        detail: Detail::Path { directory: false, literal: None },
        status: Status::Preview,
    };
    assert_eq!(row.excerpt(), Some(row.name.as_str()));
    let text = format!("仅引用路径：{}", serde_json::json!(row.name));
    row.detail = Detail::Path { directory: false, literal: Some(text.clone()) };
    assert_eq!(row.excerpt(), Some(text.as_str()));
    assert!(row.caption(InterfaceLocale::Chinese).starts_with("资料 第二份.txt"));
    row.status = Status::Changed;
    assert_eq!(row.excerpt(), None);
    assert!(!row.caption(InterfaceLocale::Chinese).contains("资料"));
}

#[::core::prelude::v1::test]
fn local_preview_construction_never_dispatches() {
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    let handler: Handler = Rc::new(|_, _, _| panic!("preview dispatched an intent"));
    let rows = vec![
        Row {
            id: "a".into(),
            name: "图.png".into(),
            status: Status::Pending,
            detail: Detail::Original {
                thumbnail: None,
                mime: "image/png".into(),
                bytes: 100,
            },
        },
        Row {
            id: "b".into(),
            name: "目录 1".into(),
            status: Status::Failed,
            detail: Detail::Path { directory: true, literal: None },
        },
        Row {
            id: "c".into(),
            name: "资料.txt".into(),
            status: Status::Preview,
            detail: Detail::FileExcerpt {
                text: "答复".into(),
            },
        },
    ];
    let tray = MaterialTray {
        destination: "Codex · 工作账号".into(),
        rows,
    };
    let style = ConversationStyle::resolve(&resolve_builtin_skin(AppTheme::Light, 0));
    let _surface = MaterialTray::bind_drop(
        tray.render(&style, handler.clone(), InterfaceLocale::Chinese),
        handler,
    );
    assert!(MaterialTray::picker_options().files);
    assert!(MaterialTray::pick(vec![]).is_none());
}

#[::core::prelude::v1::test]
fn image_selection_revoked_requires_removal_not_recheck() {
    assert!(Status::Changed.action(InterfaceLocale::Chinese).is_none());
    assert!(Status::Changed.label(InterfaceLocale::Chinese).contains("移除后重新附加"));
    assert!(Status::Delivered.action(InterfaceLocale::Chinese).is_none());
    assert!(
        Status::Unresolved
            .action(InterfaceLocale::Chinese)
            .is_none()
    );
}
#[::core::prelude::v1::test]
fn desktop_decode_checks_real_pixels_and_budget() {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    let data = out.into_inner();
    assert!(MaterialTray::valid_image(&data, data.len()));
    assert!(!MaterialTray::valid_image(&data, 1));
    assert!(!MaterialTray::valid_image(&data[..35], data.len()));
    assert!(!MaterialTray::valid_image(b"GIF89a", 100));
}

#[::core::prelude::v1::test]
fn desktop_image_batch_is_all_or_nothing_and_preview_only() {
    use matou_native_runtime::protocol::{MaterialEdit, MaterialPick};
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 2).write_to(&mut out, image::ImageFormat::Png).unwrap();
    let data = out.into_inner();
    let valid = gpui::Image::from_bytes(gpui::ImageFormat::Png, data);
    let bad = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![0]);
    assert!(MaterialTray::prepare(Intent::Images(vec![valid.clone(),bad]), 1).is_none());
    assert!(MaterialTray::prepare(Intent::Images(vec![valid.clone();5]), 1).is_none());
    let (preview, thumbnails) = MaterialTray::prepare(Intent::Images(vec![valid]), 1).unwrap();
    assert_eq!(thumbnails.len(), 1);
    assert!(matches!(preview,MaterialEdit::Preview(items) if matches!(&items[..], [MaterialPick::Image(_)])));
}

#[::core::prelude::v1::test]
fn oversized_clipboard_image_is_consumed_without_copying_payload_or_pasting_text() {
    let data = vec![0; matou_native_runtime::protocol::DesktopImage::MAX_SOURCE_BYTES + 1];
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, data);
    let intent = MaterialTray::paste(&gpui::ClipboardItem::new_image(&image));
    assert!(matches!(intent, Some(Intent::Images(batch)) if batch.is_empty()));
}
