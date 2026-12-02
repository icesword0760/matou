#![cfg(any(target_os = "macos", target_os = "windows"))]

use std::{
    collections::HashSet,
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use gpui::WindowAppearance;
use matou_native_core::{
    sessions::InterfaceLocale,
    skin_pack::{
        InstallConflictPolicy, SkinPackErrorKind, ThemeConfig, ThemePreferenceValue,
        check_critical_skin_contrast, delete_skin_pack, install_skin_pack,
        parse_and_validate_skin_pack, read_theme_config, rename_skin_pack, skins_directory,
        write_theme_config,
    },
};
use matou_native_desktop::{
    skin_engine::{
        ResolvedSkin, SidebarBackdrop, SkinFill, SkinLoadOutcome, SkinManager, SkinReloadError,
        SkinWatchEvent, SkinWatcher, resolve_custom_skin,
    },
    skin_poster::{PosterLayout, render_skin_poster_png},
    theme_tokens::AppTheme,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const ID: &str = "crimson-02";
const FIXTURE: &[u8] = include_bytes!("../fixtures/skins/crimson-02.matouskin");

struct SkinRoot(PathBuf);

impl SkinRoot {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("matou-skin-integration-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for SkinRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn with_manifest(manifest: impl FnOnce(&[u8]) -> Vec<u8>) -> Vec<u8> {
    let mut fixture = ZipArchive::new(Cursor::new(FIXTURE)).unwrap();
    let mut package = ZipWriter::new(Cursor::new(Vec::new()));
    let mut manifest = Some(manifest);
    for index in 0..fixture.len() {
        let mut entry = fixture.by_index(index).unwrap();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        if entry.name() == "skin.json" {
            bytes = manifest.take().expect("one manifest")(&bytes);
        }
        package
            .start_file(entry.name(), SimpleFileOptions::default())
            .unwrap();
        package.write_all(&bytes).unwrap();
    }
    assert!(manifest.is_none(), "fixture must have a manifest");
    package.finish().unwrap().into_inner()
}

fn wait_for_directory_change(watcher: &SkinWatcher) {
    let events = watcher.events();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match events.try_recv() {
            Ok(SkinWatchEvent::DirectoryChanged) => return,
            Err(async_channel::TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("skin watcher closed: {error}"),
        }
    }
    panic!("skin directory change was not delivered by the filesystem watcher");
}

fn load(manager: &mut SkinManager, root: &Path, system: WindowAppearance) -> SkinLoadOutcome {
    let config = read_theme_config(root).unwrap();
    let reply = manager.request(&config, system).scan(root, 2.);
    manager.apply(reply)
}

#[test]
fn renaming_active_skin_reloads_the_library_poster_and_export_together() {
    let root = SkinRoot::new();
    let root = root.0.as_path();
    install_skin_pack(root, ID, FIXTURE, InstallConflictPolicy::Reject).unwrap();
    let config = ThemeConfig {
        preference: ThemePreferenceValue::Dark,
        active_skin: Some(ID.into()),
    };
    write_theme_config(root, &config).unwrap();
    let mut manager = SkinManager::new(AppTheme::Light);
    load(&mut manager, root, WindowAppearance::Light);
    let original = manager.active().clone();
    let watcher = SkinWatcher::new(root).unwrap();

    let name = "星夜 🪐";
    manager.update_installed_skin(rename_skin_pack(root, ID, name).unwrap());
    assert_eq!(manager.installed()[0].manifest.as_ref().unwrap().name, name);
    wait_for_directory_change(&watcher);
    assert_eq!(
        load(&mut manager, root, WindowAppearance::Light),
        SkinLoadOutcome::Ready {
            changed: true,
            removed_skin: None,
        }
    );
    assert_eq!(read_theme_config(root).unwrap(), config);
    let active = manager.active();
    assert_eq!(active.id, original.id);
    assert_eq!(active.display_name, name);
    assert_eq!(active.palette, original.palette);
    let export = active.raw_validated_zip.as_deref().unwrap();
    assert_eq!(
        *export,
        fs::read(skins_directory(root).join(format!("{ID}.matouskin"))).unwrap()
    );
    assert_eq!(
        parse_and_validate_skin_pack(ID, export)
            .unwrap()
            .manifest
            .name,
        name
    );
    let layout = PosterLayout::Landscape16x9;
    assert_ne!(
        render_skin_poster_png(&original, layout).unwrap(),
        render_skin_poster_png(active, layout).unwrap(),
    );
}

#[test]
fn stretch_warning_keeps_a_real_package_installable() {
    let root = SkinRoot::new();
    let bytes = with_manifest(|original| {
        let mut manifest: serde_json::Value = serde_json::from_slice(original).unwrap();
        manifest["decorations"]["sidebar"][0]["fit"] = "fill".into();
        manifest["extensions"] = serde_json::json!({
            "layers": {"topbar_bg": [{"src": "assets/art.svg", "fit": "fill"}]}
        });
        serde_json::to_vec(&manifest).unwrap()
    });
    let preview = parse_and_validate_skin_pack(ID, &bytes).unwrap();
    assert_eq!(
        preview.audit.stretch_warnings,
        ["decorations.sidebar[0]", "extensions.layers.topbar_bg[0]",]
    );
    assert_eq!(
        install_skin_pack(&root.0, ID, &bytes, InstallConflictPolicy::Reject).unwrap(),
        ID
    );
}

#[test]
fn desktop_skins_pass_preflight_and_decode_when_supplied() {
    let Some(directory) = std::env::var_os("MATOU_SKIN_TEST_DESKTOP_DIR") else {
        return;
    };
    let directory = PathBuf::from(directory);
    for id in [
        "starry-night",
        "gintama",
        "naruto",
        "natsume",
        "unit-02-ref",
    ] {
        let bytes = fs::read(directory.join(format!("{id}.matouskin"))).unwrap();
        let pack = parse_and_validate_skin_pack(id, &bytes).unwrap();
        check_critical_skin_contrast(&pack.manifest)
            .unwrap_or_else(|error| panic!("{id}: {error}"));
        assert!(
            pack.audit.stretch_warnings.is_empty(),
            "{id}: {:?}",
            pack.audit.stretch_warnings
        );
        let skin = resolve_custom_skin(pack, 1, 2.).unwrap_or_else(|error| panic!("{id}: {error}"));
        assert_eq!(skin.id.as_deref(), Some(id));
    }
}

#[test]
fn installed_skin_survives_system_changes_and_a_bad_reload_then_deletes_cleanly() {
    let root = SkinRoot::new();
    let root = root.0.as_path();
    let path = skins_directory(root).join(format!("{ID}.matouskin"));
    let mut manager = SkinManager::new(AppTheme::Light);
    let mut config = ThemeConfig {
        preference: ThemePreferenceValue::System,
        active_skin: None,
    };
    write_theme_config(root, &config).unwrap();
    assert_eq!(
        install_skin_pack(root, ID, FIXTURE, InstallConflictPolicy::Reject).unwrap(),
        ID
    );
    let watcher = SkinWatcher::new(root).unwrap();
    wait_for_directory_change(&watcher);
    config.active_skin = Some(ID.into());
    write_theme_config(root, &config).unwrap();

    let applied = SkinLoadOutcome::Ready {
        changed: true,
        removed_skin: None,
    };
    assert_eq!(load(&mut manager, root, WindowAppearance::Light), applied);
    let selected = Arc::clone(manager.active());
    assert_eq!(selected.id.as_deref(), Some(ID));
    for system in [WindowAppearance::Dark, WindowAppearance::Light] {
        assert_eq!(
            load(&mut manager, root, system),
            SkinLoadOutcome::Ready {
                changed: false,
                removed_skin: None,
            }
        );
        assert!(Arc::ptr_eq(manager.active(), &selected));
    }

    let updated = with_manifest(|manifest| {
        let mut json: serde_json::Value = serde_json::from_slice(manifest).unwrap();
        json["zones"]["terminal"]["background"] = "#FFF6E8".into();
        serde_json::to_vec(&json).unwrap()
    });
    install_skin_pack(root, ID, &updated, InstallConflictPolicy::Overwrite).unwrap();
    wait_for_directory_change(&watcher);
    assert_eq!(load(&mut manager, root, WindowAppearance::Dark), applied);
    let good = Arc::clone(manager.active());
    let export = good.raw_validated_zip.as_ref().unwrap();
    assert!(good.revision > selected.revision);
    assert_eq!(good.palette.terminal.background, 0xfff6e8);
    assert_eq!(export.as_slice(), updated);

    fs::write(&path, with_manifest(|_| b"{\n  \"name\": }".to_vec())).unwrap();
    wait_for_directory_change(&watcher);
    assert_eq!(
        load(&mut manager, root, WindowAppearance::Dark),
        SkinLoadOutcome::Failed
    );
    assert!(Arc::ptr_eq(manager.active(), &good));
    let retained_export = manager.active().raw_validated_zip.as_ref().unwrap();
    assert!(Arc::ptr_eq(retained_export, export));
    assert_eq!(retained_export.as_slice(), updated);
    let error = manager.last_reload_error().expect("copyable diagnostic");
    assert!(
        matches!(error, SkinReloadError::Pack(error) if error.kind == SkinPackErrorKind::InvalidManifest)
    );
    assert!(
        error
            .diagnostic(InterfaceLocale::Chinese)
            .contains("skin.json:2:")
    );

    for foreground in ["#000000", "#FFFFFF00"] {
        let unreadable = with_manifest(|manifest| {
            let mut raw: serde_json::Value = serde_json::from_slice(manifest).unwrap();
            raw["zones"]["terminal"]["background"] = "#000000".into();
            raw["zones"]["terminal"]["foreground"] = foreground.into();
            serde_json::to_vec(&raw).unwrap()
        });
        fs::write(&path, unreadable).unwrap();
        wait_for_directory_change(&watcher);
        assert_eq!(
            load(&mut manager, root, WindowAppearance::Dark),
            SkinLoadOutcome::Failed
        );
        assert!(Arc::ptr_eq(manager.active(), &good));
        let entry = &manager.installed()[0];
        let error = entry.error.as_ref().unwrap();
        assert_eq!(error.kind, SkinPackErrorKind::UnreadableSurface);
        assert!(
            error
                .diagnostic(InterfaceLocale::English)
                .contains("zones.terminal.foreground 1.00:1")
        );
    }

    config.preference = ThemePreferenceValue::Dark;
    write_theme_config(root, &config).unwrap();
    delete_skin_pack(root, ID).unwrap();
    assert!(!path.exists());
    assert_eq!(
        read_theme_config(root).unwrap(),
        ThemeConfig {
            preference: ThemePreferenceValue::Dark,
            active_skin: None,
        }
    );
    wait_for_directory_change(&watcher);
    assert_eq!(load(&mut manager, root, WindowAppearance::Light), applied);
    assert_eq!(manager.active().palette, *AppTheme::Dark.palette());
    assert!(!manager.active().is_custom);
    assert!(manager.last_reload_error().is_none());
    assert!(manager.installed().is_empty());
}

fn verified_skin() -> Arc<ResolvedSkin> {
    let pack = parse_and_validate_skin_pack(ID, FIXTURE).unwrap();
    assert!(pack.audit.security_ok);
    assert_eq!(pack.audit.zone_coverage.0, pack.audit.zone_coverage.1);
    assert!(pack.audit.unknown_override_paths.is_empty());
    assert!(
        pack.audit.contrast_warnings.is_empty(),
        "{:?}",
        pack.audit.contrast_warnings
    );
    let skin = resolve_custom_skin(pack, 1, 2.).unwrap();
    assert_eq!(skin.sidebar_backdrop, SidebarBackdrop::Solid);
    assert!(
        matches!(&skin.fills.sidebar_bg, SkinFill::LinearGradient { stops, .. } if stops.len() == 3)
    );
    assert!(skin.decorations.sidebar[0].spec.fade_bottom.is_some());
    assert_eq!(skin.decorations.topbar[0].min_free_width, Some(140.));
    assert_eq!(skin.decorations.notification_drawer.len(), 2);
    let frame = &skin.notification_drawer.frame;
    assert_eq!(frame.enabled, Some(true));
    assert_eq!(frame.top_left_accent, Some(true));
    assert_eq!(frame.header_divider_notch, Some(true));
    assert_eq!(frame.footer_divider_gap, Some(true));
    let borders = [
        skin.card_states.border_normal,
        skin.card_states.border_focused,
        skin.card_states.border_unread,
        skin.card_states.border_unread_focused,
    ];
    assert_eq!(HashSet::from(borders).len(), borders.len());
    assert_eq!(skin.settings_ext.table_header_bg, 0x431e30ff);
    assert_eq!(skin.palette.terminal.background, 0xf8efe0);
    assert_eq!(skin.palette.recovery_water.tint_rgb, 0xc9372a);
    skin
}

#[cfg(target_os = "macos")]
#[test]
fn recovery_water_pixels_follow_the_installed_skin_tint_without_a_window() {
    use matou_native_desktop::{
        recovery_water::Fluid,
        recovery_water_macos::{draw_fluid, draw_fluid_with_tint},
    };

    let tint = verified_skin().palette.recovery_water.tint_rgb;
    let mut fluid = Fluid::default();
    let frame = fluid.sample(2_400., 220., 160., 1., false);
    let stock = draw_fluid(&frame).unwrap();
    let skinned = draw_fluid_with_tint(&frame, Some(tint)).unwrap();
    assert_eq!((stock.width, stock.height), (skinned.width, skinned.height));

    let red_minus_blue = |pixels: &[u8]| {
        pixels
            .chunks_exact(4)
            .map(|pixel| i64::from(pixel[0]) - i64::from(pixel[2]))
            .sum::<i64>()
    };
    assert!(red_minus_blue(&stock.premult_rgba) < 0);
    assert!(red_minus_blue(&skinned.premult_rgba) > 0);
}

#[test]
fn original_skin_renders_both_share_posters() {
    let skin = verified_skin();
    for (layout, dimensions) in [
        (PosterLayout::Landscape16x9, (1920, 1080)),
        (PosterLayout::Portrait3x4, (1200, 1600)),
    ] {
        let bytes = render_skin_poster_png(&skin, layout).unwrap();
        let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(image.dimensions(), dimensions);
        for color in [[0xf8, 0xef, 0xe0, 0xff], [0xf7, 0xe9, 0xd5, 0xff]] {
            assert!(
                image
                    .pixels()
                    .filter(|pixel| pixel.0 == color)
                    .take(1000)
                    .count()
                    == 1000,
                "{layout:?} poster is missing a substantial painted skin surface"
            );
        }
        assert!(image.pixels().all(|pixel| pixel.0[3] == 255));
    }
}

const NEUTRAL_ID: &str = "tidal-paper";

const FILL_SLOTS: &[&str] = &[
    "topbar_bg",
    "footer_bg",
    "card_header_bg",
    "card_body_bg",
    "terminal_bg",
    "settings_bg",
    "settings_nav_bg",
    "settings_table_header_bg",
    "settings_provider_card_bg",
    "settings_allocation_card_bg",
];

const ART_SLOTS: &[&str] = &[
    "sidebar",
    "topbar_bg",
    "settings_bg",
    "settings_nav",
    "settings_cards",
    "card_header",
    "footer",
    "drawer_bg",
    "terminal_bg",
];

fn neutral_package(with_art: bool, frame: &str) -> Vec<u8> {
    use serde_json::json;

    // Unequal bands and curved lines make the cover focal point and fading
    // observable with only a single small, deliberately asymmetric asset.
    const TEXTURE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="90">
        <rect width="240" height="90" fill="#82B9C0"/>
        <path fill="#A9B0CE" d="M0 0H176Q110 47 67 90H0Z"/>
        <path fill="#DEC797" d="M112 0H240V31Q180 70 112 90Z"/>
        <path fill="none" stroke="#F6EEE0" stroke-width="2" d="M0 18Q110 64 240 9M0 29Q110 75 240 20M0 40Q110 86 240 31M0 51Q110 97 240 42M0 62Q110 108 240 53"/>
    </svg>"##;
    let colors = [
        ("#364962", "#486A77"),
        ("#344963", "#436576"),
        ("#3E4D6C", "#526881"),
        ("#C9D5DD", "#AEC6C9"),
        ("#EAF1EE", "#F7F0E1"),
        ("#DDE8E6", "#F0EAE2"),
        ("#C2D2D8", "#D5E2DF"),
        ("#4B5A77", "#397077"),
        ("#F4F8F2A0", "#E5EFF2C4"),
        ("#E4EFF6B3", "#F0F3ECCA"),
    ];
    let fills: serde_json::Map<_, _> = FILL_SLOTS
        .iter()
        .zip(colors)
        .map(|(slot, (first, last))| {
            (
                slot.to_string(),
                json!({
                    "type": "linear", "angle": 112,
                    "stops": [[first, 0], [last, 1]],
                }),
            )
        })
        .collect();
    let layers: serde_json::Map<_, _> = ART_SLOTS
        .iter()
        .filter(|_| with_art)
        .enumerate()
        .map(|(i, slot)| {
            (
                slot.to_string(),
                json!([{
                    "src": "assets/tide.svg", "width": "100%", "height": "100%",
                    "fit": "cover", "focal_point": [0.85, 0.25],
                    "opacity": if matches!(*slot, "terminal_bg" | "settings_bg") {0.25} else {0.46},
                    "offset": [if i == 4 { -8 } else { 0 }, 0],
                    "fade": {
                        "top": {"start": 0.87, "end": 1},
                        "bottom": {"start": 0.44, "end": 1},
                        "left": {"start": 0.88, "end": 1},
                        "right": {"start": 0.74, "end": 1}
                    }
                }]),
            )
        })
        .collect();
    let manifest = json!({
        "schema": "matou-skin/v2",
        "name": "Tidal Paper",
        "author": "Studio Sample",
        "zones": {
            "sidebar": {"background":"#294451", "text":"#F7FAF8"},
            "topbar": {"background":"#364962", "text":"#F7FAF8", "icon":"#F7FAF8", "path_text":"#F7FAF8"},
            "card": {"header_bg":"#3E4D6C", "title_text":"#FFFFFF", "header_icon":"#FFFFFF"},
            "terminal": {"background":"#EAF1EE", "foreground":"#213644"},
            "footer": {
                "background":"#344963", "text":"#FFFFFF", "muted":"#F6F3EC",
                "branch_text":"#FFFFFF", "cache_pill_bg":"#263E53", "cache_pill_text":"#EAF4F6"
            },
            "settings": {"background":"#DDE8E6", "text":"#263946", "table_header_bg":"#4B5A77", "table_header_text":"#FFFFFF", "input_bg":"#F9FAFA"},
            "popover": {"background":"#F9FAFA", "text":"#263946"},
            "notification_drawer": {
                "background":"#DDE8E6", "outer_radius":16,
                "card_bg":"#F7F8F3", "frame":{"style":frame,"stroke":"#486E7E","corner_radius":10,
                "header_divider_notch":true,"footer_divider_gap":true}
            }
        },
        "tokens": {"accent":"#37586E","ink_on_accent":"#FFFFFF"},
        "decorations": {
            "topbar": [{"src":"assets/tide.svg","slot":"trailing-space","height":15,"min_free_width":90}],
            "notification_drawer": [{"kind":"footer-decal","src":"assets/tide.svg","width":52,"height":23}]
        },
        "extensions": {
            "fills": fills, "layers": layers,
            "window_chrome": {"macos_traffic_lights":"dark"}
        }
    });
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    zip.start_file("skin.json", options).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("assets/tide.svg", options).unwrap();
    zip.write_all(TEXTURE).unwrap();
    zip.finish().unwrap().into_inner()
}

fn resolve_package(id: &str, bytes: &[u8]) -> Arc<ResolvedSkin> {
    resolve_custom_skin(parse_and_validate_skin_pack(id, bytes).unwrap(), 1, 2.).unwrap()
}

fn decode_poster(skin: &ResolvedSkin, layout: PosterLayout) -> (Vec<u8>, image::RgbaImage) {
    let bytes = render_skin_poster_png(skin, layout).unwrap();
    let png = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .unwrap()
        .into_rgba8();
    assert_eq!(png.dimensions(), layout.dimensions());
    assert!(png.pixels().all(|pixel| pixel.0[3] == 255));
    (bytes, png)
}

fn export_for_review(name: &str, bytes: &[u8]) {
    if let Some(path) = std::env::var_os("MATOU_SKIN_TEST_OUTPUT") {
        let path = PathBuf::from(path);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(name), bytes).unwrap();
    }
}

#[test]
fn third_party_package_resolves_every_slot_and_paints_both_posters() {
    use matou_native_core::skin_pack::{ChromeTone, DrawerFrameStyle};
    use matou_native_desktop::skin_engine::SurfaceRole;
    let package = neutral_package(true, "rounded");
    let skin = resolve_package(NEUTRAL_ID, &package);
    let undecorated = resolve_package(NEUTRAL_ID, &neutral_package(false, "rounded"));
    assert_eq!(skin.macos_traffic_lights, Some(ChromeTone::Dark));
    assert_eq!(
        skin.notification_drawer.frame.effective_style(),
        DrawerFrameStyle::Rounded
    );
    assert!(skin.detached_uses_card_header() && skin.has_topbar_background());
    assert!(skin.uses_terminal_background(skin.palette.terminal.background));
    let fills = &skin.fills;
    for fill in [
        &fills.topbar_bg,
        &fills.footer_bg,
        &fills.card_header_bg,
        &fills.card_body_bg,
        &fills.terminal_bg,
        &fills.settings_bg,
        &fills.settings_nav_bg,
        &fills.settings_table_header_bg,
        &fills.settings_provider_card_bg,
        &fills.settings_allocation_card_bg,
    ] {
        assert!(matches!(fill, SkinFill::LinearGradient { stops, .. } if stops.len() == 2));
    }
    let art = &skin.decorations;
    for slot in [
        &art.sidebar,
        &art.topbar_bg,
        &art.settings_bg,
        &art.settings_nav,
        &art.settings_cards,
        &art.card_header,
        &art.footer,
        &art.drawer_bg,
        &art.terminal_bg,
    ] {
        let layer = &slot[0];
        assert_eq!(layer.logical_size_in([100., 60.]), [100., 60.]);
        let image = layer.rasterize([100., 60.], 1.).unwrap();
        let pixels = image.as_bytes(0).unwrap();
        let alpha = |x: usize, y: usize| pixels[(y * 100 + x) * 4 + 3];
        assert!(alpha(50, 30) > 0);
        for (x, y) in [(0, 30), (99, 30), (50, 0), (50, 59)] {
            assert!(alpha(x, y) < alpha(50, 30), "missing fade at ({x}, {y})");
        }
    }
    assert_eq!(skin.palette.settings.input_background, 0xf9fafaff);
    assert_eq!(skin.surface(SurfaceRole::Overlay).background, 0xf9fafaff);

    export_for_review("tidal-paper.matouskin", &package);
    for (layout, filename, (design_width, regions)) in [
        (
            PosterLayout::Landscape16x9,
            "tidal-paper-16x9.png",
            (
                1160.,
                [
                    (65., 160., 80., 65.),
                    (224., 110., 340., 15.),
                    (851., 527., 220., 34.),
                    (766., 275., 55., 130.),
                    (845., 300., 180., 80.),
                    (241., 148., 220., 15.),
                    (216., 531., 342., 17.),
                    (610., 460., 120., 69.),
                    (246., 344., 244., 111.),
                ],
            ),
        ),
        (
            PosterLayout::Portrait3x4,
            "tidal-paper-3x4.png",
            (
                720.,
                [
                    (52., 180., 81., 65.),
                    (202., 118., 390., 15.),
                    (302., 834., 263., 30.),
                    (224., 585., 57., 120.),
                    (304., 604., 190., 80.),
                    (211., 155., 230., 15.),
                    (194., 506., 443., 17.),
                    (48., 765., 144., 64.),
                    (219., 335., 230., 114.),
                ],
            ),
        ),
    ] {
        let (bytes, image) = decode_poster(&skin, layout);
        let (_, bare) = decode_poster(&undecorated, layout);
        let scale = image.width() as f32 / design_width;
        for (slot, (x, y, w, h)) in ART_SLOTS.iter().zip(regions) {
            let (x0, y0) = ((x * scale) as u32, (y * scale) as u32);
            let (x1, y1) = (((x + w) * scale) as u32, ((y + h) * scale) as u32);
            let count = (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|&(x, y)| image.get_pixel(x, y) != bare.get_pixel(x, y))
                .take(120)
                .count();
            assert_eq!(
                count, 120,
                "{layout:?} missing visible decoration in {slot}"
            );
        }
        export_for_review(filename, &bytes);
    }
    let no_frame = resolve_package(NEUTRAL_ID, &neutral_package(true, "none"));
    assert_eq!(
        no_frame.notification_drawer.frame.effective_style(),
        DrawerFrameStyle::None
    );
    let (_, no_frame) = decode_poster(&no_frame, PosterLayout::Landscape16x9);
    let (_, rounded) = decode_poster(&skin, PosterLayout::Landscape16x9);
    assert_ne!(no_frame, rounded);
}

#[test]
fn official_and_unextended_skins_have_no_live_terminal_paper_or_new_chrome() {
    use matou_native_desktop::skin_engine::resolve_builtin_skin;
    for skin in [
        resolve_builtin_skin(AppTheme::Light, 0),
        resolve_builtin_skin(AppTheme::Dark, 0),
        verified_skin(),
    ] {
        assert!(!skin.has_topbar_background());
        assert!(!skin.detached_uses_card_header());
        assert!(!skin.uses_terminal_background(skin.palette.terminal.background));
        assert_eq!(
            skin.fills.card_body_bg,
            SkinFill::Solid(skin.palette.cards.background)
        );
        assert_eq!(
            skin.fills.card_header_bg,
            SkinFill::Solid(skin.palette.cards.header)
        );
        assert_eq!(
            skin.fills.footer_bg,
            SkinFill::Solid(skin.palette.footer.background)
        );
        assert_eq!(skin.fills.topbar_bg, SkinFill::Solid(skin.palette.tabs.bar));
    }
}

#[test]
fn desktop_reference_package_exports_when_supplied() {
    use matou_native_core::skin_pack::DrawerFrameStyle;
    let Some(input) = std::env::var_os("MATOU_SKIN_TEST_REFERENCE") else {
        return;
    };
    let path = PathBuf::from(input);
    let id = path.file_stem().unwrap().to_str().unwrap();
    let bytes = fs::read(&path).unwrap();
    let skin = resolve_package(id, &bytes);
    assert_eq!(skin.raw_validated_zip.as_deref(), Some(&bytes));
    assert_eq!(
        skin.notification_drawer.frame.effective_style(),
        DrawerFrameStyle::Chamfer
    );
    assert!(!skin.has_topbar_background());
    assert!(!skin.detached_uses_card_header());
    assert!(!skin.uses_terminal_background(skin.palette.terminal.background));
    for (layout, name) in [
        (PosterLayout::Landscape16x9, "legacy-reference-16x9.png"),
        (PosterLayout::Portrait3x4, "legacy-reference-3x4.png"),
    ] {
        let (bytes, _) = decode_poster(&skin, layout);
        export_for_review(name, &bytes);
    }
}
