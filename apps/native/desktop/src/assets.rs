// Generated from frozen UI assets by the archived export-native-icons.py tool.
use gpui::{AssetSource, SharedString};
use std::borrow::Cow;

pub struct NativeAssets;
impl AssetSource for NativeAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "icons/square-pen.svg" => include_bytes!("../assets/icons/square-pen.svg"),
            "icons/arrow-up.svg" => include_bytes!("../assets/icons/arrow-up.svg"),
            "icons/voice.svg" => include_bytes!("../assets/icons/voice.svg"),
            "icons/plus.svg" => include_bytes!("../assets/icons/plus.svg"),
            "icons/graph-ring.svg" => include_bytes!("../assets/icons/graph-ring.svg"),
            "icons/history.svg" => include_bytes!("../assets/icons/history.svg"),
            "icons/palette.svg" => include_bytes!("../assets/icons/palette.svg"),
            "icons/keyboard.svg" => include_bytes!("../assets/icons/keyboard.svg"),
            "icons/provider-claude.svg" => include_bytes!("../assets/icons/provider-claude.svg"),
            "icons/provider-codex.svg" => include_bytes!("../assets/icons/provider-codex.svg"),
            "icons/provider-deepseek.svg" => include_bytes!("../assets/icons/provider-deepseek.svg"),
            "icons/provider-glm.svg" => include_bytes!("../assets/icons/provider-glm.svg"),
            "icons/provider-shell.svg" => include_bytes!("../assets/icons/provider-shell.svg"),
            "icons/panel-right-open.svg" => include_bytes!("../assets/icons/panel-right-open.svg"),
            "icons/folder-input.svg" => include_bytes!("../assets/icons/folder-input.svg"),
            "icons/layers.svg" => include_bytes!("../assets/icons/layers.svg"),
            "icons/layers-plus.svg" => include_bytes!("../assets/icons/layers-plus.svg"),
            "icons/copy-plus.svg" => include_bytes!("../assets/icons/copy-plus.svg"),
            "icons/copy.svg" => include_bytes!("../assets/icons/copy.svg"),
            "icons/circle-minus.svg" => include_bytes!("../assets/icons/circle-minus.svg"),
            "icons/ellipsis.svg" => include_bytes!("../assets/icons/ellipsis.svg"),
            "icons/x.svg" => include_bytes!("../assets/icons/x.svg"),
            "icons/bell.svg" => include_bytes!("../assets/icons/bell.svg"),
            "icons/message-circle.svg" => include_bytes!("../assets/icons/message-circle.svg"),
            "icons/folder.svg" => include_bytes!("../assets/icons/folder.svg"),
            "icons/pin.svg" => include_bytes!("../assets/icons/pin.svg"),
            "icons/columns-3.svg" => include_bytes!("../assets/icons/columns-3.svg"),
            "icons/settings-2.svg" => include_bytes!("../assets/icons/settings-2.svg"),
            "icons/bot.svg" => include_bytes!("../assets/icons/bot.svg"),
            "icons/git-branch.svg" => include_bytes!("../assets/icons/git-branch.svg"),
            "icons/network.svg" => include_bytes!("../assets/icons/network.svg"),
            "icons/git-commit-horizontal.svg" => {
                include_bytes!("../assets/icons/git-commit-horizontal.svg")
            }
            "icons/upload.svg" => include_bytes!("../assets/icons/upload.svg"),
            "icons/search.svg" => include_bytes!("../assets/icons/search.svg"),
            "icons/book-open.svg" => include_bytes!("../assets/icons/book-open.svg"),
            "icons/eye.svg" => include_bytes!("../assets/icons/eye.svg"),
            "icons/lock.svg" => include_bytes!("../assets/icons/lock.svg"),
            "icons/chevron-down.svg" => include_bytes!("../assets/icons/chevron-down.svg"),
            "icons/chevron-right.svg" => include_bytes!("../assets/icons/chevron-right.svg"),
            "icons/trash-2.svg" => include_bytes!("../assets/icons/trash-2.svg"),
            "icons/pencil.svg" => include_bytes!("../assets/icons/pencil.svg"),
            "icons/goal.svg" => include_bytes!("../assets/icons/goal.svg"),
            "icons/plan.svg" => include_bytes!("../assets/icons/plan.svg"),
            "icons/target.svg" => include_bytes!("../assets/icons/target.svg"),
            "icons/send.svg" => include_bytes!("../assets/icons/send.svg"),
            "icons/compact.svg" => include_bytes!("../assets/icons/compact.svg"),
            "icons/document.svg" => include_bytes!("../assets/icons/document.svg"),
            "icons/photo.svg" => include_bytes!("../assets/icons/photo.svg"),
            "icons/check.svg" => include_bytes!("../assets/icons/check.svg"),
            "icons/play.svg" => include_bytes!("../assets/icons/play.svg"),
            "icons/pause.svg" => include_bytes!("../assets/icons/pause.svg"),
            "icons/task.svg" => include_bytes!("../assets/icons/task.svg"),
            "icons/download.svg" => include_bytes!("../assets/icons/download.svg"),
            "icons/window-minimize.svg" => {
                include_bytes!("../assets/icons/window-minimize.svg")
            }
            #[cfg(any(target_os = "windows", test))]
            "icons/window-maximize.svg" => {
                include_bytes!("../assets/icons/window-maximize.svg")
            }
            #[cfg(any(target_os = "windows", test))]
            "icons/window-restore.svg" => {
                include_bytes!("../assets/icons/window-restore.svg")
            }
            "icons/window-close.svg" => include_bytes!("../assets/icons/window-close.svg"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }
    fn list(&self, _: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
