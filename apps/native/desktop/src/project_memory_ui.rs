#[cfg(test)]
mod tests {
    use super::{Filter, Load, Mode};
    #[test]
    fn project_memory_real_settings_scroll() {
        use super::super::{RuntimeCommands, SettingsPage, SettingsShell};
        use super::*;
        struct Stage(Entity<SettingsShell>);
        impl Render for Stage {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .pl(px(260.))
                    .pt(px(44.))
                    .child(self.0.clone())
            }
        }
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&root).unwrap();
        let mut s = Snapshot::load(&root, &root, &root).unwrap();
        for n in 0..34 {
            s.change(Change::Add(
                format!("规则 {n}"),
                format!("项目规则正文 {n}"),
                false,
            ))
            .unwrap();
        }
        for (n, i) in s.items.iter_mut().enumerate() {
            i.source = if n == 0 { "codex" } else { "claude-code" }
        }
        let mut app = TestAppContext::single();
        let executor = app.executor();
        let (stage, cx) = app.add_window_view(|w, cx| {
            Stage(cx.new(|cx| {
                let mut shell = SettingsShell::new(RuntimeCommands::for_test(), w, cx);
                shell.appearance.root = Some(root.clone());
                shell.page = SettingsPage::Memory;
                shell.locale = InterfaceLocale::Chinese;
                shell.memory_projects = vec![("Demo".into(), root.clone())];
                shell.memory = Some(cx.new(|cx| {
                    let mut p =
                        Panel::new(root.clone(), vec![], shell.locale, shell.skin.clone(), cx);
                    p.home = Some(root.clone());
                    p.projects = shell.memory_projects.clone();
                    p.load.begin(root.clone());
                    p.snap = Some(Arc::new(s));
                    p.rebuild(None);
                    p
                }));
                shell
            }))
        });
        cx.simulate_resize(size(px(1200.), px(780.)));
        let shell = stage.update(cx, |s, _| s.0.clone());
        let (panel, outer) = shell.update(cx, |s, _| (s.memory.clone().unwrap(), s.scroll.clone()));
        let inner = panel.update(cx, |p, _| p.list.clone());
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|w, cx| {
                w.draw(cx).clear();
            });
        };
        // SettingsShell slides 3 px on entry using std::time::Instant.
        draw(cx);
        std::thread::sleep(std::time::Duration::from_millis(
            super::super::SETTINGS_ANIMATION_MS + 5,
        ));
        draw(cx);
        println!(
            "viewport {:?} outer max {:?} tabs {:?} add {:?}",
            inner.viewport_bounds(),
            outer.max_offset(),
            cx.debug_bounds("all"),
            cx.debug_bounds("add")
        );
        let row_height = inner.bounds_for_item(0).unwrap().size.height;
        let list_height = inner.viewport_bounds().size.height;
        assert_eq!(list_height, row_height * (list_height / row_height).floor());
        assert!(inner.viewport_bounds().bottom() < outer.bounds().bottom());
        for (top, row) in [(0, 0), (14, 16), (34, 33)] {
            if top != 0 {
                inner.scroll_to(ListOffset {
                    item_ix: top,
                    offset_in_item: px(12.),
                });
                outer.set_offset(point(
                    px(0.),
                    if row == 33 {
                        -outer.max_offset().height
                    } else {
                        px(-18.)
                    },
                ));
            }
            draw(cx);
            let measure = || {
                let pos = inner.logical_scroll_top();
                (
                    outer.offset(),
                    pos.item_ix,
                    pos.offset_in_item,
                    inner.bounds_for_item(row),
                )
            };
            let before = measure();
            let b = before.3.unwrap();
            println!("row {row} before {before:?}");
            cx.simulate_click(
                point(b.right() - px(31.), b.top() + px(30.)),
                Modifiers::none(),
            );
            draw(cx);
            let menu = cx.debug_bounds("memory-menu");
            println!("after {:?} menu {menu:?}", measure());
            let menu = menu.unwrap();
            assert_eq!(measure(), before);
            assert!(
                (menu.top() - b.top() - px(48.)).abs() < px(5.)
                    || (menu.bottom() - b.top() - px(12.)).abs() < px(5.)
            );
            cx.simulate_keystrokes("escape");
            draw(cx);
            assert_eq!(measure(), before);
            panel.update(cx, |p, _| assert!(p.menu.is_none()));
            let arrow = point(b.right() - px(31.), b.top() + px(30.));
            cx.simulate_click(arrow, Modifiers::none());
            draw(cx);
            panel.update(cx, |p, _| {
                let s = p.snap.as_ref().unwrap();
                assert_eq!(&p.menu.as_ref().unwrap().0, &s.items[row].id);
                assert!(p.expanded.is_none());
            });
            cx.simulate_keystrokes("down");
            draw(cx);
            println!("down {:?}", measure());
            assert_eq!(measure(), before);
            let private = cx.debug_bounds("memory-private").unwrap().center();
            cx.simulate_click(private, Modifiers::none());
            draw(cx);
            println!("saved {:?}", measure());
            panel.update(cx, |p, _| {
                assert!(p.menu.is_none() && p.expanded.is_none());
                assert_eq!(p.snap.as_ref().unwrap().items[row].mode, Mode::Off);
            });
            assert_eq!(measure(), before);
            cx.simulate_click(b.center(), Modifiers::none());
            draw(cx);
            println!("expanded {:?}", measure());
            panel.update(cx, |p, _| {
                assert!(p.expanded.is_some());
                assert_eq!(
                    p.full_text.as_ref(),
                    Some(&p.snap.as_ref().unwrap().items[row].summary)
                );
            });
            assert_eq!(measure().0, before.0);
            assert_eq!(measure().3.unwrap().origin, b.origin);
            cx.simulate_click(b.center(), Modifiers::none());
            draw(cx);
            assert_eq!(measure(), before);
        }
        outer.set_offset(Point::default());
        draw(cx);
        let wheel_at = inner.viewport_bounds().center();
        let before = outer.offset();
        let start = inner.logical_scroll_top();
        cx.simulate_event(ScrollWheelEvent {
            position: wheel_at,
            delta: ScrollDelta::Pixels(point(px(0.), px(26.))),
            ..Default::default()
        });
        draw(cx);
        println!(
            "wheel up outer {before:?} -> {:?}, inner {start:?} -> {:?}",
            outer.offset(),
            inner.logical_scroll_top()
        );
        cx.simulate_event(ScrollWheelEvent {
            position: wheel_at,
            delta: ScrollDelta::Pixels(point(px(0.), px(-26.))),
            ..Default::default()
        });
        draw(cx);
        println!(
            "wheel down outer {:?}, inner {:?}",
            outer.offset(),
            inner.logical_scroll_top()
        );
        assert_eq!(outer.offset(), before);
        // A state change should not send a filtered list back to its start.
        panel.update(cx, |p, cx| {
            p.filter.query = "规则".into();
            p.search_bodies(cx);
            cx.notify();
        });
        inner.scroll_to(ListOffset {
            item_ix: 14,
            offset_in_item: px(12.),
        });
        draw(cx);
        let b = inner.bounds_for_item(15).unwrap();
        let arrow = point(b.right() - px(31.), b.top() + px(30.));
        cx.simulate_click(arrow, Modifiers::none());
        draw(cx);
        let private = cx.debug_bounds("memory-private").unwrap().center();
        cx.simulate_click(private, Modifiers::none());
        draw(cx);
        println!("filtered saved {:?}", inner.logical_scroll_top());
        executor.advance_clock(std::time::Duration::from_millis(200));
        draw(cx);
        println!("after body results {:?}", inner.logical_scroll_top());
        panel.update(cx, |p, _| assert!(!p.body_hits.is_empty()));
        assert_eq!(inner.logical_scroll_top().item_ix, 14);
        let serial = panel.update(cx, |p, _| p.load.serial);
        let trigger = cx.debug_bounds("projects").unwrap();
        cx.simulate_click(trigger.center(), Modifiers::none());
        draw(cx);
        let current = cx.debug_bounds("project-0").unwrap();
        assert!(cx.debug_bounds("project-1").is_none());
        cx.simulate_click(current.center(), Modifiers::none());
        draw(cx);
        panel.update(cx, |p, _| {
            assert!(p.switching.is_none());
            assert_eq!(p.load.serial, serial);
            assert_eq!(p.filter.query, "规则");
        });
        assert_eq!(inner.logical_scroll_top().item_ix, 14);
        assert_eq!(inner.logical_scroll_top().offset_in_item, px(12.));
        panel.update(cx, |p, cx| {
            // The full body is still present on disk for this row.
            let item = &mut Arc::make_mut(p.snap.as_mut().unwrap()).items[0];
            item.title = "Body only".into();
            item.summary = "Short".into();
            p.search_bodies(cx);
            assert_eq!(p.rows.len(), 33);
        });
        inner.scroll_to(ListOffset {
            item_ix: 14,
            offset_in_item: px(12.),
        });
        draw(cx);
        let pos = inner.bounds_for_item(15).unwrap();
        executor.advance_clock(std::time::Duration::from_millis(200));
        draw(cx);
        assert_eq!(inner.bounds_for_item(16).unwrap(), pos);
        println!(
            "earlier match arrived {:?} same visible row {:?}",
            inner.logical_scroll_top(),
            pos
        );
        let tab = cx.debug_bounds("all").unwrap();
        let search = cx.debug_bounds("memory-search").unwrap();
        let add = cx.debug_bounds("add").unwrap();
        let line = panel.update(cx, |p, cx| p.inputs[0].read(cx).text_bounds().unwrap());
        println!("708 toolbar tab={tab:?} search={search:?} text={line:?} add={add:?}");
        assert_eq!(inner.viewport_bounds().size.width, px(706.));
        assert!((tab.center().y - add.center().y).abs() <= px(1.));
        assert!((search.center().y - line.center().y).abs() <= px(1.));
        assert!((search.center().y - add.center().y).abs() <= px(1.));
        assert!(search.right() <= add.left());
        assert_eq!(tab.size.height, px(37.));
        let mut previous = tab;
        for key in ["claude-code", "codex", "antigravity", "dsh", "manual"] {
            let source = cx.debug_bounds(key).unwrap();
            assert!((source.center().y - tab.center().y).abs() <= px(1.));
            assert!((source.left() - previous.right() - px(12.)).abs() <= px(1.));
            assert!(source.right() <= search.left());
            previous = source;
        }
        let other = root.join("other");
        std::fs::create_dir(&other).unwrap();
        let mut other_snapshot = Snapshot::load(&root, &root, &other).unwrap();
        other_snapshot.change(Change::Enable(true)).unwrap();
        other_snapshot
            .change(Change::Add("Only here".into(), "Other note".into(), false))
            .unwrap();
        panel.update(cx, |p, cx| {
            p.projects.push(("Demo".into(), other.clone()));
            cx.notify()
        });
        outer.set_offset(point(px(0.), px(-12.)));
        draw(cx);
        let switch = cx.debug_bounds("projects").unwrap();
        let y = inner.viewport_bounds().top();
        for way in 0..3 {
            cx.simulate_click(switch.center(), Modifiers::none());
            draw(cx);
            let popup = cx.debug_bounds("project-menu").unwrap();
            println!("switch={switch:?} popup={popup:?}");
            assert!(popup.top() >= switch.bottom() && popup.top() - switch.bottom() < px(8.));
            assert_eq!(inner.viewport_bounds().top(), y);
            match way {
                0 => cx.simulate_keystrokes("escape"),
                1 => cx.simulate_click(point(px(610.), px(280.)), Modifiers::none()),
                _ => {
                    let second = cx.debug_bounds("project-1").unwrap();
                    cx.simulate_click(second.center(), Modifiers::none());
                }
            }
            draw(cx);
            panel.update(cx, |p, _| {
                assert!(p.switching.is_none());
                assert_eq!(&p.load.root, if way == 2 { &other } else { &root });
            });
        }
        assert_eq!(outer.offset(), Point::default());
        assert_eq!(inner.logical_scroll_top().item_ix, 0);
        panel.update(cx, |p, _| {
            let s = p.snap.as_ref().unwrap();
            assert!(s.enabled && s.items.len() == 1);
            assert_eq!(s.items[0].title, "Only here");
        });
        cx.simulate_resize(size(px(960.), px(780.)));
        draw(cx);
        let narrow = cx.debug_bounds("memory-search").unwrap();
        let add = cx.debug_bounds("add").unwrap();
        println!("narrow search={narrow:?} add={add:?}");
        assert!((narrow.center().y - add.center().y).abs() <= px(1.) && add.right() <= px(960.));

        cx.simulate_click(
            point(narrow.left() + px(8.), narrow.center().y),
            Modifiers::none(),
        );
        cx.simulate_input("Only");
        draw(cx);
        panel.update(cx, |p, _| {
            assert_eq!(p.filter.query, "only");
            assert_eq!(p.rows.len(), 1);
        });
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn project_memory_gpui_clicks() {
        use super::*;
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&root).unwrap();
        let mut s = Snapshot::load(&root, &root, &root).unwrap();
        s.change(Change::Enable(true)).unwrap();
        for i in 0..4 {
            s.change(Change::Add(
                format!("测试项目规则 {i}"),
                format!("只在当前项目生效 {i}"),
                false,
            ))
            .unwrap();
        }
        let id = s.items.last().unwrap().id.clone();
        let mut app = TestAppContext::single();
        let (panel, cx) = app.add_window_view(|_, cx| {
            let mut p = Panel::new(
                root.clone(),
                vec![],
                InterfaceLocale::Chinese,
                resolve_builtin_skin(AppTheme::Light, 0),
                cx,
            );
            p.home = Some(root.clone());
            p.projects.push(("Fixture".into(), root.clone()));
            p.load.begin(root.clone());
            p.snap = Some(Arc::new(s));
            p.rebuild(None);
            p
        });
        cx.simulate_resize(size(px(860.), px(660.)));
        fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
            cx.run_until_parked();
            cx.update(|w, cx| {
                w.draw(cx).clear();
            });
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"));
            println!("{selector} {b:?}");
            b
        }
        fn click(cx: &mut VisualTestContext, key: &'static str) {
            let b = bounds(cx, key);
            cx.simulate_click(b.center(), Modifiers::none());
            cx.run_until_parked();
        }
        let row = bounds(cx, "memory-row");
        assert!(row.bottom() < px(660.));
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        panel.update(cx, |p, _| {
            assert_eq!(p.expanded.as_ref(), Some(&id));
            assert_eq!(
                p.full_text.as_ref(),
                Some(&p.snap.as_ref().unwrap().items.last().unwrap().summary)
            );
        });
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        panel.update(cx, |p, _| assert!(p.expanded.is_none()));
        click(cx, "memory-mode");
        let menu = bounds(cx, "memory-menu");
        assert!(menu.bottom() <= px(660.) && menu.top() >= px(0.));
        assert_eq!(bounds(cx, "memory-row"), row);
        panel.update(cx, |p, _| assert!(p.menu.is_some() && p.expanded.is_none()));
        cx.simulate_keystrokes("escape");
        panel.update(cx, |p, _| assert!(p.menu.is_none() && p.expanded.is_none()));
        click(cx, "memory-mode");
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        panel.update(cx, |p, _| assert!(p.menu.is_none() && p.expanded.is_none()));
        click(cx, "memory-mode");
        click(cx, "memory-private");
        panel.update(cx, |p, _| assert!(p.menu.is_none() && p.expanded.is_none()));
        assert_eq!(
            Snapshot::load(&root, &root, &root)
                .unwrap()
                .items
                .last()
                .unwrap()
                .mode,
            Mode::Off
        );
        click(cx, "filter-Opening");
        bounds(cx, "memory-empty");
        click(cx, "filter-Opening");
        click(cx, "dsh");
        bounds(cx, "memory-empty");
        click(cx, "add");
        cx.simulate_input("新增");
        let body = bounds(cx, "body");
        assert_eq!(body.size.height, px(112.));
        cx.simulate_click(body.center(), Modifiers::none());
        cx.simulate_input("新增正文");
        panel.update(cx, |p, cx| {
            assert_eq!(p.inputs[2].read(cx).text, "新增正文");
            assert!(p.opening);
        });
        click(cx, "save");
        bounds(cx, "memory-row");
        panel.update(cx, |p, _| {
            assert!(p.filter.source == Some("manual") && p.filter.mode.is_none());
            assert_eq!(p.snap.as_ref().unwrap().items[p.rows[0]].title, "新增");
        });
        click(cx, "all");
        cx.simulate_resize(size(px(390.), px(750.)));
        let mode = bounds(cx, "memory-mode");
        // At the narrow breakpoint the mockup places the control below the text.
        let row = bounds(cx, "memory-row");
        assert_eq!(mode.left(), row.left() + px(16.));
        assert_eq!(mode.size.width, px(116.));
        assert!(mode.right() <= px(390.) && mode.top() > row.top() + px(60.));
        panel.update(cx, |p, cx| {
            let items = &mut Arc::make_mut(p.snap.as_mut().unwrap()).items;
            for i in 0..1000 {
                let mut extra = items[0].clone();
                extra.id = format!("fixture-{i}");
                items.push(extra);
            }
            p.rebuild(None);
            cx.notify();
        });
        bounds(cx, "memory-row");
        panel.update(cx, |p, _| {
            assert_eq!(p.list.item_count(), 1005);
            assert!(p.list.bounds_for_item(0).is_some());
            assert!(p.list.bounds_for_item(1004).is_none());
        });
        click(cx, "preview");
        bounds(cx, "target-dsh");
        click(cx, "target-dsh");
        bounds(cx, "memory-close");
        panel.update(cx, |p, _| {
            assert_eq!(p.target, "dsh");
            assert!(p.excluded.item_count() > 990);
            assert!(p.excluded.bounds_for_item(990).is_none());
        });
        click(cx, "memory-close");
        let other = root.join("other");
        std::fs::create_dir(&other).unwrap();
        panel.update(cx, |p, cx| {
            p.scan(root.clone(), cx);
            p.scan(other.clone(), cx);
        });
        bounds(cx, "memory-empty");
        panel.update(cx, |p, _| {
            assert_eq!(p.load.root, other);
            assert!(p.rows.is_empty() && p.menu.is_none() && !p.snap.as_ref().unwrap().enabled);
        });
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn project_memory_gpui_sheets() {
        use super::{Change, InterfaceLocale, Panel, Sheet, Snapshot};
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use gpui::TestAppContext;
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&root).unwrap();
        let mut s = Snapshot::load(&root, &root, &root).unwrap();
        s.change(Change::Enable(true)).unwrap();
        s.change(Change::Add("fixture".into(), "short".into(), true))
            .unwrap();
        s.change(Change::Add("catalog".into(), "long".into(), false))
            .unwrap();
        let mut app = TestAppContext::single();
        let handle = app.add_window(|_, cx| {
            let mut panel = Panel::new(
                root.clone(),
                vec![],
                InterfaceLocale::Chinese,
                resolve_builtin_skin(AppTheme::Light, 0),
                cx,
            );
            panel.home = Some(root.clone());
            panel.projects.push(("Fixture".into(), root.clone()));
            panel.load.begin(root.clone());
            panel.snap = Some(std::sync::Arc::new(s));
            panel.rebuild(None);
            panel
        });
        for sheet in [Sheet::List, Sheet::Preview, Sheet::Add] {
            handle
                .update(&mut app, |panel, _, cx| {
                    panel.sheet = sheet;
                    if sheet == Sheet::Preview {
                        panel.skin = resolve_builtin_skin(AppTheme::Dark, 0);
                        panel.locale = InterfaceLocale::English;
                    }
                    cx.notify();
                })
                .unwrap();
            app.refresh().unwrap();
            app.run_until_parked();
        }
        handle
            .update(&mut app, |panel, _, cx| {
                panel.save(Change::Add("bad".into(), "字".repeat(201), false), cx);
            })
            .unwrap();
        app.run_until_parked();
        handle
            .update(&mut app, |panel, _, _| {
                assert_eq!(panel.snap.as_ref().unwrap().items.len(), 2);
                assert!(panel.status.contains("200"));
            })
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn project_memory_combined_filters_and_late_results() {
        let mut filter = Filter::default();
        filter.toggle(Mode::Opening);
        filter.query = "RULE".into();
        filter.source = Some("manual");
        assert!(filter.matches("manual", Mode::Opening, "my rule", "", false));
        assert!(!filter.matches("manual", Mode::Off, "my rule", "", false));
        assert!(!filter.matches("codex", Mode::Opening, "my rule", "", false));
        filter.toggle(Mode::Opening);
        assert!(filter.matches("manual", Mode::Off, "", "rule", false));
        assert!(filter.matches("manual", Mode::Off, "", "", true));
        assert!(!filter.matches("codex", Mode::Off, "", "", true));
        let mut state = Load::default();
        let old = state.begin("a".into());
        let new = state.begin("b".into());
        assert!(!state.accepts(&old));
        assert!(state.accepts(&new));
    }
}

use crate::{
    rename_input::{RenameInput, RenameInputEvent},
    skin_engine::ResolvedSkin,
};
use gpui::{prelude::*, *};
use matou_native_core::sessions::InterfaceLocale;
use matou_native_runtime::project_memory::{Change, Item, Mode, Snapshot};
use std::{path::PathBuf, sync::Arc};

#[derive(Default)]
struct Filter {
    mode: Option<Mode>,
    source: Option<&'static str>,
    query: String,
}
impl Filter {
    fn toggle(&mut self, m: Mode) {
        self.mode = (self.mode != Some(m)).then_some(m)
    }
    fn matches(
        &self,
        source: &str,
        mode: Mode,
        title: &str,
        summary: &str,
        body_hit: bool,
    ) -> bool {
        self.mode.is_none_or(|m| m == mode)
            && self.source.is_none_or(|s| s == source)
            && (body_hit
                || self.query.is_empty()
                || [title, summary]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&self.query.to_lowercase())))
    }
}
#[derive(Default)]
struct Load {
    root: PathBuf,
    serial: u64,
}
impl Load {
    fn begin(&mut self, root: PathBuf) -> (PathBuf, u64) {
        self.root = root.clone();
        self.serial += 1;
        (root, self.serial)
    }
    fn accepts(&self, t: &(PathBuf, u64)) -> bool {
        self.serial == t.1 && self.root == t.0
    }
}
const SOURCES: [&str; 5] = ["codex", "claude-code", "antigravity", "dsh", "manual"];
const MODES: [Mode; 3] = [Mode::Opening, Mode::Catalog, Mode::Off];
fn source_name(s: &str, l: InterfaceLocale) -> &'static str {
    match s {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "dsh" => "DSH",
        "manual" => l.text("手动添加", "Manual"),
        _ => l.text("全部", "All"),
    }
}
fn mode_name(m: Mode, l: InterfaceLocale) -> &'static str {
    match m {
        Mode::Off => l.text("不共享", "Private"),
        Mode::Opening => l.text("开场带入", "At start"),
        Mode::Catalog => l.text("按需查阅", "On demand"),
    }
}
#[derive(PartialEq, Clone, Copy)]
enum Sheet {
    List,
    Add,
    Preview,
}
// Built once per open/target. Only the visible exclusion rows need localized text.
struct Preview {
    opening: Vec<Item>,
    catalog: Vec<Item>,
    excluded: Vec<(String, &'static str)>,
}
pub(crate) struct Panel {
    home: Option<PathBuf>,
    data: PathBuf,
    projects: Vec<(String, PathBuf)>,
    load: Load,
    snap: Option<Arc<Snapshot>>,
    pub locale: InterfaceLocale,
    pub skin: Arc<ResolvedSkin>,
    filter: Filter,
    body_hits: std::collections::HashSet<String>,
    search: Option<Task<()>>,
    busy: bool,
    status: String,
    toast: Option<(String, bool)>,
    toast_task: Option<Task<()>>,
    scanned: Option<std::time::Instant>,
    search_failed: bool,
    stale: bool,
    restore: Option<FocusHandle>,
    add_focus: FocusHandle,
    preview_focus: FocusHandle,
    sheet_controls: Vec<FocusHandle>,
    switch_changed: Option<std::time::Instant>,
    expanded: Option<String>,
    full_text: Option<String>,
    menu: Option<(String, Bounds<Pixels>)>,
    menu_focus: FocusHandle,
    rows: Vec<usize>,
    list: ListState,
    list_height: std::rc::Rc<std::cell::Cell<Pixels>>,
    preview: std::cell::OnceCell<Preview>,
    excluded: ListState,
    switching: Option<Bounds<Pixels>>,
    pub(super) page_scroll: ScrollHandle,
    reason: bool,
    sheet: Sheet,
    target: &'static str,
    opening: bool,
    inputs: [Entity<RenameInput>; 3],
    _subs: Vec<Subscription>,
}
impl Panel {
    pub fn new(
        data: PathBuf,
        projects: Vec<(String, PathBuf)>,
        locale: InterfaceLocale,
        skin: Arc<ResolvedSkin>,
        cx: &mut Context<Self>,
    ) -> Self {
        let inputs = std::array::from_fn(|i| {
            cx.new(|cx| {
                let mut field = if i == 2 {
                    let focus = cx.focus_handle().tab_stop(true);
                    let mut f = RenameInput::instructions(String::new(), focus, cx);
                    f.set_inline_document_layout(px(9.));
                    f
                } else {
                    RenameInput::session_loader_search("", cx)
                };
                field.placeholder = match i {
                    0 => locale.text("搜索标题或内容…", "Search title or content…"),
                    1 => locale.text(
                        "例如：发版前先核对签名与安装包版本",
                        "Example: Verify signing and version before release",
                    ),
                    _ => locale.text(
                        "写下希望新会话记住的长期原则或习惯…",
                        "Write a lasting rule or habit for new sessions…",
                    ),
                }
                .into();
                field.set_dialog_skin(&skin);
                if i != 0 {
                    field.memory_field(if i == 1 { 48 } else { 200 }, &skin);
                }
                field.centered_search = i == 0;
                field
            })
        });
        let subs = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| {
                cx.subscribe(input, move |this: &mut Self, field, event, cx| {
                    match event {
                        RenameInputEvent::Changed if i == 0 => {
                            let query = field.read(cx).text.trim().to_lowercase();
                            if query == this.filter.query {
                                return;
                            }
                            this.filter.query = query;
                            this.search_bodies(cx);
                        }
                        RenameInputEvent::Cancel => {
                            this.dismiss(cx);
                        }
                        _ => {}
                    }
                    cx.notify();
                })
            })
            .collect();
        let mut panel = Self {
            home: std::env::home_dir(),
            data,
            projects,
            load: Load::default(),
            snap: None,
            locale,
            skin,
            filter: Filter::default(),
            body_hits: Default::default(),
            search: None,
            busy: false,
            status: String::new(),
            toast: None,
            toast_task: None,
            scanned: None,
            search_failed: false,
            stale: false,
            restore: None,
            add_focus: cx.focus_handle().tab_stop(true),
            preview_focus: cx.focus_handle().tab_stop(true),
            sheet_controls: (0..6).map(|_| cx.focus_handle().tab_stop(true)).collect(),
            switch_changed: None,
            expanded: None,
            full_text: None,
            menu: None,
            menu_focus: cx.focus_handle(),
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(80.)),
            list_height: Default::default(),
            preview: Default::default(),
            excluded: ListState::new(0, ListAlignment::Top, px(40.)),
            switching: None,
            page_scroll: ScrollHandle::new(),
            reason: false,
            sheet: Sheet::List,
            target: "codex",
            opening: false,
            inputs,
            _subs: subs,
        };
        if let Some((_, path)) = panel.projects.first() {
            panel.scan(path.clone(), cx);
        }
        panel
    }
    pub(super) fn set_skin(&mut self, skin: Arc<ResolvedSkin>, cx: &mut Context<Self>) {
        if Arc::ptr_eq(&self.skin, &skin) {
            return;
        }
        self.skin = skin;
        for (i, input) in self.inputs.iter().enumerate() {
            input.update(cx, |e, cx| {
                e.set_dialog_skin(&self.skin);
                if i != 0 {
                    e.memory_field(if i == 1 { 48 } else { 200 }, &self.skin)
                }
                cx.notify()
            });
        }
        cx.notify();
    }
    pub(super) fn composing(&self, cx: &App) -> bool {
        self.inputs.iter().any(|i| i.read(cx).composing())
    }
    pub(super) fn modal(&self) -> bool {
        self.sheet != Sheet::List
    }
    pub(super) fn tab(&self, backward: bool, w: &mut Window, cx: &App) {
        let mut order = vec![self.sheet_controls[0].clone()];
        if self.sheet == Sheet::Add {
            order.extend(self.inputs[1..].iter().map(|i| i.read(cx).focus.clone()));
            order.extend_from_slice(&self.sheet_controls[1..4]);
        } else {
            let count = self.preview.get().map_or(0, |v| v.catalog.len());
            order.extend_from_slice(&self.sheet_controls[1..5 + count]);
            if self.expanded.is_some() {
                order.push(self.sheet_controls[5 + count].clone());
            }
        }
        let n = order.len();
        let next = order.iter().position(|h| h.is_focused(w)).map_or(0, |i| {
            if backward {
                (i + n - 1) % n
            } else {
                (i + 1) % n
            }
        });
        w.focus(&order[next]);
    }
    fn feedback(&mut self, message: String, warn: bool, cx: &mut Context<Self>) {
        self.toast = Some((message, warn));
        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            let _ = this.update(cx, |p, cx| {
                p.toast = None;
                cx.notify()
            });
        }));
        cx.notify()
    }
    fn scan_time(&self) -> String {
        let mins = self.scanned.map_or(0, |v| v.elapsed().as_secs() / 60);
        if mins == 0 {
            self.locale.text("刚刚", "just now").into()
        } else if self.locale == InterfaceLocale::Chinese {
            format!("{mins} 分钟前")
        } else {
            format!("{mins} min ago")
        }
    }
    fn locate(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(s) = self.snap.clone() else { return };
        let (data, home, root, serial) = (
            self.data.clone(),
            self.home.clone(),
            self.load.root.clone(),
            self.load.serial,
        );
        let key = id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { s.source_file(&data, &home?, &root, &key) });
        cx.spawn(async move |this, cx| {
            let file = task.await;
            let _ = this.update(cx, |p, cx| {
                if p.load.serial != serial || p.expanded.as_ref() != Some(&id) || p.modal() {
                    return;
                }
                if let Some(file) = file.filter(|p| p.to_str().is_some()) {
                    cx.reveal_path(&file);
                } else {
                    p.feedback(
                        p.locale
                            .text(
                                "来源或权限已变化，请重新扫描。",
                                "Source changed. Rescan to retry.",
                            )
                            .into(),
                        true,
                        cx,
                    )
                }
            });
        })
        .detach();
    }
    fn search_bodies(&mut self, cx: &mut Context<Self>) {
        self.search_failed = false;
        self.search = None;
        self.body_hits.clear();
        self.rebuild(None);
        if self.filter.query.is_empty() {
            return;
        }
        let query = self.filter.query.clone();
        let path = self.load.root.clone();
        let data = self.data.clone();
        let home = self.home.clone();
        let root = path.clone();
        self.search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(160))
                .await;
            let hits = cx
                .background_executor()
                .spawn(async move { Snapshot::body_matches(&data, &home?, &path, &query).ok() })
                .await;
            let _ = this.update(cx, |p, cx| {
                if p.load.root == root {
                    p.search = None;
                    p.search_failed = hits.is_none();
                    if p.search_failed && !p.rows.is_empty() {
                        p.feedback(
                            p.locale
                                .text("全文搜索失败，请重新扫描。", "Search failed. Rescan.")
                                .into(),
                            true,
                            cx,
                        );
                    }
                    p.body_hits = hits.unwrap_or_default();
                    // A body search can only add matches to this query. Let GPUI
                    // keep the visible item and its offset if earlier rows arrive.
                    let rows = p.matching_rows();
                    if rows.len() != p.rows.len() {
                        let mut old = p.rows.iter().peekable();
                        for (position, index) in rows.iter().enumerate() {
                            if old.peek() == Some(&index) {
                                old.next();
                            } else {
                                p.list.splice(position..position, 1);
                            }
                        }
                        p.rows = rows;
                    }
                    cx.notify()
                }
            });
        }));
    }
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if self.menu.take().is_some() || self.switching.take().is_some() {
            cx.notify();
            return true;
        }
        let changed = self.sheet != Sheet::List;
        if changed {
            self.restore = Some(if self.sheet == Sheet::Add {
                self.add_focus.clone()
            } else {
                self.preview_focus.clone()
            });
            self.status.clear();
            self.stale = false;
        }
        self.preview.take();
        self.sheet = Sheet::List;
        self.menu = None;
        self.switching = None;
        self.expanded = None;
        self.full_text = None;
        if changed {
            cx.notify()
        }
        changed
    }
    fn scan(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.menu = None;
        self.switching = None;
        if self.busy && self.load.root == path {
            return;
        }
        self.toast = None;
        if self.load.root != path {
            self.page_scroll.set_offset(Point::default());
            self.snap = None;
            self.filter = Filter::default();
            self.search_bodies(cx);
            self.inputs[0].update(cx, |e, cx| e.clear_sensitive(cx));
            self.reason = false;
        }
        self.dismiss(cx);
        self.request(path, None, cx);
    }
    fn save(&mut self, c: Change, cx: &mut Context<Self>) {
        if !self.busy {
            self.menu = None;
            self.request(self.load.root.clone(), Some(c), cx)
        }
    }
    fn request(&mut self, path: PathBuf, change: Option<Change>, cx: &mut Context<Self>) {
        let token = self.load.begin(path.clone());
        self.busy = true;
        self.status.clear();
        cx.notify();
        let data = self.data.clone();
        let home = self.home.clone();
        let previous = self.snap.clone();
        let saving = change.is_some();
        let refreshing = !saving && self.sheet == Sheet::Add;
        let switched = !saving && self.scanned.is_some() && previous.is_none();
        let rescan = !saving && previous.is_some();
        let l = self.locale;
        let feedback = match &change {
            Some(Change::Enable(true)) => l.text("已开启跨 Agent 记忆共享。", "Sharing enabled."),
            Some(Change::Enable(false)) => l.text(
                "已关闭共享，各 Agent 仅读取各自原厂记忆。",
                "Sharing disabled.",
            ),
            Some(Change::Delete(_)) => l.text("已删除该条个人记忆。", "Personal memory deleted."),
            Some(Change::Add(..)) => l.text("已保存至「手动添加」。", "Saved to Manual."),
            Some(Change::Mode(_, Mode::Off)) => l.text(
                "已设为不共享；原厂仍照常读取，不删原文件。",
                "Private. Original files unchanged.",
            ),
            Some(Change::Mode(_, Mode::Catalog)) => l.text(
                "已设为按需查阅，仅提供目录供按需读取。",
                "On demand. Only the catalog is sent.",
            ),
            _ => l.text("已保存", "Saved"),
        }
        .to_owned();
        let mode_change = if let Some(Change::Mode(id, m)) = &change {
            Some((id.clone(), *m))
        } else {
            None
        };
        let toggled = matches!(change, Some(Change::Enable(_)));
        let deleting = matches!(change, Some(Change::Delete(_)));
        let old_top = self.list.logical_scroll_top();
        let keep_scroll = matches!(change, Some(Change::Mode(..) | Change::Enable(_)));
        let task = cx.background_executor().spawn(async move {
            if let Some(c) = change {
                let mut s = previous.ok_or("missing".to_string())?;
                let adding = matches!(c, Change::Add(..));
                let prior = adding.then(|| s.clone());
                Arc::make_mut(&mut s).change(c).map_err(|e| e.to_string())?;
                let new_id = prior.and_then(|prior| {
                    s.items
                        .iter()
                        .zip(prior.items.iter().map(Some).chain([None]))
                        .find(|(a, b)| b.is_none_or(|b| a.id != b.id))
                        .map(|(a, _)| a.id.clone())
                });
                Ok((s, new_id))
            } else {
                let home = home.ok_or("missing".to_string())?;
                Snapshot::load(&data, &home, &path)
                    .map(|s| (Arc::new(s), None))
                    .map_err(|_| "scan".to_string())
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |p, cx| {
                if !p.load.accepts(&token) {
                    return;
                }
                p.busy = false;
                let l = p.locale;
                let failed = result.is_err();
                p.stale = p.sheet == Sheet::Add && result.as_ref().is_err_and(|e| {
                    !matches!(e.as_str(), "count" | "chars" | "invalid")
                });
                let mut message = feedback;
                let over_budget: String;
                p.status = match result {
                    Ok((s, first)) => {
                        if toggled {
                            p.switch_changed = Some(std::time::Instant::now())
                        }
                        if !saving {
                            p.scanned = Some(std::time::Instant::now());
                            let name = p
                                .projects
                                .iter()
                                .find(|(_, path)| path == &p.load.root)
                                .map_or("", |(n, _)| n.as_str());
                            message = if switched {
                                format!(
                                    "{}「{name}」{}",
                                    l.text("已切换至", "Switched to "),
                                    l.text("，项目记忆完全隔离。", ".")
                                )
                            } else {
                                format!(
                                    "{}「{name}」{}",
                                    l.text("已重新扫描", "Rescanned "),
                                    l.text("的项目记忆。", ".")
                                )
                            };
                        }
                        if let Some((id, m)) = &mode_change {
                            if !s.enabled {
                                message = format!(
                                    "{}「{}」{}",
                                    l.text("已更新为", "Updated to "),
                                    mode_name(*m, l),
                                    l.text("（开启总共享后生效）。", " (effective when enabled).")
                                )
                            } else if *m == Mode::Opening
                                && let Some(i) = s.items.iter().find(|i| i.id == *id)
                            {
                                message = format!(
                                    "{}（{} {}）",
                                    l.text("已设为开场带入", "Included at start"),
                                    i.chars(),
                                    l.text("字", "characters")
                                )
                            }
                        }
                        p.snap = Some(s);
                        if let Some(id) = first {
                            p.filter = Filter {
                                source: p.filter.source.map(|_| "manual"),
                                ..Default::default()
                            };
                            p.page_scroll.set_offset(Point::default());
                            p.search = None;
                            p.search_failed = false;
                            p.body_hits.clear();
                            p.inputs[0].update(cx, |e, cx| e.clear_sensitive(cx));
                            p.rebuild(Some(&id));
                        } else if !keep_scroll {
                            p.search_bodies(cx);
                        } else if let Some(mode) = p.filter.mode {
                            // Mode changes never reorder the snapshot. Remove only the
                            // changed row if it no longer belongs to this filter.
                            let items = &p.snap.as_ref().unwrap().items;
                            if let Some(pos) = p.rows.iter().position(|&n| items[n].mode != mode) {
                                p.rows.remove(pos);
                                p.list.splice(pos..pos + 1, 0);
                            }
                        }
                        if (deleting || rescan) && p.rows.len() > 7 {
                            p.list.scroll_to(old_top);
                        }
                        if !refreshing
                            && (!keep_scroll || p.sheet != Sheet::List || p.full_text.is_none())
                        {
                            p.dismiss(cx);
                        }
                        if refreshing {
                            l.text(
                                "已重新扫描，草稿已保留，请再次保存。",
                                "Rescanned. Draft retained. Save again.",
                            )
                        } else if saving {
                            l.text("已保存", "Saved")
                        } else {
                            l.text("上次扫描：刚刚", "Last scan just now")
                        }
                    }
                    Err(e) => match e.as_str() {
                        "count" | "chars" if p.sheet == Sheet::Add => l.text(
                            "超出开场带入总预算，请取消勾选开场带入后以按需查阅保存。",
                            "Over budget. Uncheck inclusion at start to save on demand.",
                        ),
                        "stale" if p.sheet == Sheet::Add => l.text(
                            "项目记忆已更新，草稿已保留。请重新扫描后保存。",
                            "Project changed. Draft retained. Rescan before saving.",
                        ),
                        "count" => l.text(
                            "开场带入已达 5 条上限，该条保持原状态。",
                            "Five entries already selected. No change made.",
                        ),
                        "chars" if l == InterfaceLocale::Chinese && mode_change.is_some() => {
                            let total = p.snap.as_ref().and_then(|s| {
                                let id = &mode_change.as_ref()?.0;
                                let item = s.items.iter().find(|i| &i.id == id)?;
                                Some((s.budget().1 + item.chars(), mode_name(item.mode, l)))
                            });
                            over_budget = match total {
                                Some((chars, old)) => format!(
                                    "超出开场带入 800 字总预算（加上本条将达 {chars} 字），该条仍为「{old}」。"
                                ),
                                None => "超出开场带入 800 字总预算，该条保持原状态。".into(),
                            };
                            &over_budget
                        }
                        "chars" => l.text(
                            "超出开场带入 800 字总预算，该条保持原状态。",
                            "Over 800 characters. No change made.",
                        ),
                        "invalid" => l.text(
                            "请填写标题和 200 字以内的短内容。",
                            "Enter a title and up to 200 characters.",
                        ),
                        "scan" => {
                            if !refreshing {
                                p.snap = None;
                            } else {
                                p.stale = true;
                            }
                            l.text(
                                "无法读取项目，请重新扫描。",
                                "Unable to load this project. Rescan to retry.",
                            )
                        }
                        _ => l.text(
                            "保存失败，已保留原状态。请重新扫描。",
                            "Save failed. Previous state retained. Please rescan.",
                        ),
                    },
                }
                .into();
                if !p.modal() && (failed || saving || switched || rescan) {
                    p.feedback(if failed { p.status.clone() } else { message }, failed, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        active: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let c = self.skin.palette.workspace;
        self.action(id, label, cx, f)
            .px(px(9.))
            .py(px(6.))
            .rounded(px(7.))
            .text_size(px(12.))
            .text_color(rgba(if active { c.accent } else { c.text }))
            .bg(rgba(if active { c.accent_soft } else { c.panel_muted }))
            .hover(move |s| s.bg(rgba(c.accent_soft)))
            .focus(move |s| s.bg(rgba(c.accent_soft)))
    }
    fn action(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let id = id.into();
        let action = f;

        div()
            .debug_selector(|| id.to_string())
            .id(id)
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .child(label.into())
            .on_click(cx.listener(move |p, _, w, cx| {
                action(p, w, cx);
                cx.notify()
            }))
    }
    fn link(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        active: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let c = self.skin.palette.workspace;
        self.action(id, label, cx, action)
            .text_size(px(12.))
            .text_color(rgba(if active { c.accent } else { c.muted }))
            .hover(move |s| s.text_color(rgba(c.accent)))
            .focus(move |s| s.text_color(rgba(c.accent)).underline())
    }
    fn card(&self) -> Div {
        let c = self.skin.palette.workspace;
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(9.))
            .p(px(13.))
            .border_1()
            .border_color(rgba(c.line))
            .rounded(px(10.))
            .bg(rgba(c.panel))
    }
    fn row() -> Div {
        div().flex().flex_wrap().items_center().gap(px(6.))
    }
    fn secondary(&self, t: impl Into<SharedString>) -> Div {
        div()
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(rgba(self.skin.palette.workspace.muted))
            .child(t.into())
    }
    fn expand(&mut self, id: String, preview: bool, cx: &mut Context<Self>) {
        self.full_text = None;
        if self.expanded.as_ref() == Some(&id) {
            self.expanded = None;
            return;
        }
        self.expanded = Some(id.clone());
        let Some(s) = self.snap.clone() else { return };
        let data = self.data.clone();
        let home = self.home.clone();
        let path = self.load.root.clone();
        let serial = self.load.serial;
        let target = preview.then_some(self.target);
        let key = id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { s.read_current(&data, &home?, &path, &key, target) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |p, cx| {
                if p.load.serial == serial
                    && p.expanded.as_ref() == Some(&id)
                    && target == (p.sheet == Sheet::Preview).then_some(p.target)
                {
                    p.full_text = Some(result.unwrap_or_else(|| {
                        p.locale
                            .text(
                                "来源或权限已变化，请重新扫描。",
                                "Source or permission changed. Rescan to retry.",
                            )
                            .to_owned()
                    }));
                    cx.notify();
                }
            });
        })
        .detach();
    }
    fn matching_rows(&self) -> Vec<usize> {
        let Some(s) = &self.snap else {
            return Vec::new();
        };
        s.items
            .iter()
            .enumerate()
            .filter_map(|(index, i)| {
                self.filter
                    .matches(
                        i.source,
                        i.mode,
                        &i.title,
                        &i.summary,
                        self.body_hits.contains(&i.id),
                    )
                    .then_some(index)
            })
            .collect()
    }
    fn rebuild(&mut self, first: Option<&str>) {
        self.rows = self.matching_rows();
        if let (Some(id), Some(s)) = (first, &self.snap)
            && let Some(pos) = self.rows.iter().position(|&n| s.items[n].id == id)
        {
            self.rows[..=pos].rotate_right(1);
        }
        self.list.reset(self.rows.len());
    }
    fn summary(item: &Item) -> String {
        if item.source == "manual" && item.summary.chars().count() > 56 {
            format!("{}…", item.summary.chars().take(56).collect::<String>())
        } else {
            item.summary.clone()
        }
    }
    fn scope(&self, item: &Item) -> &'static str {
        let l = self.locale;
        match item.source {
            "manual" => l.text("仅存码头，不写 Git", "Local only, outside Git"),
            _ if item.worktree => l.text("分支工作区", "Linked worktree"),
            "claude-code" => l.text("主目录", "Main directory"),
            _ => l.text("单项目确认", "Single project"),
        }
    }
    fn item(&self, item: &Item, compact: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let l = self.locale;
        let c = self.skin.palette.workspace;
        let enabled = self.snap.as_ref().is_some_and(|s| s.enabled);
        let green = if enabled {
            self.skin.tokens().success
        } else {
            c.muted
        };
        let id = item.id.clone();
        let open = self.expanded.as_ref() == Some(&id) && self.sheet == Sheet::List;
        let mode = item.mode;
        let scope = self.scope(item);
        let meta = Self::row()
            .child(Self::dot(item.source))
            .child(self.secondary(format!("{}  ·  {scope}", source_name(item.source, l))))
            .when(mode == Mode::Opening, |v| {
                v.child(
                    self.secondary(format!(
                        "·  {} · {} {}",
                        mode_name(mode, l),
                        item.chars(),
                        l.text("字", "characters")
                    ))
                    .text_color(rgba(green)),
                )
            });
        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .min_w_0()
                            .when(!open, |v| v.truncate())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(item.title.clone()),
                    )
                    .child(self.secondary(if open { "⌄" } else { "›" })),
            );
        text = text.child(self.secondary(Self::summary(item)).truncate());
        let mut head = div()
            .id(SharedString::from(format!("head-{id}")))
            .flex()
            .items_start()
            .gap(px(12.))
            .when(compact, |v| v.flex_col().gap(px(10.)))
            .child(text.when(compact, |v| v.flex_none().w_full()).child(meta));
        let mut row = div()
            .id(SharedString::from(format!("memory-{id}")))
            .debug_selector(|| "memory-row".into())
            .w_full()
            .flex()
            .flex_col()
            .relative()
            .px(px(16.))
            .pt(px(15.))
            .pb(px(14.))
            // While freely scrolling, a clipped row's padding should not draw a
            // second rule against the footer before any content is visible.
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        if bounds.top() + px(15.) < window.content_mask().bounds.bottom() {
                            window.paint_quad(fill(bounds, rgba(c.line)));
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(1.)),
            );
        {
            let key = id.clone();
            head = head
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .hover(move |v| v.bg(rgba(c.panel_muted)))
                .on_click(cx.listener(move |p, e: &ClickEvent, _, cx| {
                    if e.standard_click() && p.menu.is_none() {
                        p.expand(key.clone(), false, cx);
                        cx.notify();
                    }
                }));
            let color = if mode == Mode::Opening {
                green
            } else {
                c.muted
            };
            let key = id.clone();
            let anchor = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
            let bounds = anchor.clone();
            head = head.child(
                div()
                    .id(SharedString::from(format!("mode-{id}")))
                    .debug_selector(|| "memory-mode".into())
                    .relative()
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .flex_none()
                    .w(px(116.))
                    .h(px(30.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(if mode == Mode::Opening && enabled {
                        green
                    } else {
                        c.line
                    }))
                    .bg(if mode == Mode::Opening && enabled {
                        rgba((green & 0xffffff00) | 0x14)
                    } else {
                        rgba(c.panel_muted)
                    })
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .text_size(px(12.))
                    .text_color(rgba(if mode == Mode::Catalog { c.text } else { color }))
                    .hover(move |s| s.border_color(rgba(c.accent)))
                    .focus(move |s| s.border_color(rgba(c.accent)))
                    .child(div().size(px(6.)).rounded_full().bg(rgba(color)))
                    .child(div().flex_1().child(mode_name(mode, l)))
                    .child("⌄")
                    .child(
                        canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    )
                    .on_click(cx.listener(move |p, _, w, cx| {
                        cx.stop_propagation();
                        if !p.busy {
                            p.menu = Some((key.clone(), anchor.get()));
                            w.focus(&p.menu_focus);
                            cx.notify();
                        }
                    })),
            );
        }
        row = row.child(head);
        if open {
            let manual = item.source == "manual";
            let key = id.clone();
            let action = self
                .link(
                    if manual {
                        "delete-note"
                    } else {
                        "locate-source"
                    },
                    if manual {
                        l.text("删除", "Delete")
                    } else {
                        l.text("在文件管理器中定位原文件", "Reveal source file")
                    },
                    true,
                    cx,
                    move |p, _, cx| {
                        cx.stop_propagation();
                        if p.busy {
                            return;
                        }
                        if manual {
                            p.save(Change::Delete(key.clone()), cx)
                        } else {
                            p.locate(key.clone(), cx)
                        }
                    },
                )
                .when(manual, |v| v.text_color(rgba(self.skin.tokens().danger)));
            let detail = div()
                .mt(px(10.))
                .p(px(12.))
                .rounded_r(px(7.))
                .border_l_2()
                .border_color(rgba(c.line_strong))
                .bg(rgba(c.panel_muted))
                .child(
                    self.full_text
                        .clone()
                        .unwrap_or_else(|| l.text("读取中…", "Reading…").into()),
                )
                .child(
                    Self::row()
                        .mt(px(10.))
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(rgba(c.line))
                        .child(self.secondary(format!(
                            "{}{} · {}{}{}",
                            l.text("上次扫描：", "Last scan: "),
                            self.scan_time(),
                            l.text("来源：", "Source: "),
                            source_name(item.source, l),
                            if manual {
                                l.text("（仅存码头本地）", " (local only)")
                            } else {
                                l.text("（只读）", " (read-only)")
                            }
                        )))
                        .child(div().flex_1())
                        .child(action),
                );
            return if super::reduced_motion() {
                row.child(detail)
            } else {
                row.child(
                    detail.with_animation(
                        SharedString::from(format!("expand-{id}")),
                        Animation::new(std::time::Duration::from_millis(160))
                            .with_easing(super::surface_easing),
                        |v, t| v.opacity(t).top(px(3. * (t - 1.))),
                    ),
                )
            };
        }
        row
    }

    fn mode_menu(
        &self,
        id: &str,
        anchor: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = self.skin.palette.workspace;
        let l = self.locale;
        let size = window.viewport_size();
        let last_two = self
            .snap
            .as_ref()
            .is_some_and(|s| self.rows.iter().rev().take(2).any(|&n| s.items[n].id == id));
        let paused = self.snap.as_ref().is_some_and(|s| !s.enabled);
        let height = px(if paused { 228. } else { 171. });
        let above = anchor.bottom() + height + px(20.) > size.height
            || (last_two && anchor.top() > height + px(24.));
        let mut menu = div()
            .id("mode-options")
            .debug_selector(|| "memory-menu".into())
            .occlude()
            .w(px(268.).min(size.width - px(16.)))
            .max_h(size.height - px(16.))
            .overflow_y_scroll()
            .p(px(5.))
            .rounded(px(10.))
            .bg(rgba(c.panel))
            .border_1()
            .border_color(rgba(c.line))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let current = self
            .snap
            .as_ref()
            .and_then(|s| s.items.iter().find(|i| i.id == id))
            .map(|i| i.mode);
        for m in MODES {
            let desc = match m {
                Mode::Opening => l.text(
                    "新会话直接附带短摘要（受总预算限制）",
                    "Include a short summary within budget",
                ),
                Mode::Catalog => l.text(
                    "仅提供目录，AI 需要时读取全文",
                    "List the title and read on demand",
                ),
                Mode::Off => l.text(
                    "原厂照常读取，不删原文件",
                    "Keep native access and files unchanged",
                ),
            };
            let key = id.to_owned();
            menu = menu.child(
                div()
                    .id(SharedString::from(format!("set-{m:?}")))
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(8.))
                    .when(current == Some(m), |v| v.bg(rgba(c.panel_muted)))
                    .when(m == Mode::Off, |v| {
                        v.debug_selector(|| "memory-private".into())
                    })
                    .hover(move |v| v.bg(rgba(c.panel_muted)))
                    .focus(move |v| v.bg(rgba(c.accent_soft)))
                    .child(
                        div()
                            .text_color(rgba(if current == Some(m) { c.accent } else { c.text }))
                            .child(format!(
                                "{} {}",
                                mode_name(m, l),
                                if current == Some(m) { "✓" } else { "" }
                            )),
                    )
                    .child(self.secondary(desc))
                    .on_click(cx.listener(move |p, _, _, cx| {
                        cx.stop_propagation();
                        if current == Some(m) {
                            p.dismiss(cx);
                        } else {
                            p.save(Change::Mode(key.clone(), m), cx);
                        }
                    })),
            );
        }
        if paused {
            menu = menu.child(
                self.secondary(l.text(
                    "总共享当前已关闭，修改会保存并在重新开启后生效。",
                    "Changes will apply when sharing resumes.",
                ))
                .border_t_1()
                .border_color(rgba(c.line))
                .p(px(8.)),
            );
        }
        self.popup(menu, anchor, above, size, cx)
    }
    fn project_menu(
        &self,
        anchor: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = self.skin.palette.workspace;
        let size = window.viewport_size();
        let mut menu = div()
            .id("project-options")
            .debug_selector(|| "project-menu".into())
            .occlude()
            .w(px(340.).min(size.width - px(16.)))
            .max_h(px(300.).min(size.height - anchor.bottom() - px(12.)))
            .overflow_y_scroll()
            .rounded(px(10.))
            .border_1()
            .border_color(rgba(c.line))
            .bg(rgba(c.panel))
            .p(px(5.))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for (n, (name, path)) in self.projects.iter().enumerate() {
            let path = path.clone();
            let current = path == self.load.root;
            menu = menu.child(
                div()
                    .id(("memory-project", n))
                    .debug_selector(|| format!("project-{n}"))
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(7.))
                    .hover(move |v| v.bg(rgba(c.panel_muted)))
                    .focus(move |v| v.bg(rgba(c.accent_soft)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(div().min_w_0().flex_1().truncate().child(name.clone()))
                            .when(current, |v| {
                                v.child(div().text_color(rgba(c.accent)).child("✓"))
                            }),
                    )
                    .child(
                        self.secondary(path.display().to_string())
                            .text_size(px(11.)),
                    )
                    .on_click(cx.listener(move |p, _, _, cx| {
                        cx.stop_propagation();
                        p.switching = None;
                        if path != p.load.root {
                            p.scan(path.clone(), cx)
                        } else {
                            cx.notify()
                        }
                    })),
            );
        }
        self.popup(menu, anchor, false, size, cx)
    }
    fn popup(
        &self,
        menu: Stateful<Div>,
        anchor: Bounds<Pixels>,
        above: bool,
        size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let align_left = self.menu.is_some() && size.width <= px(840.);
        let menu = menu.track_focus(&self.menu_focus);
        let menu = if super::reduced_motion() {
            menu.into_any_element()
        } else {
            menu.with_animation(
                "memory-pop",
                Animation::new(std::time::Duration::from_millis(140))
                    .with_easing(super::surface_easing),
                move |v, t| {
                    v.opacity(t)
                        .top(px((1. - t) * if above { 4. } else { -4. }))
                },
            )
            .into_any_element()
        };
        let layer = div()
            .id("memory-menu-layer")
            .occlude()
            .w(size.width)
            .h(size.height)
            .on_key_down(cx.listener(|p, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    p.dismiss(cx);
                    cx.stop_propagation()
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, _, _, cx| {
                    p.dismiss(cx);
                    cx.stop_propagation()
                }),
            )
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(
                anchored()
                    .anchor(match (align_left, above) {
                        (true, true) => Corner::BottomLeft,
                        (true, false) => Corner::TopLeft,
                        (false, true) => Corner::BottomRight,
                        (false, false) => Corner::TopRight,
                    })
                    .position(point(
                        if align_left {
                            anchor.left()
                        } else {
                            anchor.right()
                        },
                        if above {
                            anchor.top() - px(6.)
                        } else {
                            anchor.bottom() + px(6.)
                        },
                    ))
                    .snap_to_window_with_margin(px(8.))
                    .child(menu),
            );
        deferred(anchored().position(point(px(0.), px(0.))).child(layer))
            .with_priority(110)
            .into_any_element()
    }
    fn preview(&self, s: &Snapshot, narrow: bool, cx: &mut Context<Self>) -> Div {
        let l = self.locale;
        let c = self.skin.palette.workspace;
        let plan = self.preview.get_or_init(|| {
            let plan = s.plan(self.target);
            self.excluded.reset(plan.excluded.len());
            Preview {
                opening: plan.opening.into_iter().cloned().collect(),
                catalog: plan.catalog.into_iter().cloned().collect(),
                excluded: plan
                    .excluded
                    .into_iter()
                    .map(|(i, why)| (i.title.clone(), why))
                    .collect(),
            }
        });
        let mut tabs = Self::row()
            .gap(px(3.))
            .bg(rgba(c.panel_muted))
            .rounded(px(9.))
            .p(px(3.));
        for (index, &t) in SOURCES[..4].iter().enumerate() {
            let active = self.target == t;
            tabs = tabs.child(
                self.action(format!("target-{t}"), "", cx, move |p, _, _| {
                    p.preview.take();
                    p.target = t;
                    p.expanded = None;
                    p.full_text = None;
                })
                .track_focus(&self.sheet_controls[index + 1])
                .flex()
                .flex_1()
                .min_w(px(99.))
                .when(narrow, |v| v.flex_basis(relative(0.47)))
                .gap(px(5.))
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .py(px(6.))
                .text_size(px(12.))
                .border_1()
                .border_color(rgba(0))
                .focus(move |v| v.border_color(rgba(c.accent)))
                .hover(move |v| v.bg(rgba(c.accent_soft)))
                .when(active, |v| {
                    v.bg(rgba(c.panel))
                        .shadow_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .child(Self::dot(t))
                .child(source_name(t, l)),
            );
        }
        let heading = |label: String, n: String| {
            Self::row()
                .mt(px(19.))
                .mb(px(7.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(label)
                .child(div().flex_1())
                .child(self.secondary(n))
        };
        let empty = |label: &'static str| {
            self.secondary(label)
                .p(px(12.))
                .bg(rgba(c.panel_muted))
                .rounded(px(8.))
        };
        let group = || {
            div()
                .rounded(px(9.))
                .border_1()
                .border_color(rgba(c.line))
                .bg(rgba(c.panel_muted))
                .overflow_hidden()
        };
        let chars = plan.opening.iter().map(Item::chars).sum::<usize>();
        let mut out = div().mt(px(18.)).child(tabs).child(heading(
            format!(
                "{}（{} · {chars} / 800 {}）",
                l.text("将在开场带入", "At start"),
                l.text("短摘要", "summaries"),
                l.text("字", "characters")
            ),
            format!("{} {}", plan.opening.len(), l.text("条", "items")),
        ));
        let mut section = group();
        for (idx, i) in plan.opening.iter().enumerate() {
            section = section.child(self.preview_item(i, None, idx, cx));
        }
        out = out.child(if plan.opening.is_empty() {
            empty(if s.enabled {
                l.text(
                    "当前视角下没有需要开场带入的跨 Agent 摘要。",
                    "No cross-agent summaries.",
                )
            } else {
                l.text(
                    "总共享已关闭，本次开场不附带跨 Agent 摘要。",
                    "Sharing off. No summaries included.",
                )
            })
        } else {
            section
        });
        let count = plan.catalog.len();
        let json = serde_json::Value::Array(plan.catalog.iter().map(Item::catalog_entry).collect())
            .to_string();
        let tokens = if count == 0 {
            0
        } else {
            ((json.chars().count() as f32 * 0.72).round() as usize).max(24)
        };
        out = out.child(heading(
            format!(
                "{}（{count} {} · {} {tokens} tokens）",
                l.text("仅目录可查", "Catalog only"),
                l.text("条", "items"),
                l.text("约", "~")
            ),
            l.text("按需读取全文", "Read on demand").into(),
        ));
        let mut section = group();
        for (idx, i) in plan.catalog.iter().enumerate() {
            section = section.child(self.preview_item(i, Some(idx + 5), idx, cx));
        }
        out = out.child(if count == 0 {
            empty(if s.enabled {
                l.text("当前视角下暂无额外目录条目。", "No extra catalog items.")
            } else {
                l.text(
                    "总共享已关闭，不暴露其他 Agent 的目录。",
                    "Sharing off. No catalog exposed.",
                )
            })
        } else {
            section
        });
        if let Some(i) = plan
            .catalog
            .iter()
            .find(|i| Some(&i.id) == self.expanded.as_ref())
        {
            out = out.child(
                div()
                    .mt(px(10.))
                    .p(px(12.))
                    .rounded(px(9.))
                    .bg(rgba(c.accent_soft))
                    .child(
                        Self::row()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!(
                                        "{} · {}",
                                        l.text("按需读取全文", "Read on demand"),
                                        i.title
                                    )),
                            )
                            .child(
                                self.link(
                                    "collapse-read",
                                    l.text("收起", "Collapse"),
                                    true,
                                    cx,
                                    |p, _, _| {
                                        p.expanded = None;
                                        p.full_text = None
                                    },
                                )
                                .track_focus(&self.sheet_controls[count + 5]),
                            ),
                    )
                    .child(
                        div().mt(px(7.)).child(
                            self.full_text
                                .clone()
                                .unwrap_or_else(|| l.text("读取中…", "Reading…").into()),
                        ),
                    ),
            );
        }
        let global = s.global && self.target == "codex";
        let count = plan.excluded.len();
        let total = count + usize::from(global);
        out = out.child(heading(
            l.text("本次未带入及原因", "Excluded and why").into(),
            format!("{total} {}", l.text("项", "items")),
        ));
        let mut reasons = group();
        if count > 0 {
            reasons = reasons.child(
                list(
                    self.excluded.clone(),
                    cx.processor(move |p, n: usize, _, _| {
                        let Some((title, reason)) = p.preview.get().and_then(|v| v.excluded.get(n))
                        else {
                            return div().into_any_element();
                        };
                        let why = match *reason {
                            "native" => l.text("原厂已自带（防重复）", "Already provided natively"),
                            "disabled" => l.text("跨 Agent 记忆共享已关闭", "Sharing off"),
                            "off" => l.text("已设为不共享", "Private"),
                            "duplicate" => l.text("内容重复", "Duplicate"),
                            "budget" => l.text("超出开场预算", "Over budget"),
                            _ => l.text("目录已满，已省略", "Catalog full"),
                        };
                        Self::row()
                            .px(px(12.))
                            .py(px(6.))
                            .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                            .child(p.secondary(why))
                            .into_any_element()
                    }),
                )
                .h(px(31. * count.min(8) as f32))
                .w_full(),
            );
        }
        if global {
            reasons = reasons.child(
                Self::row()
                    .px(px(12.))
                    .py(px(6.))
                    .justify_between()
                    .child(l.text("Codex 全局记忆（1 份）", "Codex global memory"))
                    .child(
                        self.secondary(l.text("全局记忆未归属当前项目", "Outside this project")),
                    ),
            );
        }
        out.child(if total == 0 {
            empty(l.text("当前没有被排除的项目记忆。", "Nothing excluded."))
        } else {
            reasons
        })
        .child(
            self.secondary(l.text(
                "仅在新建会话时加载一次，不修改原厂文件。",
                "Loaded once for new sessions. Original files stay unchanged.",
            ))
            .mt(px(20.))
            .pt(px(14.))
            .border_t_1()
            .border_color(rgba(c.line)),
        )
    }

    fn dot(source: &str) -> Div {
        div().size(px(6.)).rounded_full().bg(rgb(match source {
            "claude-code" => 0xd97757,
            "codex" => 0x10a37f,
            "antigravity" => 0x3a63e8,
            "dsh" => 0x9567dd,
            _ => 0x6b6f78,
        }))
    }
    fn preview_item(
        &self,
        i: &Item,
        read: Option<usize>,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let l = self.locale;
        let c = self.skin.palette.workspace;
        let mut row = div()
            .flex()
            .items_start()
            .gap(px(8.))
            .p(px(12.))
            .when(index > 0, |v| v.border_t_1().border_color(rgba(c.line)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(i.title.clone()),
                    )
                    .child(self.secondary(if read.is_some() {
                        Self::summary(i)
                    } else {
                        i.summary.clone()
                    }))
                    .child(Self::row().mt(px(5.)).child(Self::dot(i.source)).child(
                        self.secondary(format!(
                            "{} · {} · {} {}",
                            source_name(i.source, l),
                            self.scope(i),
                            i.chars(),
                            l.text("字", "characters")
                        )),
                    )),
            );
        if let Some(slot) = read {
            let id = i.id.clone();
            let label = if self.expanded.as_ref() == Some(&id) {
                l.text("收起", "Collapse")
            } else {
                l.text("按需读取", "Read full text")
            };
            row = row.child(
                self.link(format!("read-{id}"), label, true, cx, move |p, _, cx| {
                    p.expand(id.clone(), true, cx)
                })
                .track_focus(&self.sheet_controls[slot]),
            );
        }
        row
    }

    fn form(&self, cx: &mut Context<Self>) -> Div {
        let l = self.locale;
        let c = self.skin.palette.workspace;
        let n = self.inputs[2].read(cx).text.encode_utf16().count();
        let label = |t: &'static str| {
            div()
                .mt(px(14.))
                .mb(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t)
        };
        let check = self
            .action("opening", "", cx, |p, _, _| p.opening = !p.opening)
            .track_focus(&self.sheet_controls[1])
            .flex()
            .items_center()
            .gap(px(8.))
            .mt(px(14.))
            .text_size(px(12.))
            .child(
                div()
                    .flex_none()
                    .size(px(15.))
                    .flex()
                    .justify_center()
                    .items_center()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgba(if self.opening {
                        c.accent
                    } else {
                        c.line_strong
                    }))
                    .when(self.opening, |v| {
                        v.bg(rgba(c.accent))
                            .text_color(rgba(self.skin.settings_ext.primary_text))
                            .font_weight(FontWeight::BOLD)
                            .child("✓")
                    }),
            )
            .child(l.text(
                "新建会话开场带入（受 5 条 / 800 字预算限制）",
                "Include at start (5 entries / 800 characters)",
            ))
            .focus(move |v| v.text_color(rgba(c.accent)).underline());
        let cancel = self
            .button(
                "cancel",
                l.text("取消", "Cancel"),
                false,
                cx,
                |p, _, cx| {
                    p.dismiss(cx);
                },
            )
            .track_focus(&self.sheet_controls[2])
            .border_1()
            .border_color(rgba(c.line_strong))
            .bg(rgba(c.panel))
            .px(px(13.));
        let save = self
            .action(
                "save",
                if self.stale {
                    l.text("重新扫描", "Rescan")
                } else {
                    l.text("保存", "Save")
                },
                cx,
                |p, _, cx| {
                    if p.busy {
                        return;
                    }
                    if p.stale {
                        p.request(p.load.root.clone(), None, cx);
                        return;
                    }
                    if p.inputs[1..].iter().any(|e| e.read(cx).composing()) {
                        return;
                    }
                    let title = p.inputs[1].read(cx).text.trim().to_owned();
                    let body = p.inputs[2].read(cx).text.trim().to_owned();
                    if title.is_empty() || body.is_empty() {
                        p.status = p
                            .locale
                            .text("请填写标题和短内容。", "Enter a title and note.")
                            .into();
                        return;
                    }
                    p.save(Change::Add(title, body, p.opening), cx)
                },
            )
            .track_focus(&self.sheet_controls[3])
            .bg(rgba(c.accent))
            .px(px(14.))
            .py(px(6.))
            .rounded(px(7.))
            .text_size(px(12.))
            .text_color(rgba(self.skin.settings_ext.primary_text))
            .hover(move |v| v.bg(rgba(c.accent)).opacity(0.9))
            .focus(move |v| v.bg(rgba(c.accent)).underline())
            .when(self.busy, |v| v.opacity(0.6));
        div()
            .child(label(l.text("标题", "Title")))
            .child(self.inputs[1].clone())
            .child(label(l.text("短内容", "Note")))
            .child(self.inputs[2].clone())
            .child(
                Self::row()
                    .mt(px(6.))
                    .justify_between()
                    .text_size(px(11.))
                    .text_color(rgba(c.muted))
                    .child(l.text("限 200 字以内", "Up to 200 characters"))
                    .child(format!("{n} / 200")),
            )
            .child(check)
            .child(
                self.secondary(l.text(
                    "仅存码头本地 · 作用于当前项目 · 不写入 Git",
                    "Stored locally for this project only · Outside Git",
                ))
                .mt(px(8.)),
            )
            .when(!self.status.is_empty(), |v| {
                v.child(
                    self.secondary(self.status.clone())
                        .mt(px(6.))
                        .text_color(rgba(self.skin.tokens().warning)),
                )
            })
            .child(
                Self::row()
                    .mt(px(18.))
                    .border_t_1()
                    .border_color(rgba(c.line))
                    .pt(px(14.))
                    .justify_end()
                    .gap(px(8.))
                    .child(cancel)
                    .child(save),
            )
    }
}
impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = self.locale;
        let c = self.skin.palette.workspace;
        if let Some(handle) = self.restore.take() {
            window.focus(&handle);
        }
        if self.sheet == Sheet::Preview {
            let count = self.snap.as_ref().map_or(0, |s| s.items.len().min(40));
            self.sheet_controls
                .resize_with(count + 6, || cx.focus_handle().tab_stop(true));
        }
        let name = self
            .projects
            .iter()
            .find(|(_, p)| p == &self.load.root)
            .map(|(s, _)| s.as_str())
            .unwrap_or("—");
        let mut out = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_size(px(13.))
            .text_color(rgba(c.text))
            .line_height(px(19.));
        let page = super::SettingsPage::Memory;
        let heading = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(210.))
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(19.))
                    .line_height(px(23.))
                    .font_weight(FontWeight(680.))
                    .child(page.title(l)),
            )
            .child(self.secondary(page.subtitle(l)));
        let scope_tip: SharedString = format!(
            "{}{name}{} · {}",
            l.text("当前项目：", "Current project · "),
            if self.snap.as_ref().is_some_and(|s| s.includes_worktrees) {
                l.text("（含分支工作区）", " (includes linked worktrees)")
            } else {
                ""
            },
            l.text("仅影响此项目的新会话", "Only new sessions in this project")
        )
        .into();
        let anchor = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
        let bounds = anchor.clone();
        let projects = div()
            .id("memory-scope")
            .debug_selector(|| "projects".into())
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .relative()
            .flex()
            .items_center()
            .min_w_0()
            .gap(px(4.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(rgba(c.muted))
            .hover(move |v| v.text_color(rgba(c.accent)))
            .focus(move |v| v.text_color(rgba(c.accent)).bg(rgba(c.accent_soft)))
            .child(div().min_w_0().truncate().child(format!(
                "{}{name}",
                l.text("当前项目：", "Current project · ")
            )))
            .child(div().flex_none().child("▾"))
            .child(
                canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .when(self.switching.is_none(), |v| {
                v.tooltip(move |_, cx| {
                    cx.new(|_| crate::workspace::CardTooltip(scope_tip.clone()))
                        .into()
                })
            })
            .on_click(cx.listener(move |p, _, w, cx| {
                p.switching = Some(anchor.get());
                w.focus(&p.menu_focus);
                cx.notify();
            }));
        out = out.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .pr(px(38.))
                .child(heading)
                .child(projects),
        );
        if let Some(anchor) = self.switching {
            out = out.child(self.project_menu(anchor, window, cx));
        }
        if self.busy && self.snap.is_none() {
            out = out.child(self.secondary(l.text("正在处理…", "Working…")))
        } else if self.snap.is_none() && !self.status.is_empty() {
            out = out.child(self.secondary(self.status.clone()))
        }
        let Some(s) = self.snap.as_deref() else {
            return out.child(self.button(
                "retry",
                l.text("重新扫描", "Rescan"),
                false,
                cx,
                |p, _, cx| p.scan(p.load.root.clone(), cx),
            ));
        };
        if self.sheet != Sheet::List {
            let adding = self.sheet == Sheet::Add;
            let size = window.viewport_size();
            let title = if adding {
                l.text("添加个人记忆", "Add personal memory")
            } else {
                l.text("预览新会话加载", "Preview new session")
            };
            let body = if adding {
                self.form(cx)
            } else {
                self.preview(s, size.width <= px(600.), cx)
            };
            let panel = div()
                .id("memory-sheet")
                .occlude()
                .bg(rgba(c.panel))
                .text_color(rgba(c.text))
                .p(px(if adding { 22. } else { 24. }))
                .when(!adding, |v| {
                    v.border_l_1()
                        .border_color(rgba(c.line))
                        .pb(px(32.))
                        .when(size.width <= px(600.), |v| {
                            v.px(px(16.)).pt(px(18.)).pb(px(26.))
                        })
                })
                .shadow_lg()
                .overflow_y_scroll()
                .when(adding, |v| {
                    v.border_1()
                        .border_color(rgba(c.line_strong))
                        .pb(px(20.))
                        .w(px(460.).min(size.width - px(32.)))
                        .max_h(size.height - px(32.))
                        .rounded(px(14.))
                })
                .when(!adding, |v| v.w(px(560.).min(size.width)).h(size.height))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Self::row()
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(17.))
                                .child(title),
                        )
                        .child(
                            self.link("memory-close", "×", false, cx, |p, _, cx| {
                                p.dismiss(cx);
                            })
                            .track_focus(&self.sheet_controls[0])
                            .text_size(px(17.))
                            .px(px(8.))
                            .py(px(3.)),
                        ),
                )
                .child(self.secondary(if adding {
                    if l == InterfaceLocale::Chinese {
                        format!("作用于「{name}」的长期个人备忘")
                    } else {
                        format!("Personal notes for {name}")
                    }
                } else if l == InterfaceLocale::Chinese {
                    format!(
                        "当前项目：{name} · 新建 {} 会话视角",
                        source_name(self.target, l)
                    )
                } else {
                    format!("{name} · New {} session", source_name(self.target, l))
                }))
                .child(body);
            let panel = if super::reduced_motion() {
                panel.into_any_element()
            } else {
                panel
                    .with_animation(
                        if adding {
                            "memory-add-in"
                        } else {
                            "memory-preview-in"
                        },
                        Animation::new(std::time::Duration::from_millis(if adding {
                            160
                        } else {
                            200
                        }))
                        .with_easing(super::surface_easing),
                        move |v, t| {
                            if adding {
                                v.opacity(t).top(px((1. - t) * 6.))
                            } else {
                                v.opacity(t).left(px((1. - t) * 24.))
                            }
                        },
                    )
                    .into_any_element()
            };
            let overlay = div()
                .id("memory-overlay")
                .occlude()
                .w(size.width)
                .h(size.height)
                .bg(rgba(0x10121657))
                .flex()
                .when(adding, |v| v.items_center().justify_center())
                .when(!adding, |v| v.justify_end())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|p, _, _, cx| {
                        p.dismiss(cx);
                        cx.stop_propagation()
                    }),
                )
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(panel);
            out = out.child(
                deferred(anchored().position(point(px(0.), px(0.))).child(overlay))
                    .with_priority(100),
            );
        }
        let enabled = s.enabled;
        let progress = self
            .switch_changed
            .map_or(1., |start| (start.elapsed().as_secs_f32() / 0.18).min(1.));
        let progress = if progress < 1. && !super::reduced_motion() {
            window.request_animation_frame();
            super::surface_easing(progress)
        } else {
            self.switch_changed = None;
            1.
        };
        let position = if enabled { progress } else { 1. - progress };
        let switch =
            super::settings_switch_position(&self.skin, "memory-sharing", enabled, position)
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .on_click(cx.listener(move |p, _, _, cx| p.save(Change::Enable(!enabled), cx)));
        let desc = if enabled {
            l.text("开启后，其他 Agent 可按需查阅本项目的记忆，无需逐条设置。重要记忆可设为开场带入。","Other agents can consult this project’s memory. Select important entries to include at start.")
        } else {
            l.text(
                "共享已关闭。各 Agent 仍可读取自己的记忆，以下设置在开启后生效。",
                "Sharing is paused. Your choices are preserved.",
            )
        };
        out = out.child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap(px(12.))
                .border_t_1()
                .border_color(rgba(c.line))
                .pt(px(16.))
                .child(switch)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(175.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(l.text("跨 Agent 记忆共享", "Cross-agent memory sharing")),
                        )
                        .child(self.secondary(desc)),
                )
                .child(
                    self.button(
                        "rescan",
                        if self.busy {
                            l.text("扫描中…", "Scanning…")
                        } else {
                            l.text("↻  重新扫描", "↻  Rescan")
                        },
                        false,
                        cx,
                        |p, _, cx| p.scan(p.load.root.clone(), cx),
                    )
                    .bg(rgba(c.panel))
                    .border_1()
                    .border_color(rgba(c.line)),
                ),
        );
        let mut counts = Self::row().gap(px(15.));
        for m in MODES {
            let n = s.items.iter().filter(|i| i.mode == m).count();
            counts = counts.child(self.link(
                format!("filter-{m:?}"),
                format!("{} {n} {}", mode_name(m, l), l.text("条", "items")),
                self.filter.mode == Some(m),
                cx,
                move |p, _, _| {
                    p.filter.toggle(m);
                    p.expanded = None;
                    p.rebuild(None);
                },
            ));
        }
        out = out.child(
            counts.child(div().flex_1()).child(
                self.link(
                    "preview",
                    l.text("预览新会话加载 ›", "Preview new session ›"),
                    true,
                    cx,
                    |p, w, _| {
                        if p.busy {
                            return;
                        }
                        p.expanded = None;
                        p.full_text = None;
                        p.switching = None;
                        p.preview.take();
                        p.target = "codex";
                        p.toast = None;
                        p.status.clear();
                        p.sheet = Sheet::Preview;
                        w.focus(&p.sheet_controls[0]);
                    },
                )
                .track_focus(&self.preview_focus),
            ),
        );
        let mut tabs = Self::row().gap(px(12.));
        for src in [
            None,
            Some("claude-code"),
            Some("codex"),
            Some("antigravity"),
            Some("dsh"),
            Some("manual"),
        ] {
            let n = s
                .items
                .iter()
                .filter(|i| src.is_none_or(|v| v == i.source))
                .count();
            let key = src.unwrap_or("all");
            let active = self.filter.source == src;
            let name = source_name(key, l);
            let tab = self.action(key, "", cx, move |p, _, _| {
                p.filter.source = src;
                p.expanded = None;
                p.rebuild(None);
            });
            let tab = if matches!(src, None | Some("manual")) {
                tab.child(format!("{name} {n}"))
            } else {
                tab.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(crate::workspace::Workspace::session_artwork(
                            key,
                            16.,
                            self.skin.settings_is_dark(),
                        ))
                        .child(n.to_string()),
                )
                .tooltip(move |_, cx| {
                    cx.new(|_| crate::workspace::CardTooltip(name.into()))
                        .into()
                })
            };
            tabs = tabs.child(
                tab.flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(rgba(c.muted))
                    .focus(move |v| v.bg(rgba(c.accent_soft)))
                    .when(!active, |v| v.hover(move |s| s.text_color(rgba(c.accent))))
                    .py(px(8.))
                    .border_b_2()
                    .border_color(rgba(if active { c.accent } else { 0 }))
                    .when(active, |v| {
                        v.text_color(rgba(c.text)).font_weight(FontWeight::SEMIBOLD)
                    }),
            );
        }
        let search_focus = self.inputs[0].read(cx).focus.clone();
        let searching = search_focus.is_focused(window);
        let tools = div()
            .flex()
            .when(window.viewport_size().width <= px(1050.), |v| {
                v.w_full()
                    .justify_between()
                    .border_t_1()
                    .border_color(rgba(c.line))
                    .pt(px(8.))
            })
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .id("memory-search")
                    .debug_selector(|| "memory-search".into())
                    .w(px(if window.viewport_size().width < px(1050.) {
                        240.
                    } else {
                        142.
                    }))
                    .when(window.viewport_size().width <= px(840.), |v| {
                        v.flex_1().min_w(px(90.))
                    })
                    .flex()
                    .items_center()
                    .h(px(30.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(if searching { c.accent } else { 0 }))
                    .bg(rgba(c.panel_muted))
                    .px(px(7.))
                    .gap(px(5.))
                    .cursor(CursorStyle::IBeam)
                    .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                        w.focus(&search_focus);
                        cx.stop_propagation();
                    })
                    .child(super::icon(
                        "search",
                        13.,
                        (if searching { c.accent } else { c.muted }) >> 8,
                    ))
                    .child(div().flex_1().min_w_0().child(self.inputs[0].clone())),
            )
            .child(
                self.link(
                    "add",
                    l.text("+ 添加个人记忆", "+ Add personal memory"),
                    true,
                    cx,
                    |p, w, cx| {
                        p.switching = None;
                        if p.busy {
                            return;
                        }
                        p.toast = None;
                        p.stale = false;
                        p.sheet = Sheet::Add;
                        p.opening = true;
                        p.status.clear();
                        for field in &p.inputs[1..] {
                            field.update(cx, |e, cx| e.clear_sensitive(cx));
                        }
                        w.focus(&p.inputs[1].read(cx).focus);
                    },
                )
                .track_focus(&self.add_focus),
            );
        let (n, chars) = s.budget();
        let mut panel = self
            .card()
            .p_0()
            .gap_0()
            .overflow_hidden()
            .child(
                Self::row()
                    .justify_between()
                    .px(px(16.))
                    .py(px(6.))
                    .child(tabs)
                    .child(tools),
            )
            .child(
                self.secondary(format!(
                    "{} · {n} / 5 {} · {chars} / 800 {}",
                    l.text("开场带入预算", "Opening budget"),
                    l.text("条", "items"),
                    l.text("字", "characters")
                ))
                .when(n >= 5 || chars >= 700, |v| {
                    v.text_color(rgba(self.skin.tokens().warning))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .bg(rgba(c.panel_muted))
                .border_t_1()
                .border_color(rgba(c.line))
                .py(px(6.))
                .px(px(16.)),
            );
        if s.global && self.filter.source == Some("codex") {
            panel = panel.child(
                Self::row()
                    .px(px(16.))
                    .py(px(9.))
                    .child(self.secondary(format!(
                        "{} {} {}",
                        l.text("当前项目", "Current project"),
                        s.items.iter().filter(|i| i.source == "codex").count(),
                        l.text(
                            "条 · 另有 1 份全局记忆未归属当前项目（默认不共享）",
                            "items · One global file excluded"
                        )
                    )))
                    .child(div().flex_1())
                    .child(self.button(
                        "reason",
                        if self.reason {
                            l.text("收起原因", "Hide reason")
                        } else {
                            l.text("查看原因", "Why?")
                        },
                        false,
                        cx,
                        |p, _, _| p.reason = !p.reason,
                    )),
            );
            if self.reason {
                panel=panel.child(div().mx(px(16.)).mb(px(10.)).p(px(12.)).bg(rgba(c.panel_muted)).border_l_2().border_color(rgba(c.line_strong))
                    .child(l.text("为何不自动共享全局记忆？","Why is global memory excluded?"))
                    .child(self.secondary(l.text("这份记忆记录在 Codex 全局目录中，未绑定具体项目路径。为避免跨项目串台，码头默认只纳入明确归属当前项目的条目；该全局文件保留原位只读，Codex 自身仍照常读取。","Only project-bound entries are shared. The global file stays in place for Codex to read."))));
            }
        }
        let compact = window.viewport_size().width <= px(840.);
        if (1..=7).contains(&self.rows.len()) {
            for &n in &self.rows {
                panel = panel.child(self.item(&s.items[n], compact, cx));
            }
        } else if !self.rows.is_empty() {
            // Fit whole collapsed rows between the actual toolbar and footer.
            // Only change the viewport, never the user's fractional scroll offset.
            let measured = self.list_height.clone();
            let height = if measured.get() > px(0.) {
                measured.get()
            } else {
                window.viewport_size().height / 2.
            };
            let page = self.page_scroll.clone();
            let list_state = self.list.clone();
            let expanded = self
                .expanded
                .as_ref()
                .and_then(|id| self.rows.iter().position(|&index| &s.items[index].id == id));
            panel = panel.on_children_prepainted(move |children, window, _| {
                let [.., viewport, footer] = children.as_slice() else {
                    return;
                };
                let first = list_state.logical_scroll_top().item_ix;
                // At most one row is expanded. Its detail must not resize the list.
                let Some(row) = (first..first + 2)
                    .filter(|&n| Some(n) != expanded)
                    .find_map(|n| list_state.bounds_for_item(n))
                    .map(|b| b.size.height)
                else {
                    return;
                };
                let page_bottom = page.bounds().bottom();
                let bottom = if page_bottom > px(0.) {
                    page_bottom
                } else {
                    window.viewport_size().height
                };
                let start = viewport.top() - page.offset().y;
                let room = bottom - start - footer.size.height - px(1.);
                let next = row * (room / row).floor().max(2.);
                if measured.replace(next) != next {
                    window.request_animation_frame();
                }
            });
            // The outer settings page should only scroll when the inner list
            // could not consume this wheel event.
            let state = self.list.clone();
            let top = state.logical_scroll_top();
            panel = panel.child(
                div()
                    .on_scroll_wheel(move |_, _, cx| {
                        let now = state.logical_scroll_top();
                        if top.item_ix != now.item_ix || top.offset_in_item != now.offset_in_item {
                            cx.stop_propagation()
                        }
                    })
                    .child(
                        list(
                            self.list.clone(),
                            cx.processor(move |p, n: usize, _, cx| {
                                p.item(&p.snap.as_ref().unwrap().items[p.rows[n]], compact, cx)
                                    .into_any_element()
                            }),
                        )
                        .w_full()
                        .h(height),
                    ),
            );
        } else {
            let plain = self.filter.query.is_empty() && self.filter.mode.is_none();
            let (title, note) = match self.filter.source {
                _ if self.search.is_some() => (l.text("正在搜索全文…", "Searching full text…"), ""),
                _ if self.search_failed => (
                    l.text("全文搜索失败", "Search failed"),
                    l.text("请重新扫描后再试。", "Rescan and try again."),
                ),
                Some("dsh") if plain => (
                    l.text(
                        "暂不支持自动生成长期记忆",
                        "DSH history is not imported as memory.",
                    ),
                    if enabled {
                        l.text(
                            "新建 DSH 会话仍可使用其他 Agent 的共享记忆。",
                            "New DSH sessions can use shared memory.",
                        )
                    } else {
                        l.text("本项目共享已暂停。", "Sharing paused.")
                    },
                ),
                Some("antigravity") if plain => (
                    l.text(
                        "当前项目未检测到知识条目（不混入历史聊天记录）",
                        "No project knowledge found.",
                    ),
                    l.text(
                        "仅收录已确认属于本项目的长期知识，不会将历史对话混入此列表。",
                        "Only verified project knowledge is included, never chat history.",
                    ),
                ),
                _ => (
                    l.text("没有匹配的记忆条目", "No matches"),
                    l.text(
                        "可清除搜索词、切换来源，或再次点击选中的状态取消筛选。",
                        "Clear search, switch sources or click the status again.",
                    ),
                ),
            };
            panel = panel.child(
                div()
                    .debug_selector(|| "memory-empty".into())
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .min_h(px(185.))
                    .gap(px(7.))
                    .px(px(20.))
                    .child(
                        div()
                            .rounded_full()
                            .size(px(30.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_1()
                            .border_color(rgba(c.line))
                            .child(super::icon("search", 13., c.muted >> 8)),
                    )
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(self.secondary(note)),
            )
        }
        panel = panel.child(
            Self::row()
                .px(px(16.))
                .py(px(8.))
                .bg(rgba(c.panel_muted))
                .border_t_1()
                .border_color(rgba(c.line))
                .child(self.secondary(format!(
                    "{name} · {} {} {}",
                    l.text("共", "Total"),
                    s.items.len(),
                    l.text("条项目记忆", "project memories")
                )))
                .child(div().flex_1())
                .child(self.secondary(if self.busy {
                    l.text("扫描中…", "Scanning…").into()
                } else if self.search_failed {
                    l.text("全文搜索失败，请重新扫描。", "Search failed. Rescan.")
                        .into()
                } else if self.search.is_some() {
                    l.text("正在搜索全文…", "Searching…").into()
                } else {
                    format!(
                        "{}{}",
                        l.text("上次扫描：", "Last scan: "),
                        self.scan_time()
                    )
                })),
        );
        out = out.child(panel);
        if let Some((message, warn)) = &self.toast {
            let size = window.viewport_size();
            let notice = div()
                .max_w(size.width - px(32.))
                .px(px(16.))
                .py(px(9.))
                .rounded(px(18.))
                .shadow_lg()
                .bg(rgba(if *warn {
                    self.skin.tokens().warning
                } else {
                    c.text
                }))
                .text_color(rgba(c.panel))
                .child(message.clone());
            out = out.child(
                deferred(
                    anchored()
                        .anchor(Corner::BottomLeft)
                        .position(point(px(0.), size.height - px(24.)))
                        .child(div().w(size.width).flex().justify_center().child(notice)),
                )
                .with_priority(90),
            );
        }
        if let Some((id, anchor)) = &self.menu {
            out = out.child(self.mode_menu(id, *anchor, window, cx))
        }
        out
    }
}
