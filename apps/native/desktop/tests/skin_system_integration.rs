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
        delete_skin_pack, install_skin_pack, parse_and_validate_skin_pack, read_theme_config,
        skins_directory, write_theme_config,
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
