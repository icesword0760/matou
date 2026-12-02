//! Matou's portable skin manifest, validation, and filesystem store.
//!
//! Archives are inspected in memory. Entries are never extracted to disk.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de};
use serde_json::{Value, value::RawValue};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub use crate::sessions::InterfaceLocale;

pub const SKIN_SCHEMA: &str = "matou-skin/v2";
pub const SKIN_EXTENSION: &str = "matouskin";
pub const SKIN_SPEC_FILE: &str = "SKIN_SPEC.md";
pub const THEME_PREFERENCE_FILE: &str = "theme.json";
pub const MAX_COMPRESSED_BYTES: usize = 15 * 1024 * 1024;
pub const MAX_UNCOMPRESSED_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_FILES: usize = 64;
pub const MAX_BITMAP_DIMENSION: u32 = 2560;
pub const MAX_BITMAP_PIXELS: u64 = 12_000_000;
pub const MIN_CONTRAST: f64 = 4.5;
pub const MIN_CRITICAL_CONTRAST: f64 = 2.0;
pub const REPAIRED_CONTRAST: f64 = 7.0;

const MANIFEST_FILE: &str = "skin.json";
const BUNDLED_SKINS_SEEDED_FILE: &str = "bundled-skins-seeded.json";
const STARRY_NIGHT_ID: &str = "starry-night";
const STARRY_NIGHT_PACK: &[u8] = include_bytes!("../assets/bundled-skins/starry-night.matouskin");

/// Straight-alpha RGBA in the same byte order as the manifest's hex strings.
#[derive(Clone, Copy)]
struct Color(u32);

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let input = String::deserialize(deserializer)?;
        let hex = input
            .strip_prefix('#')
            .filter(|hex| matches!(hex.len(), 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| de::Error::custom("expected #RRGGBB or #RRGGBBAA"))?;
        let value = u32::from_str_radix(hex, 16).map_err(de::Error::custom)?;
        Ok(Self(if hex.len() == 6 {
            (value << 8) | 255
        } else {
            value
        }))
    }
}

impl Serialize for Color {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("#{:08X}", self.0))
    }
}

mod optional_color {
    use super::*;

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u32>, D::Error> {
        Ok(Option::<Color>::deserialize(deserializer)?.map(|color| color.0))
    }

    pub(super) fn serialize<S: serde::Serializer>(
        value: &Option<u32>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.map(Color).serialize(serializer)
    }
}

mod palette {
    use super::*;

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u32>, D::Error> {
        Ok(Vec::<Color>::deserialize(deserializer)?
            .into_iter()
            .map(|color| color.0)
            .collect())
    }

    pub(super) fn serialize<S: serde::Serializer>(
        value: &[u32],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(value.iter().copied().map(Color))
    }
}

mod ansi_colors {
    use super::*;

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<[u32; 16]>, D::Error> {
        Ok(Option::<[Color; 16]>::deserialize(deserializer)?
            .map(|colors| colors.map(|color| color.0)))
    }

    pub(super) fn serialize<S: serde::Serializer>(
        value: &Option<[u32; 16]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.map(|colors| colors.map(Color)).serialize(serializer)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SkinFill {
    Solid(u32),
    LinearGradient {
        angle_deg: f32,
        stops: Vec<(u32, f32)>,
    },
}

impl SkinFill {
    pub fn sample(&self, position: f32) -> u32 {
        match self {
            Self::Solid(color) => *color,
            Self::LinearGradient { stops, .. } => {
                let next = stops.partition_point(|(_, offset)| *offset <= position);
                match (
                    next.checked_sub(1).and_then(|index| stops.get(index)),
                    stops.get(next),
                ) {
                    (Some(&(from, start)), Some(&(to, end))) => {
                        let fraction = (position - start) / (end - start);
                        let (from, to) = (from.to_be_bytes(), to.to_be_bytes());
                        u32::from_be_bytes(std::array::from_fn(|i| {
                            (f32::from(from[i]) * (1. - fraction) + f32::from(to[i]) * fraction)
                                .round() as u8
                        }))
                    }
                    (Some(&(color, _)), None) | (None, Some(&(color, _))) => color,
                    (None, None) => 0,
                }
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum FillJson {
    Solid(Color),
    Linear(LinearFillJson),
}

#[derive(Serialize, Deserialize)]
struct LinearFillJson {
    #[serde(rename = "type")]
    kind: GradientKind,
    #[serde(default = "default_gradient_angle")]
    angle: f32,
    stops: Vec<(Color, f32)>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum GradientKind {
    Linear,
}

fn default_gradient_angle() -> f32 {
    180.0
}

impl<'de> Deserialize<'de> for SkinFill {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match FillJson::deserialize(deserializer)? {
            FillJson::Solid(color) => Ok(Self::Solid(color.0)),
            FillJson::Linear(gradient) => {
                if !(0.0..=360.0).contains(&gradient.angle)
                    || !(2..=8).contains(&gradient.stops.len())
                    || gradient
                        .stops
                        .iter()
                        .any(|(_, pos)| !(0.0..=1.0).contains(pos))
                    || gradient
                        .stops
                        .windows(2)
                        .any(|stops| stops[0].1 > stops[1].1)
                {
                    return Err(de::Error::custom(
                        "linear gradient requires angle 0..=360 and 2–8 ordered stops at 0..=1",
                    ));
                }
                Ok(Self::LinearGradient {
                    angle_deg: gradient.angle,
                    stops: gradient
                        .stops
                        .into_iter()
                        .map(|(color, pos)| (color.0, pos))
                        .collect(),
                })
            }
        }
    }
}

impl Serialize for SkinFill {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Solid(color) => Color(*color).serialize(serializer),
            Self::LinearGradient { angle_deg, stops } => FillJson::Linear(LinearFillJson {
                kind: GradientKind::Linear,
                angle: *angle_deg,
                stops: stops
                    .iter()
                    .map(|&(color, pos)| (Color(color), pos))
                    .collect(),
            })
            .serialize(serializer),
        }
    }
}

// Keep the typed fields, authoring guide, and public override path list in sync.
macro_rules! skin_zones {
    ($(
        $zone:ident: $spec:ident, $label:literal {
            colors { $($color:ident),* $(,)? }
            $($(#[$attribute:meta])* $field:ident: $ty:ty => $description:literal),* $(,)?
        }
    )*) => {
        #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct SkinZones {
            $(pub $zone: $spec,)*
        }

        impl SkinZones {
            fn coverage(&self) -> (usize, usize) {
                ([$(self.$zone != $spec::default()),*].into_iter().filter(|used| *used).count(), ZONE_FIELDS.len())
            }
        }

        $(
            #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
            #[serde(default)]
            pub struct $spec {
                $(#[serde(with = "optional_color", skip_serializing_if = "Option::is_none")]
                pub $color: Option<u32>,)*
                $($(#[$attribute])*
                #[serde(skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,)*
            }
        )*

        pub const OVERRIDE_PATHS: &[&str] = &[
            $($(concat!("zones.", stringify!($zone), ".", stringify!($color)),)*
              $(concat!("zones.", stringify!($zone), ".", stringify!($field)),)*)*
            "zones.notification_drawer.frame.enabled",
            "zones.notification_drawer.frame.stroke",
            "zones.notification_drawer.frame.stroke_width",
            "zones.notification_drawer.frame.inset",
            "zones.notification_drawer.frame.cut_size",
            "zones.notification_drawer.frame.top_left_accent",
            "zones.notification_drawer.frame.header_divider_notch",
            "zones.notification_drawer.frame.footer_divider_gap",
            "zones.notification_drawer.frame.style",
            "zones.notification_drawer.frame.corner_radius",
        ];

        const ZONE_FIELDS: &[ZoneFields] = &[
            $(ZoneFields {
                name: stringify!($zone),
                label: $label,
                colors: &[$(stringify!($color)),*],
                other: &[$((stringify!($field), $description)),*],
            },)*
        ];
    }
}

struct ZoneFields {
    name: &'static str,
    label: &'static str,
    colors: &'static [&'static str],
    other: &'static [(&'static str, &'static str)],
}

skin_zones! {
    sidebar: SidebarSpec, "侧栏 / Sidebar" {
        colors {
            text, muted, workspace_text, task_text, task_hover_bg, task_active_bg, task_active_text,
            icon, icon_muted, accent_icon, unread_dot, badge_bg, badge_text, bell_badge_border,
            divider, footer_text, footer_active_bg, footer_active_text, scrollbar_thumb, scrollbar_track,
        }
        backdrop: SidebarBackdrop => "`solid` 实色背板 / `vibrant` 系统材质",
        background: SkinFill => "填充 / Fill",
        active_rail: SkinFill => "活动项光条填充 / Active rail fill",
        active_rail_width: f32 => "光条宽度，逻辑像素 / Logical px",
    }
    topbar: TopbarSpec, "顶栏 / Top bar" {
        colors {
            background, text, muted, path_text, active_tab_bg, active_tab_text, tab_hover_bg,
            tab_unread_dot, close_hover_bg, add_bg, add_hover_bg, border, icon, icon_hover_bg,
            icon_active_bg, icon_active_fg, window_controls_fg, window_controls_hover_bg,
            window_controls_close_hover_bg, window_controls_close_hover_fg,
        }
    }
    canvas: CanvasSpec, "主画布 / Canvas" {
        colors { split_divider }
        background: SkinFill => "填充 / Fill",
        #[serde(default, with = "optional_color")]
        water_color: u32 => "可选颜色，会话恢复水波纹主色，动效自带透明度。未填时取设置主按钮、侧栏背景或卡片强调色 / Optional recovery water tint. The animation controls opacity. Defaults to the primary button, sidebar fill, or card accent",
    }
    card: CardSpec, "任务卡片 / Task card" {
        colors {
            header_bg, header_border_bottom, title_text, title_unread_text, provider_mark,
            header_icon, header_icon_hover_bg, env_pill_bg, env_pill_text, unread_pill_bg,
            unread_pill_text, body_bg, border_normal, border_focused, border_unread,
            border_unread_focused, shadow_normal, shadow_unread,
        }
        radius: f32 => "圆角，逻辑像素 / Logical px",
        border_width: f32 => "描边宽度，逻辑像素 / Logical px",
    }
    terminal: TerminalSpec, "终端 / Terminal" {
        colors {
            background, foreground, cursor, cursor_accent, selection_background,
            selection_foreground, search_match_bg, search_active_bg, scrollbar_thumb, scrollbar_track,
        }
        cursor_style: SkinCursorStyle => "`bar` / `block` / `underline` / `block-hollow`",
        #[serde(with = "ansi_colors")]
        ansi: [u32; 16] => "固定 16 个颜色，普通 8 色在前、亮色 8 色在后 / Normal 8 then bright 8",
    }
    history: HistorySpec, "历史 / History" {
        colors {
            background, text, muted, quote_bg, quote_border, code_bg, code_text, link_text,
            divider, selection_bg,
        }
    }
    settings: SettingsSpec, "设置 / Settings" {
        colors {
            background, nav_bg, nav_text, nav_active_bg, nav_active_text, card_bg, card_muted_bg,
            text, muted, line, line_strong, primary_text, primary_shadow, secondary_btn_bg,
            secondary_btn_hover_bg, secondary_btn_border, secondary_btn_text, table_header_bg,
            table_header_text, badge_warm_bg, badge_warm_text, badge_cool_bg, badge_cool_text,
            input_bg, input_border, input_focus_border, input_focus_ring, input_text,
        }
        primary_fill: SkinFill => "主按钮填充 / Primary button fill",
        primary_hover_fill: SkinFill => "主按钮悬停填充 / Primary button hover fill",
        table_header_radius: f32 => "表头圆角，逻辑像素 / Logical px",
    }
    notification_drawer: NotificationDrawerSpec, "通知抽屉 / Notification drawer" {
        colors {
            shadow, title_text, icon, icon_hover_bg, card_bg, card_border, card_source_text,
            card_title_text, card_body_text, card_time_text, scrollbar_thumb, scrollbar_track,
            switch_on_bg, switch_off_bg, switch_knob, footer_text,
        }
        background: SkinFill => "抽屉背板填充 / Drawer fill",
        outer_radius: f32 => "外壳圆角，逻辑像素 / Logical px",
        card_radius: f32 => "通知卡圆角，逻辑像素 / Logical px",
        frame: NotificationDrawerFrameSpec => "45° 切角内框 / Chamfered inner frame",
    }
    popover: PopoverSpec, "通用浮层 / Popover" {
        colors {
            background, border, shadow, text, muted, hover_bg, selected_bg, selected_text,
            danger_text, danger_hover_bg,
        }
    }
    footer: FooterSpec, "底栏 / Footer" {
        colors {
            background, top_line, text, muted, divider, accent, branch_text, cache_pill_bg,
            cache_pill_border, cache_pill_text, cache_pill_dot,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SidebarBackdrop {
    Solid,
    Vibrant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkinCursorStyle {
    Bar,
    Block,
    Underline,
    BlockHollow,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationDrawerFrameSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<DrawerFrameStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corner_radius: Option<f32>,
    pub enabled: Option<bool>,
    #[serde(with = "optional_color", skip_serializing_if = "Option::is_none")]
    pub stroke: Option<u32>,
    pub stroke_width: Option<f32>,
    pub inset: Option<f32>,
    pub cut_size: Option<f32>,
    pub top_left_accent: Option<bool>,
    pub header_divider_notch: Option<bool>,
    pub footer_divider_gap: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DrawerFrameStyle {
    Chamfer,
    Rounded,
    None,
}

impl NotificationDrawerFrameSpec {
    pub fn effective_style(&self) -> DrawerFrameStyle {
        self.style.unwrap_or(if self.enabled == Some(true) {
            DrawerFrameStyle::Chamfer
        } else {
            DrawerFrameStyle::None
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecorationAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecorationFit {
    Contain,
    Cover,
    Fill,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FadeBottomSpec {
    pub start: f32,
    pub end: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DecorationTintSpec {
    #[serde(with = "required_color")]
    pub color: u32,
    pub strength: f32,
}

mod required_color {
    use super::*;

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
        Color::deserialize(d).map(|color| color.0)
    }

    pub(super) fn serialize<S: serde::Serializer>(color: &u32, s: S) -> Result<S::Ok, S::Error> {
        Color(*color).serialize(s)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecorationLayerSpec {
    pub src: String,
    pub anchor: Option<DecorationAnchor>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub scale: Option<f32>,
    pub offset: Option<[f32; 2]>,
    pub opacity: Option<f32>,
    pub fit: Option<DecorationFit>,
    pub fade_bottom: Option<FadeBottomSpec>,
    pub tint: Option<DecorationTintSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TopbarDecalSlot {
    TrailingSpace,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopbarDecalSpec {
    pub src: String,
    pub slot: Option<TopbarDecalSlot>,
    pub height: Option<f32>,
    pub min_free_width: Option<f32>,
    pub margin_right: Option<f32>,
    pub opacity: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsDecalSpec {
    pub src: String,
    pub anchor: Option<DecorationAnchor>,
    pub height: Option<f32>,
    pub min_free_width: Option<f32>,
    pub margin_right: Option<f32>,
    pub opacity: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawerDecorationKind {
    HeaderArt,
    FooterDecal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawerDecorationSpec {
    pub kind: DrawerDecorationKind,
    #[serde(flatten)]
    pub layer: DecorationLayerSpec,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkinDecorations {
    pub sidebar: Vec<DecorationLayerSpec>,
    pub topbar: Vec<TopbarDecalSpec>,
    pub settings_header: Vec<SettingsDecalSpec>,
    pub notification_drawer: Vec<DrawerDecorationSpec>,
    pub canvas: Vec<DecorationLayerSpec>,
}

macro_rules! skin_tokens {
    ($($color:ident),+ $(,)?) => {
        #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct SkinTokens {
            $(#[serde(with = "optional_color", skip_serializing_if = "Option::is_none")]
            pub $color: Option<u32>,)+
            #[serde(skip_serializing_if = "Option::is_none")]
            pub accent: Option<SkinFill>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub radius_sm: Option<f32>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub radius_md: Option<f32>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub radius_lg: Option<f32>,
        }
    };
}

skin_tokens! {
    surface_base, surface_elevated, surface_sunken, surface_chrome,
    ink_primary, ink_secondary, ink_on_chrome, ink_on_accent,
    accent_soft, border, border_strong, success, warning, danger, info,
}

macro_rules! extended_fills {
    ($($slot:ident),+ $(,)?) => {
        #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct ExtendedFillsSpec {
            $(#[serde(skip_serializing_if = "Option::is_none")]
            pub $slot: Option<SkinFill>,)+
        }

        impl ExtendedFillsSpec {
            fn is_empty(&self) -> bool {
                $(self.$slot.is_none())&&+
            }
        }
    };
}

extended_fills! {
    topbar_bg, footer_bg, card_header_bg, card_body_bg, terminal_bg, settings_bg,
    settings_nav_bg, settings_table_header_bg, settings_provider_card_bg, settings_allocation_card_bg,
}

macro_rules! extended_layers {
    ($($slot:ident),+ $(,)?) => {
        #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct ExtendedLayersSpec {
            $(#[serde(skip_serializing_if = "Vec::is_empty")]
            pub $slot: Vec<ExtendedLayerSpec>,)+
            #[serde(skip_serializing_if = "is_false")]
            pub sidebar_replace: bool,
            #[serde(skip_serializing_if = "is_false")]
            pub notification_drawer_replace: bool,
        }

        impl ExtendedLayersSpec {
            const SLOTS: &[&str] = &[$(stringify!($slot)),+];

            fn is_empty(&self) -> bool {
                !self.sidebar_replace && !self.notification_drawer_replace && $(self.$slot.is_empty())&&+
            }

            fn slots_mut(&mut self) -> [(&'static str, &mut [ExtendedLayerSpec]); Self::SLOTS.len()] {
                [$((stringify!($slot), &mut self.$slot)),+]
            }

            fn slots(&self) -> [(&'static str, &[ExtendedLayerSpec]); Self::SLOTS.len()] {
                [$((stringify!($slot), &self.$slot)),+]
            }
        }
    };
}

fn is_false(value: &bool) -> bool {
    !value
}

extended_layers! {
    sidebar, topbar_bg, settings_bg, settings_nav, settings_cards,
    card_header, footer, drawer_bg, terminal_bg,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LayerDimension {
    Px(f32),
    Percent(f32),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DimensionJson {
    Px(f32),
    Percent(String),
}

impl<'de> Deserialize<'de> for LayerDimension {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let dimension = match DimensionJson::deserialize(d)? {
            DimensionJson::Px(px) => Self::Px(px),
            DimensionJson::Percent(percent) => Self::Percent(
                percent
                    .strip_suffix('%')
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(|| de::Error::custom("expected a number followed by %"))?,
            ),
        };
        let valid = match dimension {
            Self::Px(px) => px.is_finite() && px > 0.,
            Self::Percent(percent) => percent > 0. && percent <= 500.,
        };
        valid.then_some(dimension).ok_or_else(|| {
            de::Error::custom("expected a finite positive pixel size or a percentage in (0%, 500%]")
        })
    }
}

impl Serialize for LayerDimension {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Px(px) => s.serialize_f32(*px),
            Self::Percent(percent) => s.serialize_str(&format!("{percent}%")),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FadeEdgesSpec {
    pub top: Option<FadeBottomSpec>,
    pub bottom: Option<FadeBottomSpec>,
    pub left: Option<FadeBottomSpec>,
    pub right: Option<FadeBottomSpec>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtendedLayerSpec {
    pub src: String,
    pub anchor: Option<DecorationAnchor>,
    pub width: Option<LayerDimension>,
    pub height: Option<LayerDimension>,
    pub scale: Option<f32>,
    pub offset: Option<[f32; 2]>,
    pub opacity: Option<f32>,
    pub fit: Option<DecorationFit>,
    pub focal_point: Option<[f32; 2]>,
    pub fade: Option<FadeEdgesSpec>,
    pub fade_bottom: Option<FadeBottomSpec>,
    pub tint: Option<DecorationTintSpec>,
    pub min_free_width: Option<f32>,
    pub margin_right: Option<f32>,
}

impl ExtendedLayerSpec {
    pub fn fade_edges(&self) -> FadeEdgesSpec {
        let mut fade = self.fade.unwrap_or_default();
        fade.bottom = fade.bottom.or(self.fade_bottom);
        fade
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChromeTone {
    Light,
    Dark,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowChromeHint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub macos_traffic_lights: Option<ChromeTone>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkinExtensions {
    #[serde(skip_serializing_if = "ExtendedFillsSpec::is_empty")]
    pub fills: ExtendedFillsSpec,
    #[serde(skip_serializing_if = "ExtendedLayersSpec::is_empty")]
    pub layers: ExtendedLayersSpec,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_chrome: Option<WindowChromeHint>,
}

impl SkinExtensions {
    fn is_empty(&self) -> bool {
        self.fills.is_empty() && self.layers.is_empty() && self.window_chrome.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkinManifest {
    pub schema: String,
    pub id: Option<String>,
    pub name: String,
    pub author: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    #[serde(default, with = "palette")]
    pub palette_summary: Vec<u32>,
    /// Contains the effective values of recognized overrides.
    #[serde(default)]
    pub zones: SkinZones,
    #[serde(default)]
    pub decorations: SkinDecorations,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<SkinTokens>,
    #[serde(default, skip_serializing_if = "SkinExtensions::is_empty")]
    pub extensions: SkinExtensions,
    #[serde(default)]
    pub overrides: BTreeMap<String, Value>,
}

impl SkinManifest {
    /// Explicit zones (including their recognized overrides) precede token defaults.
    pub fn effective_zones(&self) -> SkinZones {
        let mut zones = self.zones.clone();
        let Some(tokens) = &self.tokens else {
            return zones;
        };
        let accent = tokens.accent.as_ref().map(|fill| fill.sample(0.5));
        let chrome_ink = tokens.ink_on_chrome.or(tokens.ink_primary);
        macro_rules! defaults {
            ($($zone:ident.$field:ident <- $value:expr),+ $(,)?) => {
                $(zones.$zone.$field = zones.$zone.$field.or_else(|| $value);)+
            };
        }
        defaults! {
            sidebar.background <- tokens.surface_chrome.map(SkinFill::Solid),
            sidebar.text <- chrome_ink, sidebar.muted <- tokens.ink_secondary,
            sidebar.accent_icon <- accent, sidebar.active_rail <- tokens.accent.clone(),
            sidebar.task_active_bg <- tokens.accent_soft, sidebar.divider <- tokens.border,
            sidebar.unread_dot <- tokens.danger,
            topbar.background <- tokens.surface_chrome, topbar.text <- chrome_ink,
            topbar.muted <- tokens.ink_secondary, topbar.border <- tokens.border,
            topbar.active_tab_bg <- tokens.accent_soft, topbar.icon_active_bg <- tokens.accent_soft,
            topbar.icon_active_fg <- accent, topbar.tab_unread_dot <- tokens.danger,
            topbar.window_controls_close_hover_bg <- tokens.danger,
            canvas.background <- tokens.surface_base.map(SkinFill::Solid),
            canvas.split_divider <- tokens.border, canvas.water_color <- accent,
            card.header_bg <- tokens.surface_chrome, card.body_bg <- tokens.surface_elevated,
            card.title_text <- chrome_ink, card.title_unread_text <- tokens.danger,
            card.header_border_bottom <- tokens.border, card.provider_mark <- accent,
            card.border_normal <- tokens.border_strong, card.border_focused <- accent,
            card.radius <- tokens.radius_md,
            terminal.background <- tokens.surface_base, terminal.foreground <- tokens.ink_primary,
            terminal.cursor <- accent, terminal.selection_background <- tokens.accent_soft,
            history.background <- tokens.surface_base, history.text <- tokens.ink_primary,
            history.muted <- tokens.ink_secondary, history.code_bg <- tokens.surface_sunken,
            history.quote_bg <- tokens.surface_sunken, history.quote_border <- tokens.border_strong,
            history.divider <- tokens.border, history.link_text <- accent,
            history.selection_bg <- tokens.accent_soft,
            settings.background <- tokens.surface_base, settings.text <- tokens.ink_primary,
            settings.muted <- tokens.ink_secondary, settings.nav_bg <- tokens.surface_chrome,
            settings.nav_text <- chrome_ink, settings.nav_active_bg <- tokens.accent_soft,
            settings.card_bg <- tokens.surface_elevated, settings.card_muted_bg <- tokens.surface_sunken,
            settings.line <- tokens.border, settings.line_strong <- tokens.border_strong,
            settings.primary_fill <- tokens.accent.clone(), settings.primary_text <- tokens.ink_on_accent,
            settings.secondary_btn_bg <- tokens.surface_elevated,
            settings.secondary_btn_border <- tokens.border,
            settings.secondary_btn_text <- tokens.ink_primary,
            settings.table_header_bg <- tokens.surface_chrome, settings.table_header_text <- chrome_ink,
            settings.table_header_radius <- tokens.radius_sm,
            settings.input_bg <- tokens.surface_sunken, settings.input_text <- tokens.ink_primary,
            settings.input_border <- tokens.border_strong, settings.input_focus_border <- accent,
            notification_drawer.background <- tokens.surface_chrome.map(SkinFill::Solid),
            notification_drawer.title_text <- chrome_ink, notification_drawer.footer_text <- chrome_ink,
            notification_drawer.outer_radius <- tokens.radius_lg,
            notification_drawer.card_radius <- tokens.radius_md,
            notification_drawer.card_bg <- tokens.surface_elevated,
            notification_drawer.card_border <- tokens.border,
            notification_drawer.card_title_text <- tokens.ink_primary,
            notification_drawer.card_body_text <- tokens.ink_primary,
            notification_drawer.card_source_text <- tokens.ink_secondary,
            notification_drawer.card_time_text <- tokens.ink_secondary,
            notification_drawer.switch_on_bg <- accent,
            popover.background <- tokens.surface_elevated, popover.text <- tokens.ink_primary,
            popover.muted <- tokens.ink_secondary, popover.border <- tokens.border,
            popover.selected_bg <- tokens.accent_soft, popover.danger_text <- tokens.danger,
            footer.background <- tokens.surface_chrome, footer.text <- chrome_ink,
            footer.muted <- tokens.ink_secondary, footer.accent <- accent,
            footer.divider <- tokens.border, footer.top_line <- tokens.border,
        }
        zones
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedSkinPack {
    pub id: String,
    pub manifest: SkinManifest,
    /// Non-manifest entries keyed by normalized, case-sensitive archive path.
    pub assets: HashMap<String, Vec<u8>>,
    pub raw_zip_bytes: Vec<u8>,
    pub audit: SkinAuditReport,
}

impl ValidatedSkinPack {
    pub fn content_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(&self.raw_zip_bytes).into()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkinAuditReport {
    pub security_ok: bool,
    pub uncompressed_bytes: usize,
    pub zone_coverage: (usize, usize),
    pub contrast_warnings: Vec<ContrastWarning>,
    pub stretch_warnings: Vec<String>,
    pub unknown_override_paths: Vec<String>,
    pub asset_statuses: Vec<AssetStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetStatus {
    pub path: String,
    pub bytes: usize,
    pub dimensions: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ContrastWarning {
    pub field_path: String,
    pub ratio: f64,
    /// Opaque composite background at the worst stop.
    pub background_color: u32,
    /// The declared (possibly translucent) foreground.
    pub foreground_color: u32,
    pub hint_zh: &'static str,
    pub hint_en: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinPackErrorKind {
    InvalidId,
    InvalidZip,
    ResourceLimit,
    UnsafePath,
    DuplicateEntry,
    UnsupportedEntry,
    MissingManifest,
    InvalidManifest,
    InvalidBitmap,
    UnsafeSvg,
    InvalidAssetReference,
    ContrastUnrepairable,
    UnreadableSurface,
    AssetRender,
    Conflict,
    Io,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkinPackError {
    pub kind: SkinPackErrorKind,
    pub io_kind: Option<io::ErrorKind>,
    pub entry: Option<String>,
    pub field_path: Option<String>,
    /// One-based source location when the diagnostic comes from text.
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub best_contrast_ratio: Option<f64>,
    pub message_zh: String,
    pub message_en: String,
}

impl SkinPackError {
    pub fn asset_render(path: &str, detail: impl fmt::Display) -> Self {
        Self::new(
            SkinPackErrorKind::AssetRender,
            "无法渲染皮肤资源。",
            "Could not render the skin asset.",
        )
        .entry(path)
        .detail(detail)
    }

    fn new(kind: SkinPackErrorKind, zh: &str, en: &str) -> Self {
        Self {
            kind,
            io_kind: None,
            entry: None,
            field_path: None,
            line: None,
            column: None,
            best_contrast_ratio: None,
            message_zh: zh.into(),
            message_en: en.into(),
        }
    }

    fn entry(mut self, path: &str) -> Self {
        self.entry = Some(path.into());
        self
    }

    fn field(mut self, path: &str) -> Self {
        self.field_path = Some(path.into());
        self
    }

    fn location(mut self, line: usize, column: usize) -> Self {
        self.line = (line > 0).then_some(line);
        self.column = (column > 0).then_some(column);
        self
    }

    fn offset(self, source: &str, offset: usize) -> Self {
        let prefix = &source[..offset];
        self.location(
            1 + prefix.bytes().filter(|b| *b == b'\n').count(),
            1 + prefix
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .chars()
                .count(),
        )
    }

    fn detail(mut self, detail: impl fmt::Display) -> Self {
        use fmt::Write as _;
        let _ = write!(self.message_zh, "（{detail}）");
        let _ = write!(self.message_en, " ({detail})");
        self
    }

    fn io(error: io::Error) -> Self {
        let mut diagnostic = Self::new(
            SkinPackErrorKind::Io,
            "无法读写皮肤文件。",
            "Could not read or write the skin file.",
        )
        .detail(&error);
        diagnostic.io_kind = Some(error.kind());
        diagnostic
    }

    pub fn diagnostic(&self, locale: InterfaceLocale) -> String {
        let mut output = match locale {
            InterfaceLocale::Chinese => self.message_zh.clone(),
            InterfaceLocale::English => self.message_en.clone(),
        };
        if let Some(entry) = &self.entry {
            output.push_str(&format!(" [{entry}"));
            if let Some(line) = self.line {
                output.push_str(&format!(":{line}"));
                if let Some(column) = self.column {
                    output.push_str(&format!(":{column}"));
                }
            }
            output.push(']');
        }
        if let Some(field) = &self.field_path {
            output.push_str(&format!(" ({field})"));
        }
        output
    }
}

impl fmt::Display for SkinPackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.diagnostic(InterfaceLocale::English))
    }
}

impl std::error::Error for SkinPackError {}

fn is_reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        stem.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) || stem
        .strip_prefix("com")
        .or_else(|| stem.strip_prefix("lpt"))
        .is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

pub fn is_valid_skin_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !is_reserved_name(id)
}

fn invalid_id(id: &str) -> SkinPackError {
    SkinPackError::new(
        SkinPackErrorKind::InvalidId,
        "皮肤 ID 须为 1–64 位小写 ASCII 字母、数字、下划线或连字符，且不能以连字符开头或使用系统保留名。",
        "Use 1–64 lowercase ASCII letters, digits, underscores or hyphens for the skin ID. Avoid leading hyphens and reserved names.",
    ).detail(id)
}

fn normalize_archive_path(name: &str) -> Option<String> {
    if name.starts_with(['/', '\\']) {
        return None;
    }
    let mut parts = Vec::new();
    for part in name.split(['/', '\\']) {
        if matches!(part, "" | ".") {
            continue;
        }
        if part == ".."
            || part.ends_with(['.', ' '])
            || part.starts_with(' ')
            || part
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            || is_reserved_name(part)
        {
            return None;
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn archive_path_key(name: &str) -> String {
    let folded = name.to_uppercase().to_lowercase();
    icu_normalizer::ComposingNormalizer::new_nfc()
        .normalize(&folded)
        .into_owned()
}

fn invalid_zip(detail: impl fmt::Display) -> SkinPackError {
    SkinPackError::new(
        SkinPackErrorKind::InvalidZip,
        "皮肤包不是完整、有效的 ZIP 文件，请重新打包。",
        "The skin pack is not a complete, valid ZIP archive. Repack it.",
    )
    .detail(detail)
}

fn limit(zh: &str, en: &str) -> SkinPackError {
    SkinPackError::new(SkinPackErrorKind::ResourceLimit, zh, en)
}

fn unsafe_path(path: &str) -> SkinPackError {
    SkinPackError::new(
        SkinPackErrorKind::UnsafePath,
        "使用包内相对路径与普通文件，移除路径穿越或符号链接。",
        "Use relative archive paths and regular files. Remove traversal or symbolic links.",
    )
    .entry(path)
}

fn le16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..)?.first_chunk().copied()?,
    ))
}

fn le32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..)?.first_chunk().copied()?,
    ))
}

fn le64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..)?.first_chunk().copied()?,
    ))
}

fn zip_end_directory(bytes: &[u8]) -> Option<(usize, usize, usize)> {
    const END_SIZE: usize = 22;
    let latest = bytes.len().checked_sub(END_SIZE)?;
    let earliest = latest.saturating_sub(u16::MAX as usize);
    let end = (earliest..=latest).rev().find(|&pos| {
        bytes[pos..].starts_with(b"PK\x05\x06")
            && le16(bytes, pos + 20)
                .is_some_and(|len| pos + END_SIZE + usize::from(len) == bytes.len())
    })?;
    let end_block = &bytes[end..];
    if le32(end_block, 4)? != 0 || le16(end_block, 8)? != le16(end_block, 10)? {
        return None;
    }
    // Support standard ZIP64 metadata as well as ordinary ZIP and ZIP64 local extra fields.
    if let Some(locator) = bytes[..end]
        .len()
        .checked_sub(20)
        .filter(|&pos| bytes[pos..].starts_with(b"PK\x06\x07"))
    {
        let end64 = usize::try_from(le64(bytes, locator + 8)?).ok()?;
        let record = bytes.get(end64..locator)?;
        if le32(bytes, locator + 4)? != 0
            || le32(bytes, locator + 16)? != 1
            || !record.starts_with(b"PK\x06\x06")
            || usize::try_from(le64(record, 4)?).ok()?.checked_add(12)? != record.len()
            || le64(record, 16)? != 0
            || le64(record, 24)? != le64(record, 32)?
        {
            return None;
        }
        let start = usize::try_from(le64(record, 48)?).ok()?;
        let size = usize::try_from(le64(record, 40)?).ok()?;
        let count = usize::try_from(le64(record, 32)?).ok()?;
        return (start.checked_add(size)? == end64).then_some((start, end64, count));
    }
    let start = le32(end_block, 16)? as usize;
    let size = le32(end_block, 12)? as usize;
    let count = le16(end_block, 10)? as usize;
    (start.checked_add(size)? == end).then_some((start, end, count))
}

/// The ZIP reader collapses identical names in its index. Count the actual
/// records before opening it, including names later collapsed by that index.
fn preflight_zip_directory(bytes: &[u8]) -> Result<(usize, usize), SkinPackError> {
    let (start, end, declared_count) =
        zip_end_directory(bytes).ok_or_else(|| invalid_zip("invalid end of central directory"))?;
    let mut directory = &bytes[start..end];
    let mut count = 0;
    let mut file_count = 0;
    while !directory.is_empty() {
        let header = directory
            .get(..46)
            .filter(|header| header.starts_with(b"PK\x01\x02"))
            .ok_or_else(|| invalid_zip("invalid central directory record"))?;
        let name_len = le16(header, 28).unwrap() as usize;
        let extra_len = le16(header, 30).unwrap() as usize;
        let comment_len = le16(header, 32).unwrap() as usize;
        let name = directory
            .get(46..46 + name_len)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| invalid_zip("invalid entry name length"))?;
        count += 1;
        if !name.ends_with(b"/") && !name.ends_with(b"\\") {
            file_count += 1;
        }
        // Directory records do not consume the file budget. Bound their count
        // separately before handing the central directory to the ZIP index.
        if file_count > MAX_FILES || count - file_count > MAX_FILES {
            return Err(limit(
                "包内最多允许 64 个文件及 64 条目录记录。",
                "A skin pack may contain up to 64 files and 64 directory records.",
            ));
        }
        directory = directory
            .get(46 + name_len + extra_len + comment_len..)
            .ok_or_else(|| invalid_zip("truncated central directory record"))?;
    }
    if count != declared_count {
        return Err(invalid_zip("incorrect entry count"));
    }
    Ok((start, count))
}

fn open_zip(bytes: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>, SkinPackError> {
    if bytes.len() > MAX_COMPRESSED_BYTES {
        return Err(limit(
            "压缩包大小超过 15 MiB。",
            "The compressed pack exceeds 15 MiB.",
        ));
    }
    let (start, count) = preflight_zip_directory(bytes)?;
    let archive = ZipArchive::new(Cursor::new(bytes)).map_err(invalid_zip)?;
    if archive.central_directory_start() != start as u64 {
        return Err(invalid_zip("ambiguous central directory"));
    }
    if archive.len() != count {
        return Err(duplicate_entry(None));
    }
    Ok(archive)
}

fn duplicate_entry(path: Option<&str>) -> SkinPackError {
    let error = SkinPackError::new(
        SkinPackErrorKind::DuplicateEntry,
        "包内存在重名条目。请检查大小写和路径归一化后的名字。",
        "The pack contains duplicate entries. Check case and normalized paths.",
    );
    match path {
        Some(path) => error.entry(path),
        None => error,
    }
}

fn checked_entry_range(
    bytes: &[u8],
    entry: &zip::read::ZipFile<'_, Cursor<&[u8]>>,
    directory_start: u64,
) -> Result<std::ops::Range<u64>, SkinPackError> {
    let inconsistent =
        || invalid_zip("local header does not match the directory").entry(entry.name());
    let start = entry.header_start();
    let local = bytes.get(start as usize..).ok_or_else(inconsistent)?;
    let name_len = le16(local, 26).ok_or_else(inconsistent)? as usize;
    let method = if entry.compression() == CompressionMethod::Stored {
        0
    } else {
        8
    };
    let local_flags = le16(local, 6).ok_or_else(inconsistent)?;
    let central = bytes
        .get(entry.central_header_start() as usize..)
        .ok_or_else(inconsistent)?;
    let central_flags = le16(central, 8).ok_or_else(inconsistent)?;
    let central_name_len = le16(central, 28).ok_or_else(inconsistent)? as usize;
    let central_name = central
        .get(46..46 + central_name_len)
        .ok_or_else(inconsistent)?;
    if normalize_archive_path(&String::from_utf8_lossy(central_name)).is_none() {
        return Err(unsafe_path(entry.name()));
    }
    if !local.starts_with(b"PK\x03\x04")
        || le16(local, 8) != Some(method)
        || local_flags != central_flags
        || local.get(30..30 + name_len) != Some(central_name)
        || (central_flags & (1 << 11) != 0 && std::str::from_utf8(central_name).is_err())
    {
        return Err(inconsistent());
    }
    let end = entry
        .data_start()
        .checked_add(entry.compressed_size())
        .filter(|&end| end <= directory_start)
        .ok_or_else(inconsistent)?;
    Ok(start..end)
}

fn read_entries(bytes: &[u8]) -> Result<HashMap<String, Vec<u8>>, SkinPackError> {
    let mut archive = open_zip(bytes)?;
    let directory_start = archive.central_directory_start();
    let mut paths = HashSet::new();
    let mut ranges = Vec::<std::ops::Range<u64>>::new();
    let mut entries = HashMap::new();
    let mut remaining = MAX_UNCOMPRESSED_BYTES;
    let mut file_count = 0;
    for index in 0..archive.len() {
        let (name, path, is_dir, len, crc) = {
            let entry = archive.by_index_raw(index).map_err(invalid_zip)?;
            let name = entry.name();
            let path = normalize_archive_path(name).ok_or_else(|| unsafe_path(name))?;
            if entry.is_symlink()
                || entry.unix_mode().is_some_and(|mode| {
                    let kind = mode & 0o170000;
                    kind != 0 && kind != if entry.is_dir() { 0o040000 } else { 0o100000 }
                })
            {
                return Err(unsafe_path(name));
            }
            if !paths.insert(archive_path_key(&path)) {
                return Err(duplicate_entry(Some(name)));
            }
            if !matches!(
                entry.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            ) || entry.encrypted()
            {
                return Err(SkinPackError::new(
                    SkinPackErrorKind::UnsupportedEntry,
                    "ZIP 条目必须未加密，且仅使用 Stored 或 Deflate 压缩。",
                    "ZIP entries must be unencrypted and use Stored or Deflate compression.",
                )
                .entry(name));
            }
            let range = checked_entry_range(bytes, &entry, directory_start)?;
            if ranges
                .iter()
                .any(|previous| range.start < previous.end && previous.start < range.end)
            {
                return Err(invalid_zip("overlapping ZIP entries").entry(name));
            }
            ranges.push(range);
            let len = usize::try_from(entry.size())
                .ok()
                .filter(|&len| len <= remaining)
                .ok_or_else(|| {
                    limit(
                        "解压后的总大小超过 24 MiB。",
                        "The total uncompressed size exceeds 24 MiB.",
                    )
                    .entry(name)
                })?;
            (name.to_owned(), path, entry.is_dir(), len, entry.crc32())
        };
        if is_dir {
            if len != 0 {
                return Err(invalid_zip("a directory record contains file data").entry(&name));
            }
        } else {
            file_count += 1;
            if file_count > MAX_FILES {
                return Err(limit(
                    "包内最多允许 64 个文件。",
                    "A skin pack may contain up to 64 files.",
                ));
            }
            if !matches!(
                extension(&path).as_str(),
                "json" | "png" | "jpg" | "jpeg" | "webp" | "svg"
            ) {
                return Err(SkinPackError::new(
                    SkinPackErrorKind::UnsupportedEntry,
                    "仅接受 .json、.png、.webp、.jpg、.jpeg、.svg 文件。",
                    "Use only .json, .png, .webp, .jpg, .jpeg or .svg files.",
                )
                .entry(&name));
            }
        }
        let entry = archive
            .by_index(index)
            .map_err(|error| invalid_zip(error).entry(&name))?;
        let mut contents = Vec::new();
        entry
            .take(len as u64 + 1)
            .read_to_end(&mut contents)
            .map_err(|error| invalid_zip(error).entry(&name))?;
        if contents.len() != len || crc32fast::hash(&contents) != crc {
            return Err(invalid_zip("size or checksum differs from the directory").entry(&name));
        }
        remaining -= len;
        if !is_dir {
            entries.insert(path, contents);
        }
    }
    Ok(entries)
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn manifest_error() -> SkinPackError {
    SkinPackError::new(
        SkinPackErrorKind::InvalidManifest,
        "请修正 skin.json 的字段值或 JSON 格式。",
        "Correct the field value or JSON syntax in skin.json.",
    )
    .entry(MANIFEST_FILE)
}

fn text_entry<'a>(
    path: &str,
    bytes: &'a [u8],
    kind: SkinPackErrorKind,
) -> Result<&'a str, SkinPackError> {
    std::str::from_utf8(bytes).map_err(|error| {
        let prefix = std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap();
        SkinPackError::new(kind, "文件必须使用 UTF-8 编码。", "The file must be UTF-8.")
            .entry(path)
            .offset(prefix, prefix.len())
    })
}

fn json_error(error: serde_json::Error) -> SkinPackError {
    manifest_error()
        .location(error.line(), error.column())
        .detail(error)
}

fn raw_json_value<'a>(source: &'a str, path: &[&str]) -> Option<&'a str> {
    let mut value: &RawValue = serde_json::from_str(source).ok()?;
    for segment in path {
        let json = value.get();
        value = if json.starts_with('[') {
            let index: usize = segment.parse().ok()?;
            *serde_json::from_str::<Vec<&RawValue>>(json)
                .ok()?
                .get(index)?
        } else {
            *serde_json::from_str::<HashMap<String, &RawValue>>(json)
                .ok()?
                .get(*segment)?
        };
    }
    Some(value.get())
}

fn locate_json_value(error: SkinPackError, source: &str, path: &[&str]) -> SkinPackError {
    match raw_json_value(source, path) {
        Some(value) => error.offset(source, value.as_ptr() as usize - source.as_ptr() as usize),
        None => error,
    }
}

fn read_manifest(source: &str) -> Result<SkinManifest, SkinPackError> {
    let root = source.trim_start();
    if !root.starts_with('{') {
        return Err(manifest_error()
            .detail("the manifest must be a JSON object")
            .offset(source, source.len() - root.len()));
    }
    let mut manifest: SkinManifest =
        serde_json::from_str(source).map_err(|error| extension_json_error(source, error))?;
    if manifest.schema != SKIN_SCHEMA {
        return Err(locate_json_value(
            manifest_error()
                .field("schema")
                .detail("expected matou-skin/v2"),
            source,
            &["schema"],
        ));
    }
    if manifest.name.trim().is_empty() {
        return Err(locate_json_value(
            manifest_error()
                .field("name")
                .detail("name must not be blank"),
            source,
            &["name"],
        ));
    }
    if let Some(id) = manifest.id.as_deref().filter(|id| !is_valid_skin_id(id)) {
        return Err(locate_json_value(
            invalid_id(id).entry(MANIFEST_FILE).field("id"),
            source,
            &["id"],
        ));
    }

    // Deserialize once more only when a whitelisted override needs validation.
    // Use the same typed fields for base values and overrides.
    let mut zones = None;
    for (path, value) in &manifest.overrides {
        if let Some(parts) = override_parts(path) {
            let mut patch = Value::Null;
            set_json_path(&mut patch, &parts, value.clone());
            serde_json::from_value::<SkinZones>(patch).map_err(|error| {
                locate_json_value(
                    manifest_error().field(path).detail(error),
                    source,
                    &["overrides", path],
                )
            })?;
            let zones = zones.get_or_insert_with(|| serde_json::to_value(&manifest.zones).unwrap());
            set_json_path(zones, &parts, value.clone());
        }
    }
    if let Some(zones) = zones {
        manifest.zones = serde_json::from_value(zones).map_err(json_error)?;
    }
    Ok(manifest)
}

// Keep serde's source location for general JSON errors. Add the slot and
// index for malformed relative dimensions and focal coordinates.
fn extension_json_error(source: &str, error: serde_json::Error) -> SkinPackError {
    let original = json_error(error);
    let Ok(root) = serde_json::from_str::<Value>(source) else {
        return original;
    };
    for &slot in ExtendedLayersSpec::SLOTS {
        let Some(layers) = root["extensions"]["layers"][slot].as_array() else {
            continue;
        };
        for (index, layer) in layers.iter().enumerate() {
            for (field, result) in [
                (
                    "width",
                    serde_json::from_value::<Option<LayerDimension>>(layer["width"].clone())
                        .map(|_| ()),
                ),
                (
                    "height",
                    serde_json::from_value::<Option<LayerDimension>>(layer["height"].clone())
                        .map(|_| ()),
                ),
                (
                    "focal_point",
                    serde_json::from_value::<Option<[f32; 2]>>(layer["focal_point"].clone())
                        .map(|_| ()),
                ),
            ] {
                if let Err(error) = result {
                    return manifest_field_error(
                        source,
                        &["extensions", "layers", slot, &index.to_string(), field],
                        error,
                    );
                }
            }
        }
    }
    original
}

fn manifest_field_error(source: &str, path: &[&str], detail: impl fmt::Display) -> SkinPackError {
    locate_json_value(
        manifest_error().field(&path.join(".")).detail(detail),
        source,
        path,
    )
}

fn override_parts(path: &str) -> Option<Vec<&str>> {
    OVERRIDE_PATHS
        .contains(&path)
        .then(|| path.split('.').skip(1).collect())
}

fn set_json_path(value: &mut Value, parts: &[&str], new_value: Value) {
    let mut target = value;
    for part in parts {
        if !target.is_object() {
            *target = Value::Object(serde_json::Map::new());
        }
        target = target
            .as_object_mut()
            .unwrap()
            .entry(*part)
            .or_insert(Value::Null);
    }
    *target = new_value;
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 33 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR") {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((width, height))
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut remaining = bytes.strip_prefix(b"\xff\xd8")?;
    loop {
        remaining = remaining.strip_prefix(b"\xff")?;
        while let Some(rest) = remaining.strip_prefix(b"\xff") {
            remaining = rest;
        }
        let (marker, rest) = remaining.split_first()?;
        if matches!(marker, 0x00 | 0xd0..=0xda) {
            return None;
        }
        if *marker == 0x01 {
            remaining = rest;
            continue;
        }
        let size = u16::from_be_bytes(*rest.first_chunk()?) as usize;
        let segment = rest.get(2..size)?;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let components = *segment.get(5)? as usize;
            if components == 0 || segment.len() != 6 + 3 * components {
                return None;
            }
            let height = u16::from_be_bytes(segment[1..3].try_into().ok()?);
            let width = u16::from_be_bytes(segment[3..5].try_into().ok()?);
            return Some((width.into(), height.into()));
        }
        remaining = rest.get(size..)?;
    }
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(b"RIFF") || bytes.get(8..12)? != b"WEBP" {
        return None;
    }
    let size = (le32(bytes, 4)? as usize).checked_add(8)?;
    let chunk_size = le32(bytes, 16)? as usize;
    let end = 20usize
        .checked_add(chunk_size)?
        .checked_add(chunk_size % 2)?;
    if size > bytes.len() || end > size {
        return None;
    }
    let data = bytes.get(20..20 + chunk_size)?;
    match bytes.get(12..16)? {
        b"VP8 " if data.first()? & 1 == 0 && data.get(3..6)? == b"\x9d\x01\x2a" => Some((
            (le16(data, 6)? & 0x3fff).into(),
            (le16(data, 8)? & 0x3fff).into(),
        )),
        b"VP8L" if data.first() == Some(&0x2f) => {
            let packed = le32(data, 1)?;
            (packed >> 29 == 0).then_some(((packed & 0x3fff) + 1, ((packed >> 14) & 0x3fff) + 1))
        }
        b"VP8X" if data.len() == 10 => {
            let width = u32::from_le_bytes([data[4], data[5], data[6], 0]) + 1;
            let height = u32::from_le_bytes([data[7], data[8], data[9], 0]) + 1;
            Some((width, height))
        }
        _ => None,
    }
}

fn svg_error() -> SkinPackError {
    SkinPackError::new(
        SkinPackErrorKind::UnsafeSvg,
        "SVG 必须是静态离线图形，使用包内图形文件与 SVG 内部片段引用。",
        "Use a static, offline SVG with local fragment references and separate image files.",
    )
}

fn svg_local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn svg_name_length(input: &str) -> usize {
    input
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b':' | b'.'))
        .count()
}

fn svg_fragment(value: &str) -> bool {
    value.trim().strip_prefix('#').is_some_and(|id| {
        !id.is_empty()
            && !id.chars().any(|c| {
                c.is_whitespace()
                    || c.is_control()
                    || matches!(c, '\'' | '"' | ')' | '(' | '<' | '>')
            })
    })
}

/// Predefined XML characters and numeric character references are decoded
/// before examining any attribute or stylesheet for resource references.
fn decode_xml(value: &str) -> Option<std::borrow::Cow<'_, str>> {
    let Some(first) = value.find('&') else {
        return Some(value.into());
    };
    let mut output = value[..first].to_owned();
    let mut remaining = &value[first..];
    while let Some(reference) = remaining.strip_prefix('&') {
        let (entity, tail) = reference.split_once(';')?;
        let resolved = match entity {
            "amp" => '&',
            "apos" => '\'',
            "quot" => '"',
            "lt" => '<',
            "gt" => '>',
            _ => {
                let (digits, radix) = if let Some(hex) = entity.strip_prefix("#x") {
                    (hex, 16)
                } else {
                    (entity.strip_prefix('#')?, 10)
                };
                if digits.len() > 16 || !digits.chars().all(|c| c.is_digit(radix)) {
                    return None;
                }
                char::from_u32(u32::from_str_radix(digits, radix).ok()?)?
            }
        };
        if resolved.is_control() && !matches!(resolved, '\t' | '\r' | '\n') {
            return None;
        }
        output.push(resolved);
        let next = tail.find('&').unwrap_or(tail.len());
        output.push_str(&tail[..next]);
        remaining = &tail[next..];
    }
    Some(output.into())
}

fn safe_svg_value(value: &str, css: bool) -> bool {
    let lower = value.to_ascii_lowercase();
    if ["http://", "https://", "file://", "javascript:", "data:"]
        .iter()
        .any(|scheme| lower.contains(scheme))
    {
        return false;
    }
    if css && (lower.contains(['\\', '@']) || lower.contains("/*")) {
        return false;
    }
    let mut rest = lower.as_str();
    while let Some((_, after_url)) = rest.split_once("url") {
        rest = after_url;
        if let Some(argument) = after_url.trim_start().strip_prefix('(') {
            let Some((target, after)) = argument.split_once(')') else {
                return false;
            };
            let target = target.trim();
            let target = target
                .strip_prefix('"')
                .and_then(|target| target.strip_suffix('"'))
                .or_else(|| {
                    target
                        .strip_prefix('\'')
                        .and_then(|target| target.strip_suffix('\''))
                })
                .unwrap_or(target);
            if !svg_fragment(target) {
                return false;
            }
            rest = after;
        }
    }
    true
}

fn safe_svg_attribute(name: &str, value: &str) -> bool {
    if name == "xmlns" || name.starts_with("xmlns:") {
        return matches!(
            value,
            "http://www.w3.org/2000/svg"
                | "http://www.w3.org/1999/xlink"
                | "http://www.w3.org/XML/1998/namespace"
        );
    }
    let local = svg_local_name(name).to_ascii_lowercase();
    if local
        .strip_prefix("on")
        .is_some_and(|suffix| suffix.starts_with(|c: char| c.is_ascii_alphabetic()))
        || matches!(local.as_str(), "base" | "src")
    {
        return false;
    }
    if local == "href" {
        return svg_fragment(value) && safe_svg_value(value, false);
    }
    // Presentation attributes are CSS values too, including fill/stroke/filter.
    safe_svg_value(value, true)
}

fn svg_tag_attributes(
    mut tail: &str,
    mut check: impl FnMut(&str, &str) -> bool,
) -> Option<(&str, bool)> {
    let mut names = HashSet::new();
    loop {
        let tag_end = tail.trim_start();
        if let Some(rest) = tag_end.strip_prefix("/>") {
            return Some((rest, true));
        }
        if let Some(rest) = tag_end.strip_prefix('>') {
            return Some((rest, false));
        }
        if tag_end.len() == tail.len() {
            return None;
        }
        let (name, after_name) = tag_end.split_at(svg_name_length(tag_end));
        if name.is_empty() || !names.insert(name) {
            return None;
        }
        let value = after_name.trim_start().strip_prefix('=')?.trim_start();
        let quote = value.chars().next().filter(|c| matches!(*c, '\'' | '"'))?;
        let (value, rest) = value[1..].split_once(quote)?;
        if value.contains('<') || !check(name, &decode_xml(value)?) {
            return None;
        }
        tail = rest;
    }
}

fn validate_svg(path: &str, bytes: &[u8]) -> Result<(), SkinPackError> {
    const MAX_ELEMENTS: usize = 4096;
    const MAX_DEPTH: usize = 64;
    const MAX_GEOMETRY_BYTES: usize = 256 * 1024;

    let source = text_entry(path, bytes, SkinPackErrorKind::UnsafeSvg)?;
    let mut remaining = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut stack: Vec<&str> = Vec::new();
    let mut elements = 0;
    let mut geometry_bytes = 0;
    let mut stylesheet = String::new();
    let mut root_seen = false;
    while !remaining.is_empty() {
        let (text, markup) = remaining.split_at(remaining.find('<').unwrap_or(remaining.len()));
        let error_at = |offset| svg_error().entry(path).offset(source, offset);
        let offset = source.len() - markup.len();
        let in_style = stack
            .last()
            .is_some_and(|name| svg_local_name(name).eq_ignore_ascii_case("style"));
        if stack.is_empty() && !text.trim().is_empty() {
            return Err(error_at(source.len() - remaining.len()).detail("misplaced SVG text"));
        }
        if in_style {
            let text = decode_xml(text)
                .ok_or_else(|| error_at(offset).detail("invalid SVG stylesheet entity"))?;
            stylesheet.push_str(&text);
        }

        if markup.is_empty() {
            break;
        }
        if let Some(comment) = markup.strip_prefix("<!--") {
            let (comment, rest) = comment.split_once("-->").ok_or_else(|| error_at(offset))?;
            if comment.contains("--") || in_style {
                return Err(error_at(offset).detail("invalid SVG or stylesheet comment"));
            }
            remaining = rest;
            continue;
        }
        if let Some(cdata) = markup.strip_prefix("<![CDATA[") {
            let (value, rest) = cdata.split_once("]]>").ok_or_else(|| error_at(offset))?;
            if stack.is_empty() {
                return Err(error_at(offset).detail("misplaced SVG character data"));
            }
            if in_style {
                stylesheet.push_str(value);
            }
            remaining = rest;
            continue;
        }
        if let Some(declaration) = markup
            .strip_prefix("<?xml")
            .filter(|s| s.starts_with(char::is_whitespace))
            && (offset == 0 || &source[..offset] == "\u{feff}")
        {
            remaining = declaration
                .split_once("?>")
                .ok_or_else(|| error_at(offset))?
                .1;
            continue;
        }
        if markup.starts_with("<!") || markup.starts_with("<?") {
            return Err(error_at(offset)
                .detail("DOCTYPE, entities and processing instructions are prohibited"));
        }
        if let Some(closing) = markup.strip_prefix("</") {
            let (name, tail) = closing.split_at(svg_name_length(closing));
            if stack.pop() != Some(name) {
                return Err(error_at(offset).detail("mismatched SVG closing tag"));
            }
            if in_style {
                if !safe_svg_value(&stylesheet, true) {
                    return Err(error_at(offset).detail("unsafe SVG stylesheet"));
                }
                stylesheet.clear();
            }
            remaining = tail
                .trim_start()
                .strip_prefix('>')
                .ok_or_else(|| error_at(offset))?;
            continue;
        }

        let (name, tail) = markup[1..].split_at(svg_name_length(&markup[1..]));
        let local = svg_local_name(name).to_ascii_lowercase();
        if name.is_empty()
            || in_style
            || matches!(
                local.as_str(),
                "script"
                    | "foreignobject"
                    | "animate"
                    | "animatecolor"
                    | "animatemotion"
                    | "animatetransform"
                    | "set"
            )
        {
            return Err(error_at(offset).detail("unsafe SVG element"));
        }
        if stack.is_empty() {
            if root_seen || local != "svg" {
                return Err(error_at(offset).detail("expected a single SVG root"));
            }
            root_seen = true;
        }
        elements += 1;
        let (rest, closed) = svg_tag_attributes(tail, |name, value| {
            if matches!(svg_local_name(name), "d" | "points") {
                geometry_bytes += value.len();
            }
            safe_svg_attribute(name, value)
        })
        .ok_or_else(|| error_at(offset).detail("unsafe or malformed SVG attribute"))?;
        if elements > MAX_ELEMENTS
            || stack.len() >= MAX_DEPTH
            || geometry_bytes > MAX_GEOMETRY_BYTES
        {
            return Err(error_at(offset).detail("SVG geometry is too complex"));
        }
        if !closed {
            stack.push(name);
        }
        remaining = rest;
    }
    if !root_seen || !stack.is_empty() {
        return Err(svg_error()
            .entry(path)
            .offset(source, source.len())
            .detail("incomplete SVG"));
    }
    Ok(())
}

fn validate_assets(assets: &HashMap<String, Vec<u8>>) -> Result<Vec<AssetStatus>, SkinPackError> {
    let mut entries: Vec<_> = assets.iter().collect();
    entries.sort_unstable_by_key(|(path, _)| *path);
    let mut total_pixels = 0;
    let mut statuses = Vec::with_capacity(entries.len());
    for (path, bytes) in entries {
        let dimensions = match extension(path).as_str() {
            "svg" => {
                validate_svg(path, bytes)?;
                None
            }
            "json" => None,
            ext => {
                let size = match ext {
                    "png" => png_dimensions(bytes),
                    "jpg" | "jpeg" => jpeg_dimensions(bytes),
                    "webp" => webp_dimensions(bytes),
                    _ => None,
                };
                let (width, height) = size.filter(|&(w, h)| w > 0 && h > 0).ok_or_else(|| {
                    SkinPackError::new(
                        SkinPackErrorKind::InvalidBitmap,
                        "无法读取位图尺寸，请重新导出原图。",
                        "Could not read bitmap dimensions. Export the image again.",
                    )
                    .entry(path)
                })?;
                if width > MAX_BITMAP_DIMENSION || height > MAX_BITMAP_DIMENSION {
                    return Err(limit(
                        "单张位图不得超过 2560 × 2560 像素。",
                        "A single bitmap may not exceed 2560 × 2560 pixels.",
                    )
                    .entry(path)
                    .detail(format!("{width} × {height}")));
                }
                total_pixels += u64::from(width) * u64::from(height);
                if total_pixels > MAX_BITMAP_PIXELS {
                    return Err(limit(
                        "整包位图总像素不得超过 12,000,000。",
                        "The pack exceeds the total bitmap budget of 12,000,000 pixels.",
                    )
                    .entry(path)
                    .detail(total_pixels));
                }
                Some((width, height))
            }
        };
        statuses.push(AssetStatus {
            path: path.clone(),
            bytes: bytes.len(),
            dimensions,
        });
    }
    Ok(statuses)
}

fn validate_decoration_src(
    source: &str,
    field: &[&str],
    src: &mut String,
    assets: &HashMap<String, Vec<u8>>,
) -> Result<(), SkinPackError> {
    let path = normalize_archive_path(src).filter(|path| {
        assets.contains_key(path)
            && matches!(
                extension(path).as_str(),
                "png" | "webp" | "jpg" | "jpeg" | "svg"
            )
    });
    let Some(path) = path else {
        return Err(locate_json_value(
            SkinPackError::new(
                SkinPackErrorKind::InvalidAssetReference,
                "装饰的 src 必须指向包内存在的位图或 SVG，路径大小写须一致。",
                "A decoration src must point to a bitmap or SVG in the pack, with matching case.",
            )
            .entry(MANIFEST_FILE)
            .field(&field.join("."))
            .detail(src),
            source,
            field,
        ));
    };
    *src = path;
    Ok(())
}

fn validate_decorations(
    source: &str,
    decorations: &mut SkinDecorations,
    assets: &HashMap<String, Vec<u8>>,
) -> Result<(), SkinPackError> {
    let check = |zone: &str, index: usize, src: &mut String| {
        validate_decoration_src(
            source,
            &["decorations", zone, &index.to_string(), "src"],
            src,
            assets,
        )
    };
    let check_layer = |zone: &str, index: usize, layer: &DecorationLayerSpec| {
        let valid_ratio = |value: f32| (0.0..=1.0).contains(&value);
        let field = if layer.opacity.is_some_and(|value| !valid_ratio(value)) {
            Some("opacity")
        } else if layer.fade_bottom.is_some_and(|fade| {
            !valid_ratio(fade.start) || !valid_ratio(fade.end) || fade.start >= fade.end
        }) {
            Some("fade_bottom")
        } else if layer.tint.is_some_and(|tint| !valid_ratio(tint.strength)) {
            Some("tint")
        } else {
            None
        };
        if let Some(field) = field {
            return Err(locate_json_value(manifest_error()
                .field(&format!("decorations.{zone}.{index}.{field}"))
                .detail("opacity, tint strength and fade endpoints must be between 0 and 1, with fade start < end"), source, &["decorations", zone, &index.to_string(), field]));
        }
        Ok(())
    };
    // Source paths are validated with the same normalization as the ZIP keys.
    for (zone, layers) in [
        ("sidebar", decorations.sidebar.as_mut_slice()),
        ("canvas", decorations.canvas.as_mut_slice()),
    ] {
        for (index, layer) in layers.iter_mut().enumerate() {
            check(zone, index, &mut layer.src)?;
            check_layer(zone, index, layer)?;
        }
    }
    for (index, layer) in decorations.notification_drawer.iter_mut().enumerate() {
        check("notification_drawer", index, &mut layer.layer.src)?;
        check_layer("notification_drawer", index, &layer.layer)?;
    }
    for (zone, decals) in [
        (
            "topbar",
            decorations
                .topbar
                .iter_mut()
                .map(|d| (&mut d.src, d.opacity))
                .collect::<Vec<_>>(),
        ),
        (
            "settings_header",
            decorations
                .settings_header
                .iter_mut()
                .map(|d| (&mut d.src, d.opacity))
                .collect(),
        ),
    ] {
        for (index, (src, opacity)) in decals.into_iter().enumerate() {
            check(zone, index, src)?;
            if opacity.is_some_and(|value| !(0.0..=1.0).contains(&value)) {
                return Err(locate_json_value(
                    manifest_error()
                        .field(&format!("decorations.{zone}.{index}.opacity"))
                        .detail("opacity must be between 0 and 1"),
                    source,
                    &["decorations", zone, &index.to_string(), "opacity"],
                ));
            }
        }
    }
    Ok(())
}

fn validate_extensions(
    source: &str,
    manifest: &mut SkinManifest,
    assets: &HashMap<String, Vec<u8>>,
) -> Result<(), SkinPackError> {
    let nonnegative = |value: f32| value.is_finite() && value >= 0.;
    let ratio = |value: f32| (0.0..=1.0).contains(&value);
    if let Some(tokens) = &manifest.tokens {
        for (field, value) in [
            ("radius_sm", tokens.radius_sm),
            ("radius_md", tokens.radius_md),
            ("radius_lg", tokens.radius_lg),
        ] {
            if value.is_some_and(|value| !nonnegative(value)) {
                return Err(manifest_field_error(
                    source,
                    &["tokens", field],
                    "expected a finite, nonnegative radius",
                ));
            }
        }
    }
    if let Some(frame) = &manifest.zones.notification_drawer.frame
        && frame
            .corner_radius
            .is_some_and(|radius| !nonnegative(radius))
    {
        const FIELD: &str = "zones.notification_drawer.frame.corner_radius";
        let path: Vec<_> = if manifest.overrides.contains_key(FIELD) {
            vec!["overrides", FIELD]
        } else {
            FIELD.split('.').collect()
        };
        return Err(manifest_field_error(
            source,
            &path,
            "expected a finite, nonnegative radius",
        ));
    }

    for (slot, layers) in manifest.extensions.layers.slots_mut() {
        for (index, layer) in layers.iter_mut().enumerate() {
            let index = index.to_string();
            let path = ["extensions", "layers", slot, &index];
            let error = |suffix: &[&str], detail| {
                manifest_field_error(source, &[path.as_slice(), suffix].concat(), detail)
            };
            validate_decoration_src(
                source,
                &[path.as_slice(), &["src"]].concat(),
                &mut layer.src,
                assets,
            )?;
            for (field, invalid, detail) in [
                (
                    "scale",
                    layer
                        .scale
                        .is_some_and(|value| !value.is_finite() || value <= 0.),
                    "expected a finite positive scale",
                ),
                (
                    "offset",
                    layer
                        .offset
                        .is_some_and(|offset| offset.iter().any(|value| !value.is_finite())),
                    "expected two finite offsets",
                ),
                (
                    "opacity",
                    layer.opacity.is_some_and(|value| !ratio(value)),
                    "expected an opacity between 0 and 1",
                ),
                (
                    "focal_point",
                    layer
                        .focal_point
                        .is_some_and(|point| !point.into_iter().all(ratio)),
                    "expected two coordinates between 0 and 1",
                ),
                (
                    "min_free_width",
                    layer
                        .min_free_width
                        .is_some_and(|value| !nonnegative(value)),
                    "expected a finite nonnegative width",
                ),
                (
                    "margin_right",
                    layer.margin_right.is_some_and(|value| !nonnegative(value)),
                    "expected a finite nonnegative margin",
                ),
            ] {
                if invalid {
                    return Err(error(&[field], detail));
                }
            }
            if layer.tint.is_some_and(|tint| !ratio(tint.strength)) {
                return Err(error(
                    &["tint", "strength"],
                    "expected a tint strength between 0 and 1",
                ));
            }
            let fade = layer.fade.unwrap_or_default();
            for (field, value) in [
                (&["fade", "top"][..], fade.top),
                (&["fade", "bottom"], fade.bottom),
                (&["fade", "left"], fade.left),
                (&["fade", "right"], fade.right),
                (&["fade_bottom"], layer.fade_bottom),
            ] {
                if value.is_some_and(|fade| {
                    !ratio(fade.start) || !ratio(fade.end) || fade.start >= fade.end
                }) {
                    return Err(error(field, "expected 0 ≤ start < end ≤ 1"));
                }
            }
        }
    }
    Ok(())
}

pub fn parse_and_validate_skin_pack(
    id_hint: &str,
    bytes: &[u8],
) -> Result<ValidatedSkinPack, SkinPackError> {
    if !is_valid_skin_id(id_hint) {
        return Err(invalid_id(id_hint));
    }
    let mut assets = read_entries(bytes)?;
    let uncompressed_bytes = assets.values().map(Vec::len).sum();
    let source_bytes = assets.remove(MANIFEST_FILE).ok_or_else(|| {
        SkinPackError::new(
            SkinPackErrorKind::MissingManifest,
            "请在 ZIP 根目录放置 skin.json。",
            "Place skin.json at the root of the ZIP archive.",
        )
        .entry(MANIFEST_FILE)
    })?;
    let source = text_entry(
        MANIFEST_FILE,
        &source_bytes,
        SkinPackErrorKind::InvalidManifest,
    )?;
    let mut manifest = read_manifest(source)?;
    validate_extensions(source, &mut manifest, &assets)?;
    let asset_statuses = validate_assets(&assets).map_err(|error| {
        if let Some(path) = &error.entry {
            for (slot, layers) in manifest.extensions.layers.slots() {
                if let Some(index) = layers.iter().position(|layer| &layer.src == path) {
                    return error.field(&format!("extensions.layers.{slot}.{index}.src"));
                }
            }
        }
        error
    })?;
    validate_decorations(source, &mut manifest.decorations, &assets)?;
    let audit = SkinAuditReport {
        security_ok: true,
        uncompressed_bytes,
        zone_coverage: manifest.zones.coverage(),
        contrast_warnings: contrast_pairs(&manifest)
            .iter()
            .filter_map(ContrastPair::warning)
            .collect(),
        stretch_warnings: stretch_warnings(&manifest),
        unknown_override_paths: manifest
            .overrides
            .keys()
            .filter(|path| !OVERRIDE_PATHS.contains(&path.as_str()))
            .cloned()
            .collect(),
        asset_statuses,
    };
    Ok(ValidatedSkinPack {
        id: id_hint.into(),
        manifest,
        assets,
        raw_zip_bytes: bytes.to_vec(),
        audit,
    })
}

fn stretch_warnings(manifest: &SkinManifest) -> Vec<String> {
    fn append(
        warnings: &mut Vec<String>,
        path: &str,
        fits: impl IntoIterator<Item = Option<DecorationFit>>,
    ) {
        for (index, fit) in fits.into_iter().enumerate() {
            if fit == Some(DecorationFit::Fill) {
                warnings.push(format!("{path}[{index}]"));
            }
        }
    }

    let mut warnings = Vec::new();
    for (slot, layers) in [
        ("sidebar", &manifest.decorations.sidebar),
        ("canvas", &manifest.decorations.canvas),
    ] {
        append(
            &mut warnings,
            &format!("decorations.{slot}"),
            layers.iter().map(|layer| layer.fit),
        );
    }
    append(
        &mut warnings,
        "decorations.notification_drawer",
        manifest
            .decorations
            .notification_drawer
            .iter()
            .map(|layer| layer.layer.fit),
    );
    for (slot, layers) in manifest.extensions.layers.slots() {
        append(
            &mut warnings,
            &format!("extensions.layers.{slot}"),
            layers.iter().map(|layer| layer.fit),
        );
    }
    warnings
}

const BLACK: u32 = 0x000000ff;
const WHITE: u32 = 0xffffffff;

fn interpolate(from: u32, to: u32, fraction: f64) -> u32 {
    let from = from.to_be_bytes();
    let to = to.to_be_bytes();
    u32::from_be_bytes(std::array::from_fn(|i| {
        (f64::from(from[i]) * (1.0 - fraction) + f64::from(to[i]) * fraction).round() as u8
    }))
}

fn composite(foreground: u32, opaque_background: u32) -> u32 {
    let alpha = f64::from(foreground as u8) / 255.0;
    interpolate(opaque_background, foreground | 0xff, alpha)
}

/// WCAG 2 relative luminance of the RGB channels of an opaque sRGB color.
pub fn relative_luminance(color: u32) -> f64 {
    let linear = |channel: u8| {
        let srgb = f64::from(channel) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    };
    let [r, g, b, _] = color.to_be_bytes();
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// The background must be opaque. Translucent text is composited before measuring.
pub fn contrast_ratio(foreground: u32, opaque_background: u32) -> f64 {
    let a = relative_luminance(composite(foreground, opaque_background));
    let b = relative_luminance(opaque_background);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Defaults used by the desktop's custom skin resolver and by local preflight.
pub const CUSTOM_TERMINAL_BG: u32 = 0xfcfcfdff;
pub const CUSTOM_SIDEBAR_BG: u32 = 0xf2f2f5ff;

pub fn custom_terminal_ink(background: u32) -> u32 {
    if relative_luminance(background) < 0.179 {
        0xfafafaff
    } else {
        0x2f3547ff
    }
}

pub fn custom_surface_ink(background: u32) -> u32 {
    if relative_luminance(background) < 0.179 {
        WHITE
    } else {
        0x15171bff
    }
}

/// Check the representative painted colors. The import audit separately
/// recommends 4.5:1 and inspects gradients and legacy fallbacks more broadly.
pub fn check_critical_skin_contrast(manifest: &SkinManifest) -> Result<(), SkinPackError> {
    let zones = manifest.effective_zones();
    let fills = &manifest.extensions.fills;

    // Terminal protocol colors are RGB, but still reject invisible authored ink.
    let terminal_bg = zones.terminal.background.unwrap_or(CUSTOM_TERMINAL_BG) | 0xff;
    let terminal_ink = zones
        .terminal
        .foreground
        .unwrap_or_else(|| custom_terminal_ink(terminal_bg));
    let terminal_fill = fills
        .terminal_bg
        .as_ref()
        .map_or(terminal_bg, |fill| composite(fill.sample(0.5), terminal_bg));

    // Foreground fallbacks are derived from the legacy base colors, just as in
    // the desktop. A fill extension can change the surface behind those colors.
    let topbar_base = zones.topbar.background.unwrap_or(WHITE);
    let topbar_ink = zones
        .topbar
        .text
        .unwrap_or_else(|| custom_surface_ink(composite(topbar_base, WHITE)));
    let topbar_icon = zones
        .topbar
        .icon
        .or(zones.topbar.muted)
        .unwrap_or_else(|| interpolate(composite(topbar_base, WHITE), topbar_ink, 0.72));
    let canvas_bg = zones
        .canvas
        .background
        .as_ref()
        .map_or(0xf7f8faff, |fill| composite(fill.sample(0.5), WHITE));
    let topbar_bg = composite(
        fills
            .topbar_bg
            .as_ref()
            .map_or(topbar_base, |fill| fill.sample(0.5)),
        canvas_bg,
    );
    let window_ink = zones.topbar.window_controls_fg.unwrap_or(topbar_ink);

    let sidebar_bg = zones
        .sidebar
        .background
        .as_ref()
        .map_or(CUSTOM_SIDEBAR_BG, |fill| composite(fill.sample(0.5), WHITE));
    let sidebar_ink = zones
        .sidebar
        .text
        .unwrap_or_else(|| custom_surface_ink(sidebar_bg));

    let settings_base = zones.settings.background.unwrap_or(WHITE);
    let popup_base = composite(settings_base, WHITE);
    let popover_bg = composite(
        zones
            .popover
            .background
            .or(zones.settings.card_bg)
            .unwrap_or(settings_base),
        popup_base,
    );
    let popover_ink = zones
        .popover
        .text
        .unwrap_or_else(|| custom_surface_ink(popover_bg));

    let mut failures = Vec::new();
    let checks = [
        ("zones.terminal.foreground", terminal_ink, terminal_bg),
        ("zones.topbar.text", topbar_ink, topbar_bg),
        ("zones.topbar.icon", topbar_icon, topbar_bg),
        ("zones.topbar.window_controls_fg", window_ink, topbar_bg),
        ("zones.sidebar.text", sidebar_ink, sidebar_bg),
        ("zones.popover.text", popover_ink, popover_bg),
    ];
    let terminal_extension = (terminal_fill != terminal_bg).then_some((
        "zones.terminal.foreground / extensions.fills.terminal_bg",
        terminal_ink,
        terminal_fill,
    ));
    for (field, ink, background) in checks.into_iter().chain(terminal_extension) {
        let ratio = contrast_ratio(ink, background);
        if ratio < MIN_CRITICAL_CONTRAST {
            failures.push((field, ratio));
        }
    }
    let Some(&(field, _)) = failures.first() else {
        return Ok(());
    };
    let detail = failures
        .iter()
        .map(|(field, ratio)| format!("{field} {ratio:.2}:1"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(SkinPackError::new(
        SkinPackErrorKind::UnreadableSurface,
        "关键区域不可读，最低对比度要求为 2.0:1。",
        "An essential surface is unreadable. Minimum contrast is 2.0:1.",
    )
    .entry(MANIFEST_FILE)
    .field(field)
    .detail(detail))
}

/// An opaque color or the continuous transition between two adjacent stops.
#[derive(Clone, Copy, PartialEq)]
struct BackgroundSpan(u32, u32);

type Background = Vec<BackgroundSpan>;

fn stock_background(light: u32, dark: u32) -> Background {
    vec![BackgroundSpan(light, light), BackgroundSpan(dark, dark)]
}

fn over_color(color: Option<u32>, below: &[BackgroundSpan]) -> Background {
    match color {
        None => below.to_vec(),
        Some(color) if color as u8 == 255 => vec![BackgroundSpan(color, color)],
        Some(color) => below
            .iter()
            .map(|span| BackgroundSpan(composite(color, span.0), composite(color, span.1)))
            .collect(),
    }
}

fn over_fill(fill: Option<&SkinFill>, below: &[BackgroundSpan]) -> Background {
    match fill {
        None => below.to_vec(),
        Some(SkinFill::Solid(color)) => over_color(Some(*color), below),
        Some(SkinFill::LinearGradient { stops, .. }) => {
            let mut spans = Vec::new();
            for &BackgroundSpan(base, _) in below {
                for stops in stops.windows(2) {
                    let [(first, pos0), (last, pos1)] = stops else {
                        unreachable!()
                    };
                    let (first, last) = (composite(*first, base), composite(*last, base));
                    if pos0 == pos1 {
                        spans.extend([BackgroundSpan(first, first), BackgroundSpan(last, last)]);
                    } else {
                        spans.push(BackgroundSpan(first, last));
                    }
                }
            }
            spans
        }
    }
}

// A translucent gradient can expose either end of an underlying gradient.
fn over_extended_fill(fill: &SkinFill, below: &[BackgroundSpan]) -> Background {
    let mut backgrounds = over_fill(Some(fill), below);
    if matches!(fill, SkinFill::LinearGradient { stops, .. } if stops.iter().any(|(color, _)| (*color as u8) < 255))
    {
        let far_ends: Vec<_> = below
            .iter()
            .filter_map(|&BackgroundSpan(start, end)| {
                (start != end).then_some(BackgroundSpan(end, end))
            })
            .collect();
        backgrounds.extend(over_fill(Some(fill), &far_ends));
    }
    backgrounds
}

#[derive(Clone, Copy)]
struct ContrastSample {
    background: u32,
    ratio: f64,
}

struct ContrastPair {
    path: &'static str,
    foreground: u32,
    backgrounds: Background,
}

impl ContrastPair {
    fn worst(&self, foreground: u32) -> ContrastSample {
        let mut worst = ContrastSample {
            background: BLACK,
            ratio: f64::INFINITY,
        };
        for &BackgroundSpan(start, end) in &self.backgrounds {
            let steps = if start == end { 0 } else { 16 };
            let mut previous = None;
            for step in 0..=steps {
                let t = f64::from(step) / f64::from(steps.max(1));
                let bg = interpolate(start, end, t);
                let ratio = contrast_ratio(foreground, bg);
                if ratio < worst.ratio {
                    worst = ContrastSample {
                        background: bg,
                        ratio,
                    };
                }
                // A continuous gradient crossing the text luminance contains
                // a low-contrast spot even if both endpoints pass AA.
                let delta = relative_luminance(composite(foreground, bg)) - relative_luminance(bg);
                if let Some((before, previous_delta)) = previous
                    && delta * previous_delta < 0.0
                {
                    let mut lo = before;
                    let mut hi = t;
                    for _ in 0..10 {
                        let mid = (lo + hi) / 2.0;
                        let color = interpolate(start, end, mid);
                        let diff = relative_luminance(composite(foreground, color))
                            - relative_luminance(color);
                        if diff * delta > 0.0 {
                            hi = mid;
                        } else {
                            lo = mid;
                        }
                        let ratio = contrast_ratio(foreground, color);
                        if ratio < worst.ratio {
                            worst = ContrastSample {
                                background: color,
                                ratio,
                            };
                        }
                    }
                }
                previous = Some((t, delta));
            }
        }
        worst
    }

    fn warning(&self) -> Option<ContrastWarning> {
        let sample = self.worst(self.foreground);
        (sample.ratio < MIN_CONTRAST).then_some(ContrastWarning {
            field_path: self.path.into(),
            ratio: sample.ratio,
            background_color: sample.background,
            foreground_color: self.foreground,
            hint_zh: "调整该文字前景与背景的明暗差，或使用一键提亮。",
            hint_en: "Increase the difference between the text and its background, or use Auto Brighten.",
        })
    }
}

fn contrast_pairs(manifest: &SkinManifest) -> Vec<ContrastPair> {
    let zones = manifest.effective_zones();
    let fills = &manifest.extensions.fills;
    let extended = manifest.tokens.is_some() || !fills.is_empty();
    let mut pairs = contrast_pairs_for_zones(&zones, fills, extended);
    if !fills.is_empty() {
        // A zone's explicit ink is shared by both clients. Retain the old
        // fallback's contrast when repairing that ink for an extended fill.
        for legacy in contrast_pairs_for_zones(&manifest.zones, &ExtendedFillsSpec::default(), true)
        {
            if let Some(pair) = pairs.iter_mut().find(|pair| pair.path == legacy.path)
                && pair.backgrounds != legacy.backgrounds
            {
                pair.backgrounds.extend(legacy.backgrounds);
            }
        }
    }
    pairs
}

fn contrast_pairs_for_zones(
    zones: &SkinZones,
    fills: &ExtendedFillsSpec,
    extended: bool,
) -> Vec<ContrastPair> {
    let surface = |fill: Option<&SkinFill>, color, below: &[BackgroundSpan]| {
        fill.map_or_else(
            || over_color(color, below),
            |fill| over_extended_fill(fill, below),
        )
    };
    let window = stock_background(0xffffffff, 0x151515ff);
    let canvas = over_fill(zones.canvas.background.as_ref(), &window);
    let sidebar = over_fill(
        zones.sidebar.background.as_ref(),
        &stock_background(0xf2f2f5ff, 0x1b1f26ff),
    );
    let card_body = surface(fills.card_body_bg.as_ref(), zones.card.body_bg, &canvas);
    let drawer = match &zones.notification_drawer.background {
        Some(fill) => over_fill(Some(fill), &window),
        None => sidebar.clone(),
    };
    let drawer_card = match zones.notification_drawer.card_bg {
        Some(color) => over_color(Some(color), &drawer),
        None => over_color(zones.card.body_bg, &drawer),
    };
    let settings = surface(
        fills.settings_bg.as_ref(),
        zones.settings.background,
        &window,
    );
    let settings_card = over_color(zones.settings.card_bg, &settings);
    let header = surface(
        fills.card_header_bg.as_ref(),
        zones.card.header_bg,
        &card_body,
    );
    let mut pairs = Vec::new();
    let mut add = |path, foreground, backgrounds: Background| {
        if let Some(foreground) = foreground {
            pairs.push(ContrastPair {
                path,
                foreground,
                backgrounds,
            });
        }
    };
    add(
        "zones.terminal.foreground",
        zones.terminal.foreground,
        surface(
            fills.terminal_bg.as_ref(),
            zones.terminal.background,
            &card_body,
        ),
    );
    add(
        "zones.card.title_text",
        zones.card.title_text,
        header.clone(),
    );
    add("zones.sidebar.text", zones.sidebar.text, sidebar);
    add(
        "zones.topbar.text",
        zones.topbar.text,
        surface(fills.topbar_bg.as_ref(), zones.topbar.background, &window),
    );
    if zones.settings.table_header_bg.is_some() || fills.settings_table_header_bg.is_some() {
        add(
            "zones.settings.table_header_text",
            zones.settings.table_header_text,
            surface(
                fills.settings_table_header_bg.as_ref(),
                zones.settings.table_header_bg,
                &settings_card,
            ),
        );
    }
    let mut settings_text_backgrounds = settings.clone();
    for fill in [
        &fills.settings_provider_card_bg,
        &fills.settings_allocation_card_bg,
    ]
    .into_iter()
    .flatten()
    {
        settings_text_backgrounds.extend(over_extended_fill(fill, &settings));
    }
    add(
        "zones.settings.text",
        zones.settings.text,
        settings_text_backgrounds,
    );
    if extended {
        add(
            "zones.settings.nav_text",
            zones.settings.nav_text,
            surface(
                fills.settings_nav_bg.as_ref(),
                zones.settings.nav_bg,
                &settings,
            ),
        );
        add(
            "zones.footer.text",
            zones.footer.text,
            surface(
                fills.footer_bg.as_ref(),
                zones.footer.background.or(zones.card.header_bg),
                &card_body,
            ),
        );
        add(
            "zones.settings.primary_text",
            zones.settings.primary_text,
            over_fill(zones.settings.primary_fill.as_ref(), &settings),
        );
    }
    for (path, text) in [
        (
            "zones.notification_drawer.card_title_text",
            zones.notification_drawer.card_title_text,
        ),
        (
            "zones.notification_drawer.card_body_text",
            zones.notification_drawer.card_body_text,
        ),
        (
            "zones.notification_drawer.card_source_text",
            zones.notification_drawer.card_source_text,
        ),
        (
            "zones.notification_drawer.card_time_text",
            zones.notification_drawer.card_time_text,
        ),
    ] {
        add(path, text, drawer_card.clone());
    }
    if let Some(color) = zones.card.env_pill_bg {
        add(
            "zones.card.env_pill_text",
            zones.card.env_pill_text,
            over_color(Some(color), &header),
        );
    }
    if let Some(color) = zones.card.unread_pill_bg {
        add(
            "zones.card.unread_pill_text",
            zones.card.unread_pill_text,
            over_color(Some(color), &header),
        );
    }
    pairs
}

fn repair_color(pair: &ContrastPair) -> Result<u32, SkinPackError> {
    let extremes = [BLACK, WHITE].map(|color| (color, pair.worst(color).ratio));
    for step in 1..=255 {
        for (extreme, ratio) in extremes {
            if ratio >= REPAIRED_CONTRAST {
                let candidate = interpolate(pair.foreground, extreme, f64::from(step) / 255.0);
                if pair.worst(candidate).ratio >= REPAIRED_CONTRAST {
                    return Ok(candidate);
                }
            }
        }
    }
    let best_extreme = extremes
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    if best_extreme.1 >= MIN_CONTRAST {
        return Ok(best_extreme.0);
    }

    // Discrete backgrounds (for example, hard stops) may have an intermediate
    // luminance that works even when black and white both miss the threshold.
    let best = (1..=254)
        .map(|value| {
            let gray = u32::from_be_bytes([value, value, value, 255]);
            (gray, pair.worst(gray).ratio)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    if best.1 >= MIN_CONTRAST {
        return Ok(best.0);
    }
    let maximum = best.1.max(best_extreme.1);
    let mut error = SkinPackError::new(
        SkinPackErrorKind::ContrastUnrepairable,
        &format!("文字最高可达 {maximum:.2}:1。请让 Agent 调整该区域背景底色，使文字对比度达到 4.5:1。"),
        &format!("Text can reach at most {maximum:.2}:1. Ask the agent to adjust this area’s background to reach 4.5:1."),
    ).entry(MANIFEST_FILE).field(pair.path);
    error.best_contrast_ratio = Some(maximum);
    Err(error)
}

fn original_manifest_bytes(pack: &ValidatedSkinPack) -> Result<Vec<u8>, SkinPackError> {
    let mut archive = open_zip(&pack.raw_zip_bytes)?;
    for index in 0..archive.len() {
        let file = archive.by_index(index).map_err(invalid_zip)?;
        if normalize_archive_path(file.name()).as_deref() == Some(MANIFEST_FILE) {
            let mut bytes = Vec::new();
            file.take(MAX_UNCOMPRESSED_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(invalid_zip)?;
            return Ok(bytes);
        }
    }
    Err(invalid_zip("validated manifest entry is missing"))
}

fn original_manifest(pack: &ValidatedSkinPack) -> Result<Value, SkinPackError> {
    serde_json::from_slice(&original_manifest_bytes(pack)?).map_err(json_error)
}

fn repack(
    pack: &ValidatedSkinPack,
    id: &str,
    manifest: &Value,
) -> Result<ValidatedSkinPack, SkinPackError> {
    let manifest = serde_json::to_vec_pretty(manifest).map_err(json_error)?;
    repack_manifest_bytes(pack, id, &manifest)
}

fn repack_manifest_bytes(
    pack: &ValidatedSkinPack,
    id: &str,
    manifest: &[u8],
) -> Result<ValidatedSkinPack, SkinPackError> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer
        .start_file(MANIFEST_FILE, options)
        .map_err(invalid_zip)?;
    writer.write_all(manifest).map_err(invalid_zip)?;
    let mut archive = open_zip(&pack.raw_zip_bytes)?;
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(invalid_zip)?;
        if normalize_archive_path(file.name()).as_deref() != Some(MANIFEST_FILE) {
            writer.raw_copy_file(file).map_err(invalid_zip)?;
        }
    }
    let bytes = writer.finish().map_err(invalid_zip)?.into_inner();
    parse_and_validate_skin_pack(id, &bytes)
}

pub fn auto_brighten_skin_pack(
    pack: &ValidatedSkinPack,
) -> Result<ValidatedSkinPack, SkinPackError> {
    let mut changes = Vec::new();
    for pair in contrast_pairs(&pack.manifest) {
        if pair.warning().is_some() {
            changes.push((pair.path, repair_color(&pair)?));
        }
    }
    if changes.is_empty() {
        return Ok(pack.clone());
    }
    let mut manifest = original_manifest(pack)?;
    for (path, color) in changes {
        let color = serde_json::to_value(Color(color)).unwrap();
        if pack.manifest.overrides.contains_key(path) {
            manifest["overrides"][path] = color;
        } else {
            let parts: Vec<_> = path.split('.').collect();
            set_json_path(&mut manifest, &parts, color);
        }
    }
    repack(pack, &pack.id, &manifest)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallConflictPolicy {
    Reject,
    Overwrite,
    KeepBoth,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstalledSkinEntry {
    pub id: String,
    pub path: PathBuf,
    pub manifest: Option<SkinManifest>,
    pub audit: Option<SkinAuditReport>,
    pub error: Option<SkinPackError>,
}

impl InstalledSkinEntry {
    pub fn from_result(
        id: String,
        path: PathBuf,
        result: Result<ValidatedSkinPack, SkinPackError>,
    ) -> Self {
        let (manifest, audit, error) = match result {
            Ok(pack) => (Some(pack.manifest), Some(pack.audit), None),
            Err(error) => (None, None, Some(error)),
        };
        Self {
            id,
            path,
            manifest,
            audit,
            error,
        }
    }
}

static SKIN_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn skins_directory(data_root: &Path) -> PathBuf {
    data_root.join("skins")
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

fn check_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() && !is_link(&metadata) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "skins directory must be a real directory",
        ))
    }
}

fn ensure_skins_directory(data_root: &Path) -> io::Result<PathBuf> {
    let directory = skins_directory(data_root);
    fs::create_dir_all(&directory)?;
    check_directory(&directory)?;
    Ok(directory)
}

fn skin_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.{SKIN_EXTENSION}"))
}

fn require_regular_file(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_file() && !is_link(&metadata) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "skin must be a regular file",
        ))
    }
}

/// Seeds the bundled skin once per profile. The marker outlives the installed pack.
/// Returns true only when a new pack was written.
pub fn seed_bundled_default_skins(data_root: &Path) -> io::Result<bool> {
    let _guard = SKIN_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let marker = data_root.join(BUNDLED_SKINS_SEEDED_FILE);
    let mut seeded: Vec<String> =
        match require_regular_file(&marker).and_then(|()| fs::read(&marker)) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(seeded) => seeded,
                // A damaged marker may be the only record of a prior deletion.
                Err(_) => return Ok(false),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
    if seeded.iter().any(|id| id == STARRY_NIGHT_ID) {
        return Ok(false);
    }
    seeded.push(STARRY_NIGHT_ID.into());
    let marker_bytes = serde_json::to_vec(&seeded)?;

    let directory = ensure_skins_directory(data_root)?;
    let path = skin_path(&directory, STARRY_NIGHT_ID);
    let installed = match fs::symlink_metadata(&path) {
        Ok(_) => false,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match atomic_write(&path, STARRY_NIGHT_PACK, false) {
                Ok(()) => true,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };

    if let Err(error) = atomic_write(&marker, &marker_bytes, true) {
        // Avoid leaving a new pack that could return after deletion because
        // its seed marker could not be saved.
        if installed {
            fs::remove_file(&path)?;
        }
        return Err(error);
    }
    Ok(installed)
}

pub fn read_skin_pack_file(path: &Path) -> Result<Vec<u8>, SkinPackError> {
    require_regular_file(path).map_err(SkinPackError::io)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(SkinPackError::io)?;
    let metadata = file.metadata().map_err(SkinPackError::io)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(unsafe_path(&path.to_string_lossy()));
    }
    let mut bytes = Vec::new();
    file.take(MAX_COMPRESSED_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(SkinPackError::io)?;
    Ok(bytes)
}

fn load_skin_file(path: &Path, id: &str) -> Result<ValidatedSkinPack, SkinPackError> {
    parse_and_validate_skin_pack(id, &read_skin_pack_file(path)?)
}

pub fn load_installed_skin(data_root: &Path, id: &str) -> Result<ValidatedSkinPack, SkinPackError> {
    if !is_valid_skin_id(id) {
        return Err(invalid_id(id));
    }
    let directory = skins_directory(data_root);
    check_directory(&directory).map_err(SkinPackError::io)?;
    load_skin_file(&skin_path(&directory, id), id)
}

pub fn rename_skin_pack(
    data_root: &Path,
    id: &str,
    new_name: &str,
) -> Result<InstalledSkinEntry, SkinPackError> {
    if !is_valid_skin_id(id) {
        return Err(invalid_id(id));
    }
    let trimmed = new_name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 {
        let (zh, en) = if trimmed.is_empty() {
            ("请输入皮肤名称。", "Enter a skin name.")
        } else {
            (
                "皮肤名称最多 80 个字符。",
                "A skin name can have at most 80 characters.",
            )
        };
        return Err(SkinPackError::new(SkinPackErrorKind::InvalidManifest, zh, en).field("name"));
    }
    let _guard = SKIN_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let directory = skins_directory(data_root);
    check_directory(&directory).map_err(SkinPackError::io)?;
    let path = skin_path(&directory, id);
    let pack = load_skin_file(&path, id)?;
    let pack = if pack.manifest.name == trimmed {
        pack
    } else {
        let bytes = original_manifest_bytes(&pack)?;
        let source = text_entry(MANIFEST_FILE, &bytes, SkinPackErrorKind::InvalidManifest)?;
        let name =
            raw_json_value(source, &["name"]).ok_or_else(|| manifest_error().field("name"))?;
        let start = name.as_ptr() as usize - source.as_ptr() as usize;
        let end = start + name.len();
        // Preserve the original JSON bytes outside the top-level name value.
        let replacement = serde_json::to_string(trimmed).map_err(json_error)?;
        let mut rewritten = source.to_owned();
        rewritten.replace_range(start..end, &replacement);
        let updated = repack_manifest_bytes(&pack, id, rewritten.as_bytes())?;
        require_regular_file(&path).map_err(SkinPackError::io)?;
        atomic_write(&path, &updated.raw_zip_bytes, true).map_err(SkinPackError::io)?;
        updated
    };
    Ok(InstalledSkinEntry {
        id: pack.id,
        path,
        manifest: Some(pack.manifest),
        audit: Some(pack.audit),
        error: None,
    })
}

/// Includes damaged packs with their diagnostics so the host can show a failed
/// reload and retain the last validated skin it is already displaying.
pub fn list_installed_skins(data_root: &Path) -> Vec<InstalledSkinEntry> {
    scan_installed_skins(data_root, None, InstalledSkinEntry::from_result)
}

/// The desktop can supply the result for its selected skin separately, so it
/// can retry a temporarily missing file and reuse the parsed pack for rendering.
pub fn scan_installed_skins(
    data_root: &Path,
    selected_id: Option<&str>,
    mut inspect: impl FnMut(
        String,
        PathBuf,
        Result<ValidatedSkinPack, SkinPackError>,
    ) -> InstalledSkinEntry,
) -> Vec<InstalledSkinEntry> {
    let directory = skins_directory(data_root);
    if check_directory(&directory).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut installed: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()?.to_str()? != SKIN_EXTENSION {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_owned();
            if selected_id == Some(&id)
                || !is_valid_skin_id(&id)
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            let result = load_skin_file(&path, &id);
            Some(inspect(id, path, result))
        })
        .collect();
    installed.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    installed
}

pub fn skin_repair_prompt(
    data_root: &Path,
    path: &Path,
    diagnostic: &str,
    locale: InterfaceLocale,
) -> String {
    let heading = locale.text(
        "请按皮肤制作规范修复这个 .matouskin 文件，保留原设计并重新打包。",
        "Repair and repackage this .matouskin file according to the skin authoring guide, preserving its design.",
    );
    let spec = display_path(data_root, Some(SKIN_SPEC_FILE));
    format!("{heading}\n\n{}\n{diagnostic}\n\n{spec}", path.display())
}

pub fn skin_spec_sync_error(error: &io::Error, locale: InterfaceLocale) -> String {
    let heading = locale.text("无法写入 SKIN_SPEC.md", "Could not write SKIN_SPEC.md");
    format!("{heading} ({error})")
}

fn conflict_error(id: &str) -> SkinPackError {
    SkinPackError::new(
        SkinPackErrorKind::Conflict,
        "已存在同名皮肤。请选择覆盖或另存副本。",
        "A skin already uses this name. Choose Overwrite or Keep Both.",
    )
    .detail(id)
}

pub fn install_skin_pack(
    data_root: &Path,
    target_id: &str,
    raw_bytes: &[u8],
    conflict: InstallConflictPolicy,
) -> Result<String, SkinPackError> {
    let pack = parse_and_validate_skin_pack(target_id, raw_bytes)?;
    let _guard = SKIN_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let directory = ensure_skins_directory(data_root).map_err(SkinPackError::io)?;

    // Match names case-insensitively even on case-sensitive volumes.
    let mut existing_names = HashMap::new();
    for entry in fs::read_dir(&directory).map_err(SkinPackError::io)? {
        let entry = entry.map_err(SkinPackError::io)?;
        if let Ok(name) = entry.file_name().into_string() {
            existing_names
                .entry(name.to_ascii_lowercase())
                .or_insert_with(Vec::new)
                .push(name);
        }
    }
    for number in 1u64.. {
        let candidate = if number == 1 {
            target_id.to_owned()
        } else {
            let suffix = format!("-{number}");
            format!(
                "{}{suffix}",
                &target_id[..target_id.len().min(64 - suffix.len())]
            )
        };
        let path = skin_path(&directory, &candidate);
        let filename = path.file_name().unwrap().to_str().unwrap();
        if let Some(names) = existing_names.get(filename) {
            match conflict {
                InstallConflictPolicy::KeepBoth => continue,
                InstallConflictPolicy::Reject => return Err(conflict_error(&candidate)),
                InstallConflictPolicy::Overwrite if names.iter().any(|name| name != filename) => {
                    return Err(conflict_error(&candidate));
                }
                InstallConflictPolicy::Overwrite => {
                    require_regular_file(&path).map_err(SkinPackError::io)?;
                }
            }
        }
        let rewritten;
        let bytes = if candidate == target_id {
            raw_bytes
        } else {
            let mut manifest = original_manifest(&pack)?;
            manifest["id"] = Value::String(candidate.clone());
            rewritten = repack(&pack, &candidate, &manifest)?;
            &rewritten.raw_zip_bytes
        };
        match atomic_write(&path, bytes, conflict == InstallConflictPolicy::Overwrite) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if conflict != InstallConflictPolicy::KeepBoth {
                    return Err(conflict_error(&candidate));
                }
            }
            Err(error) => return Err(SkinPackError::io(error)),
        }
    }
    unreachable!("the filesystem cannot hold every copy suffix")
}

pub fn delete_skin_pack(data_root: &Path, id: &str) -> io::Result<()> {
    if !is_valid_skin_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, invalid_id(id)));
    }
    let _skin_guard = SKIN_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let directory = skins_directory(data_root);
    check_directory(&directory)?;
    let path = skin_path(&directory, id);
    require_regular_file(&path)?;
    let _guard = THEME_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut theme = read_theme_config(data_root)?;
    fs::remove_file(&path)?;
    if theme.active_skin.as_deref() == Some(id) {
        theme.active_skin = None;
        publish_theme_config(data_root, &theme)?;
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "file has no parent"))?;
    let temporary = parent.join(format!(".matou-skin-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let write_result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = write_result.and_then(|()| publish_file(&temporary, path, replace));
    let _ = fs::remove_file(&temporary);
    result
}

#[cfg(not(windows))]
fn publish_file(temporary: &Path, path: &Path, replace: bool) -> io::Result<()> {
    if replace {
        fs::rename(temporary, path)
    } else {
        // Linking the synced temporary file publishes it atomically without
        // replacing a concurrent install of the same name.
        fs::hard_link(temporary, path)
    }
}

#[cfg(windows)]
fn publish_file(temporary: &Path, path: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION},
        Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
    };

    let parent = fs::canonicalize(temporary.parent().unwrap())?;
    let encode = |name| {
        parent
            .join(name)
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let from = encode(temporary.file_name().unwrap());
    let to = encode(path.file_name().unwrap());
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    for attempt in 0..4 {
        // Both NUL-terminated paths live through the call. The files share a
        // directory, and the temporary handle has been closed before this call.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if attempt == 3
            || !error.raw_os_error().is_some_and(|code| {
                matches!(code as u32, ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION)
            })
        {
            return Err(error);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    unreachable!()
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreferenceValue {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreferenceValue {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub preference: ThemePreferenceValue,
    pub active_skin: Option<String>,
}

static THEME_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn read_theme_config(data_root: &Path) -> io::Result<ThemeConfig> {
    let config = match fs::read(data_root.join(THEME_PREFERENCE_FILE)) {
        Ok(bytes) if bytes.iter().copied().find(|b| !b.is_ascii_whitespace()) == Some(b'{') => {
            let mut config: ThemeConfig = serde_json::from_slice(&bytes).unwrap_or_default();
            config.active_skin = config.active_skin.filter(|id| is_valid_skin_id(id));
            config
        }
        Ok(_) => ThemeConfig::default(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => ThemeConfig::default(),
        Err(error) => return Err(error),
    };
    Ok(config)
}

pub fn write_theme_config(data_root: &Path, config: &ThemeConfig) -> io::Result<()> {
    let _guard = THEME_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    publish_theme_config(data_root, config)
}

fn publish_theme_config(data_root: &Path, config: &ThemeConfig) -> io::Result<()> {
    if let Some(id) = config
        .active_skin
        .as_deref()
        .filter(|id| !is_valid_skin_id(id))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, invalid_id(id)));
    }
    fs::create_dir_all(data_root)?;
    let bytes = serde_json::to_vec_pretty(config)?;
    atomic_write(&data_root.join(THEME_PREFERENCE_FILE), &bytes, true)
}

fn windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), Some(b'\\' | b'/'))
        || path.starts_with("\\\\")
}

fn display_path(data_root: &Path, file: Option<&str>) -> String {
    let raw_path = data_root.to_string_lossy();
    if windows_absolute(&raw_path) {
        let root = raw_path.trim_end_matches(['\\', '/']);
        return match file {
            Some(file) => format!("{root}\\skins\\{file}"),
            None => format!("{root}\\skins"),
        };
    }
    let directory = skins_directory(data_root);
    let path = file.map_or_else(|| directory.clone(), |file| directory.join(file));
    std::path::absolute(&path)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn packaging_commands(destination: &str) -> (String, String) {
    let shell_path = destination.replace('\'', "'\"'\"'");
    // PowerShell also treats typographic single quotes as string delimiters.
    let powershell_path: String = destination
        .chars()
        .flat_map(|ch| {
            let escape = matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}');
            std::iter::once(ch).chain(escape.then_some(ch))
        })
        .collect();
    let posix = format!(
        r#"dest='{shell_path}'
(
  [ ! -d "$dest" ] || {{ printf '%s\n' "Skin destination is a directory: $dest" >&2; exit 1; }}
  tmp=$(mktemp -d "${{dest%/*}}/.matouskin.XXXXXX") || exit 1
  trap 'rm -rf "$tmp"' EXIT
  zip -q -X -D -r "$tmp/skin.zip" . -x '*.DS_Store' '*/.DS_Store' '__MACOSX/*' '*/__MACOSX/*' '*.matouskin' &&
    [ -f "$tmp/skin.zip" ] && [ ! -d "$dest" ] && mv -f "$tmp/skin.zip" "$dest"
)"#
    );
    let powershell = format!(
        r#"& {{
  $dest = '{powershell_path}'
  if ([IO.Directory]::Exists($dest)) {{ throw "Skin destination is a directory: $dest" }}
  $tmp = Join-Path ([IO.Path]::GetDirectoryName($dest)) ('.matouskin-' + [guid]::NewGuid() + '.zip')
  $backup = "$tmp.bak"
  try {{
    Compress-Archive -Path .\* -DestinationPath $tmp -ErrorAction Stop
    if (![IO.File]::Exists($tmp)) {{ throw "Skin archive was not created: $tmp" }}
    for ($attempt = 1; $attempt -le 3; $attempt++) {{
      try {{
        if ([IO.File]::Exists($dest)) {{
          [IO.File]::Replace($tmp, $dest, $backup)
        }} else {{
          [IO.File]::Move($tmp, $dest)
        }}
      }} catch {{
        if ([IO.File]::Exists($backup)) {{
          if ([IO.File]::Exists($dest)) {{ throw "Skin replacement failed. Original saved at $backup. $_" }}
          try {{
            [IO.File]::Move($backup, $dest)
          }} catch {{
            throw "Could not restore the original skin. Original saved at $backup. $_"
          }}
        }}
        if ($attempt -eq 3) {{ throw }}
        Start-Sleep -Milliseconds 150
        continue
      }}
      if ([IO.File]::Exists($backup)) {{ [IO.File]::Delete($backup) }}
      break
    }}
  }} finally {{
    if ([IO.File]::Exists($tmp)) {{ Remove-Item -LiteralPath $tmp -ErrorAction SilentlyContinue }}
  }}
}}"#
    );
    (posix, powershell)
}

fn export_packaging_command(is_windows: bool) -> &'static str {
    if is_windows {
        r#"& {
  $outDir = [Environment]::GetFolderPath('Desktop') # 若用户指定了保存目录则替换此处
  $dest = Join-Path $outDir '<slug>.matouskin'
  if ([IO.Directory]::Exists($dest)) { throw "Skin destination is a directory: $dest" }
  $tmp = Join-Path ([IO.Path]::GetDirectoryName($dest)) ('.matouskin-' + [guid]::NewGuid() + '.zip')
  try {
    Compress-Archive -Path .\* -DestinationPath $tmp -ErrorAction Stop
    Move-Item -LiteralPath $tmp -Destination $dest -Force
  } finally {
    if ([IO.File]::Exists($tmp)) { Remove-Item -LiteralPath $tmp -ErrorAction SilentlyContinue }
  }
}"#
    } else {
        r#"out_dir="$HOME/Desktop" # 若用户指定了保存目录则替换此处
dest="$out_dir/<slug>.matouskin"
(
  [ ! -d "$dest" ] || { printf '%s\n' "Skin destination is a directory: $dest" >&2; exit 1; }
  tmp=$(mktemp -d "${dest%/*}/.matouskin.XXXXXX") || exit 1
  trap 'rm -rf "$tmp"' EXIT
  zip -q -X -D -r "$tmp/skin.zip" . -x '*.DS_Store' '*/.DS_Store' '__MACOSX/*' '*/__MACOSX/*' '*.matouskin' &&
    [ -f "$tmp/skin.zip" ] && [ ! -d "$dest" ] && mv -f "$tmp/skin.zip" "$dest"
)"#
    }
}

fn export_packaging_command_en(is_windows: bool) -> &'static str {
    if is_windows {
        r#"& {
  $outDir = [Environment]::GetFolderPath('Desktop') # Replace with the user's chosen folder if specified
  $dest = Join-Path $outDir '<slug>.matouskin'
  if ([IO.Directory]::Exists($dest)) { throw "Skin destination is a directory: $dest" }
  $tmp = Join-Path ([IO.Path]::GetDirectoryName($dest)) ('.matouskin-' + [guid]::NewGuid() + '.zip')
  try {
    Compress-Archive -Path .\* -DestinationPath $tmp -ErrorAction Stop
    Move-Item -LiteralPath $tmp -Destination $dest -Force
  } finally {
    if ([IO.File]::Exists($tmp)) { Remove-Item -LiteralPath $tmp -ErrorAction SilentlyContinue }
  }
}"#
    } else {
        r#"out_dir="$HOME/Desktop" # Replace with the user's chosen folder if specified
dest="$out_dir/<slug>.matouskin"
(
  [ ! -d "$dest" ] || { printf '%s\n' "Skin destination is a directory: $dest" >&2; exit 1; }
  tmp=$(mktemp -d "${dest%/*}/.matouskin.XXXXXX") || exit 1
  trap 'rm -rf "$tmp"' EXIT
  zip -q -X -D -r "$tmp/skin.zip" . -x '*.DS_Store' '*/.DS_Store' '__MACOSX/*' '*/__MACOSX/*' '*.matouskin' &&
    [ -f "$tmp/skin.zip" ] && [ ! -d "$dest" ] && mv -f "$tmp/skin.zip" "$dest"
)"#
    }
}

pub fn build_agent_skin_prompt(data_root: &Path, locale: InterfaceLocale) -> String {
    let spec = display_path(data_root, Some(SKIN_SPEC_FILE));
    build_agent_skin_prompt_for_spec(&spec, locale)
}

fn build_agent_skin_prompt_for_spec(spec: &str, locale: InterfaceLocale) -> String {
    let is_windows = windows_absolute(spec);
    match locale {
        InterfaceLocale::Chinese => {
            let command = export_packaging_command(is_windows);
            format!(
                r#"请先阅读码头（Matou）的皮肤制作规范：
{spec}

接下来请你陪我一起制作一套原创的码头自定义皮肤：

第 1 步 · 先对齐风格与保存位置
如果我还没说清，先用 2~3 个简短问题确认我的喜好（想要的主题/作品风格、工作台和终端偏好浅纸面还是深沉浸、是否准备了参考图或由你生成配套插画，以及皮肤包保存到哪个目录——如果我没特别指定，就默认保存到桌面）；如果我已经给了参考图或明确描述，直接出简短的配色与构图方案让我确认后就开干。

第 2 步 · 制作与防翻车检查
视觉素材来源
- 带插画、立绘或底纹的皮肤优先用我提供的本地图片或参考图。有 AI 生图工具、MCP 或 Skill 时，可按各区域的构图生成，经裁切、去字或透明抠图后放入 assets/。没有生图能力时，先给出各区域的生图提示词和建议比例，请我在外部生图工具生成后把图片路径发给你，再拼进皮肤包。不要用粗糙的手写 SVG 硬画写实人物或复杂油画。
- 纯配色与矢量皮肤不需要生图工具，用分区撞色、多段渐变、几何边框和简洁的 SVG 铭牌就能做出耐看的效果。

- 给皮肤起一个简短有氛围的 name（建议 4～14 字，避免版本号或测试字样）——它会直接用作皮肤列表名称和晒图海报大标题；同时在 palette_summary 填好 5 个代表色，用于快捷色点与海报底栏色卡；
- 用 tokens 定好这套皮肤真正的全局主色，不要把某个点缀按钮色传染给全站弹窗和选中框；
- 区分卡片的普通聚焦边和未读提醒边，逐区确认文字与按钮对比度达到 4.5:1 以上；
- 如果包含人物、枝叶、海浪、纹理等插画，请做好干净透明边缘（无白边、无文字残影），严禁对具象插画使用 fit: "fill"（改用单边尺寸、contain 或 cover + focal_point）；
- 同时填好旧版兼容色与新版扩展，确保导入体检 0 报错。

第 3 步 · 打包输出并引导我导入体验
请不要直接写入码头的内部皮肤目录，以免跳过码头的导入体检界面。用符合规范的小写 ID 替换 <slug>，把皮肤包保存到我指定的目录（未指定时默认桌面），在只含皮肤文件的暂存目录运行下面的命令打包：
{command}

如果当前终端可用 mt，打包后先运行 mt skin check "<最终文件路径>"，确认 0 报错、0 拉伸告警。
完成后告诉我最终文件路径和自检结果，并提醒我把这个 .matouskin 文件拖进码头的「设置 › 外观与皮肤」（或点击「导入皮肤」），走完整体检后应用。我会依次查看工作台、设置页、通知抽屉和账户弹窗的效果；需要微调时你更新同一个 .matouskin 文件，我再拖进去覆盖导入，直到满意为止。"#
            )
        }
        InterfaceLocale::English => {
            let command = export_packaging_command_en(is_windows);
            format!(
                r#"Read Matou’s skin authoring guide first:
{spec}

Help me create an original custom skin for Matou.

Step 1 · Agree on style and output folder
If I haven’t already given you a direction, ask two or three short questions about the theme or art style, whether I prefer a light paper-like workspace and terminal or a dark immersive one, whether I have references or want you to generate matching artwork, and which folder to save the skin pack to (default to my Desktop if I don’t specify one). If I have given you references or a clear description, propose a short color and composition plan for me to approve before you start.

Step 2 · Build and check the skin
Visual asset sources
- For a skin with illustrations, character art, or textures, start with local images or references I provide. If you have access to an AI image generator, MCP tool, or skill, generate artwork composed for each area. Crop it, remove stray lettering, or mask out the background as needed, then save it under assets/. If you can't generate images here, give me prompts and suggested aspect ratios for each area. Ask me to use an external image generator and send you the image paths so you can assemble the pack. Avoid crude hand-written SVG for realistic people or complex paintings.
- For a color-and-vector skin, use color blocking across areas, multi-stop gradients, geometric borders, and simple SVG nameplates. This route works without image generation.

- Pick a short, evocative name (avoid version numbers or test labels) — it is displayed in the skin list and rendered as the large headline on the showcase poster. Also provide 5 representative colors in palette_summary for the switcher swatches and poster footer bar.
- Define the true global accent in tokens. Keep any one-off button accent local so it never colors every popover and selection outline.
- Give focused cards and unread cards distinct borders. Check every area for at least 4.5:1 contrast for text and button labels.
- If you include characters, foliage, waves, or textures, use clean transparent edges with no white halos or leftover lettering. Avoid fit: "fill" on recognizable artwork. Set one dimension, use contain, or use cover with focal_point.
- Fill in both the legacy-compatible colors and the newer extensions, and verify that the pack imports with zero errors.

Step 3 · Package the skin and hand off for import review
Do not write directly into Matou’s internal skins directory so the pack goes through Matou’s import inspection UI. Replace <slug> with a valid lowercase ID, save the pack to my chosen folder (defaulting to Desktop), and run this command from a staging directory containing only the skin files:
{command}

If mt is available in this terminal, run mt skin check "<output file path>" after packaging and confirm zero errors and zero stretch warnings.
When done, share the output file path and your audit results, and ask me to drag the .matouskin file into Matou’s Settings › Appearance & Skins (or click Import Skin) to inspect and apply it. I’ll review the workspace, Settings, notification drawer, and account popover; for revisions, update the same .matouskin file so I can re-import and overwrite it until we’re happy."#
            )
        }
    }
}

pub fn sync_skin_spec_doc(data_root: &Path) -> io::Result<PathBuf> {
    let path = ensure_skins_directory(data_root)?.join(SKIN_SPEC_FILE);
    atomic_write(&path, render_skin_spec(data_root).as_bytes(), true)?;
    Ok(path)
}

pub fn render_skin_spec(data_root: &Path) -> String {
    use fmt::Write as _;

    let display_directory = display_path(data_root, None);
    let destination = display_path(data_root, Some("<slug>.matouskin"));
    let mut doc = format!(
        r##"# 码头自定义皮肤制作规范 / Matou Skin Authoring Guide

Schema `{SKIN_SCHEMA}`

皮肤目录 / Skins directory

```text
{display_directory}
```

码头从这个目录读取 `<slug>.matouskin`。每个皮肤是一个 ZIP 文件，根目录放 `skin.json`，素材建议放 `assets/`。视觉参数集中写到 `skin.json`，并使用原创或已获授权的素材。
Matou reads a single ZIP per skin. Put `skin.json` at the archive root and artwork under `assets/`.

## 清单 / Manifest

| JSON 字段 | 类型和用途 / Type and purpose |
|---|---|
| `schema` | 必填，固定 `matou-skin/v2` / Required schema string |
| `name` | 必填，非空显示名（同时作为设置列表、顶栏和晒图海报大标题，建议简短有氛围） / Required nonblank display name (used in lists and as the large showcase poster headline) |
| `id` | 建议文件名 ID / Optional suggested ID |
| `author`, `version`, `description` | 可选字符串 / Optional strings |
| `palette_summary` | 代表性色板，建议 5 个颜色，用于快捷色点与海报底栏色卡 / Representative colors (5 recommended) for switcher swatches and the poster footer |
| `zones` | 表面字段，见下表 / Surface fields below |
| `decorations` | 装饰层对象 / Legacy decoration layers |
| `tokens` | 可选品牌色、语义色、圆角 / Optional brand and surface tokens |
| `extensions` | 可选新版填充、装饰层和窗控提示 / Optional fills, layers, and window chrome hint |
| `overrides` | `"zones.<zone>.<field>"` 到对应 JSON 值的对象。仅下表字段可覆盖。已知路径以覆盖值为准，未知路径产生警告 / Optional overrides of known zone fields only |

文件名 stem 是权威 ID。用 1–64 位小写 ASCII 字母、数字、`_`、`-`，首位不能是 `-`。避开 con、prn、aux、nul、com1–com9、lpt1–lpt9 及其他系统保留名。
The filename stem is the installed ID. Keep Both creates `-2`, `-3`, and so on and updates the copied manifest ID.

颜色可写成 `"#RRGGBB"` 或 `"#RRGGBBAA"`。六位颜色默认完全不透明，八位末尾两位为 alpha。
填充可写成颜色或 `{{"type":"linear","angle":180,"stops":[["#741714",0],["#7F1C19",0.55],["#550F0D",1]]}}`。
渐变有 2–8 个色标，位置按非递减顺序落在 0–1，角度为 0–360°，缺省 180°。同位置色标形成硬边。
A fill is a color or a linear gradient with 2–8 ordered stops. Colors contain optional straight alpha.

## 表面字段 / Surface fields

九个可独立配色的界面区域中，任务卡片的外壳和终端分别使用 `card` 与 `terminal`，因此下表有十个 JSON 键。字段可省略，由码头按区域亮度派生默认值。
History inherits the terminal. Popover inherits the settings card. The drawer inherits the sidebar shell and the task card body. Footer inherits the card header. Missing ANSI colors follow the terminal background’s light/dark appearance.
"##
    );
    for zone in ZONE_FIELDS {
        writeln!(
            doc,
            "\n### {} · `{}`\n\n| 字段 / Field | 类型和用途 / Type and purpose |\n|---|---|",
            zone.label, zone.name
        )
        .unwrap();
        for color in zone.colors {
            writeln!(doc, "| `{color}` | 颜色 / Color |").unwrap();
        }
        for (field, description) in zone.other {
            writeln!(doc, "| `{field}` | {description} |").unwrap();
        }
    }

    doc.push_str(r##"
### 通知抽屉内框 / Drawer inner frame

`zones.notification_drawer.frame` 位于圆角外壳里面。以下子字段可用完整路径单独覆盖。

| 字段 / Field | 类型和用途 / Type and purpose |
|---|---|
| `enabled` | 旧客户端的切角内框开关 / Enable the legacy chamfer |
| `style` | `"chamfer"` / `"rounded"` / `"none"`。新版优先使用。省略时 `enabled: true` 使用切角，其他情况不画框 / Explicit style wins |
| `corner_radius` | 圆角内框使用的非负逻辑像素。默认外壳圆角减去内缩，最终受可用空间约束 / Rounded inner radius, defaults to outer radius minus inset |
| `stroke` | 描边颜色 / Stroke color |
| `stroke_width` | 线宽，逻辑像素 / Stroke width in logical px |
| `inset` | 四边内缩，逻辑像素 / Insets in logical px |
| `cut_size` | 45° 切角两直角边长度，逻辑像素 / Chamfer leg length in logical px |
| `top_left_accent` | 布尔值，左上加强折线 / Top-left accent |
| `header_divider_notch` | 布尔值，标题下短折线 / Header notch |
| `footer_divider_gap` | 布尔值，底部横线缺口 / Footer divider gap |

圆角内框沿用 `stroke`、`stroke_width` 和 `inset`，`header_divider_notch` 画水平分隔线，`footer_divider_gap` 画带缺口的分隔线。左上加强折线仅用于切角。

窗口变窄时，切角限制为 `min(cut_size, width × 0.15, height × 0.15)`。高度变化时延长直边，保留 45° 斜边。通用浮层使用 `zones.popover`。

## 装饰层 / Decorations

| 数组 / Array | 每项字段 / Fields per item |
|---|---|
| `decorations.sidebar`, `decorations.canvas` | `src`, `anchor`, `width`, `height`, `scale`, `offset`, `opacity`, `fit`, `fade_bottom`, `tint` |
| `decorations.topbar` | `src`, `slot`（`trailing-space`）, `height`, `min_free_width`, `margin_right`, `opacity` |
| `decorations.settings_header` | `src`, `anchor`, `height`, `min_free_width`, `margin_right`, `opacity` |
| `decorations.notification_drawer` | `kind`（`header-art` 或 `footer-decal`），以及侧栏/画布的装饰字段 / Layer fields above |

| 字段 / Field | 类型和用途 / Type and purpose |
|---|---|
| `src` | 必填，大小写完全一致的包内 PNG、WebP、JPEG 或 SVG 路径 / Required exact archive image path |
| `anchor` | `top-left`, `top-center`, `top-right`, `center-left`, `center`, `center-right`, `bottom-left`, `bottom-center`, `bottom-right` |
| `width`, `height`, `min_free_width`, `margin_right` | 尺寸、最小可用空间及右边距，逻辑像素 / Logical px |
| `scale` | 缩放比例 / Scale factor |
| `offset` | `[x, y]`，逻辑像素，可为负 / Signed logical px |
| `opacity` | 0–1 的不透明度 / Opacity |
| `fit` | `contain`（等比完整显示）/ `cover`（等比填满裁切）/ `fill`（可非等比拉伸） |
| `fade_bottom` | `{"start":0.5,"end":1}`，0 ≤ start < end ≤ 1，从起点到底部逐渐降低图像 alpha / Normalized alpha fade |
| `tint` | `{"color":"#7F1C19","strength":0.25}`，强度 0–1 / Tint color and strength |

用带透明底的立绘。淡出直接作用于图像 alpha，适配任意背景。用多色 SVG 绘制铭牌。给顶栏和设置页装饰留出 `min_free_width`，空间不足时装饰隐藏。

人物、枝叶、海浪、旋涡、油画等具象插画禁止使用 `fit: "fill"`，窗口宽高比变化时会压扁或拉长。局部插画只设一边尺寸，或用 `contain`。满幅铺底用 `cover`，需要保住构图重点时，在下方 `extensions.layers` 中配合 `focal_point`。

Never use `fit: "fill"` for recognizable artwork such as people, foliage, waves, swirls, or paintings. Set one dimension or use `contain` for spot art. Use `cover` with `focal_point` in `extensions.layers` for full-bleed art.

## 双向兼容扩展 / Compatible extensions

新旧包共用 `matou-skin/v2`。为旧客户端在 `zones` 和 `decorations` 中写好可读的单色和装饰，旧客户端会忽略 `tokens`、`extensions` 以及内框的新子字段。旧字段须保留原类型，例如 `zones.topbar.background` 只能用十六进制颜色，旧装饰尺寸只能用数字。原装饰的 `slot` 和 `kind` 枚举也保留原值。

新版字段的优先级从高到低为：对应的 `extensions.fills`、`overrides` 白名单中的区域覆盖、显式 `zones`、`tokens`、宿主默认值。若旧包未提供 `tokens`，现有区域使用原版派生规则。新版客户端通过品牌色、区域实际颜色和对比度校正为新增组件提供五类标准表面：Chrome（外壳）、WorkspacePage（功能页）、Document（文档/终端）、Overlay（浮层）、Bar（工具条）。组件支持对应槽位后才会绘制该槽。区域的原填充也可作为新旧客户端共同的兜底。

Ship readable legacy colors and art in `zones` and `decorations`. A v2 reader that predates the extensions ignores both new top-level sections and the new frame properties. The enhanced reader uses extension fills first, then eligible zone overrides, explicit zone fields, tokens, and regional defaults.

### `tokens`

| 字段 / Fields | 作用 / Use |
|---|---|
| `surface_base`, `surface_elevated`, `surface_sunken`, `surface_chrome` | 页面底、卡片和浮层、输入凹槽、外壳与工具条的颜色 |
| `ink_primary`, `ink_secondary`, `ink_on_chrome`, `ink_on_accent` | 主文字、次文字、外壳文字、强调底上文字 |
| `accent`, `accent_soft` | 主强调填充（颜色或渐变）、柔化强调底色 / Accent fill and tinted soft surface |
| `border`, `border_strong` | 常规和高强调边线颜色 |
| `success`, `warning`, `danger`, `info` | 四类状态色 |
| `radius_sm`, `radius_md`, `radius_lg` | 非负逻辑像素，小、中、大圆角 |

所有字段都可省略。除 `accent` 与三个圆角外，均用十六进制颜色。新的标准表面使用主强调填充的中点颜色，提供配套可读文字。实际按钮仍可使用作者给定的完整渐变。

### `extensions.fills`

每个值接受单色或渐变，可独立使用 alpha。

| 字段 / Slot | 位置和旧色回退 / Placement and legacy fallback |
|---|---|
| `topbar_bg`, `footer_bg` | 顶栏与底栏 → 区域 `background` |
| `card_header_bg`, `card_body_bg` | 任务卡头和卡身 → `card.header_bg`、`card.body_bg` |
| `terminal_bg` | 终端默认背景 → `terminal.background` |
| `settings_bg`, `settings_nav_bg`, `settings_table_header_bg` | 设置页视口、导航、表头 → 设置区对应颜色 |
| `settings_provider_card_bg`, `settings_allocation_card_bg` | 通道卡片、模型分配卡片 → 设置区 `background`、`card_muted_bg`。与浮层、输入框独立 |

### `extensions.layers`

每个槽是按书写顺序从底到顶绘制的数组。图层位于填充之上、可交互内容之下。

| 字段 / Slot | 位置 / Placement |
|---|---|
| `sidebar` | 侧栏 |
| `topbar_bg` | 顶栏全宽，标签、路径、工具与窗控下方 |
| `settings_bg` | 设置右侧视口固定背景 |
| `settings_nav` | 设置左侧导航栏 |
| `settings_cards` | 跟随设置主卡片内容滚动的背景，可透过半透明卡片 |
| `card_header`, `footer` | 任务卡头与应用底栏 |
| `drawer_bg` | 通知抽屉全高背景，圆角内裁切，内框和正文下方 |
| `terminal_bg` | 活终端默认背景上方，文字和显式背景格下方 |

`sidebar_replace: true` 仅在新版侧栏数组非空时用它代替旧侧栏层。`notification_drawer_replace: true` 仅在 `drawer_bg` 非空时停用旧抽屉的头尾装饰。两者默认 `false`，同时保留旧层和新版槽位。两者写在 `extensions.layers` 内。

| 每项字段 / Field | 类型和用途 / Type and purpose |
|---|---|
| `src` | 必填，包内原始路径。新版槽沿用相同图片白名单、尺寸和整包像素预算 |
| `anchor`, `offset`, `scale` | 原装饰的定位写法，默认左上角、零位移、1 倍。缩放必须大于 0 |
| `width`, `height` | 可用大于 0 的逻辑像素数字或如 `"100%"` 的容器百分比，最大 `"500%"`。只填一边时按源图比例推导，皆省略时用源尺寸。两边均填 `"100%"` 可铺满 |
| `fit` | 默认 `contain`（完整显示），`cover`（等比填满裁切），`fill`（拉伸填满） |
| `focal_point` | `cover` 裁切对齐的 `[x,y]`，各项 0–1。默认 `[0.5,0.5]`，`[1,0]` 贴右上 |
| `opacity`, `tint` | 0–1 不透明度与可选 `{"color":"#5C4A70","strength":0.25}` 染色 |
| `fade` | `top`、`bottom`、`left`、`right` 可独立声明 `{"start":0.8,"end":1}`。每边按从对边到本边的可见坐标计算，0 ≤ start < end ≤ 1，四边 alpha 相乘 |
| `fade_bottom` | 可沿用旧底部淡出写法。`fade.bottom` 同时存在时优先使用 |
| `min_free_width`, `margin_right` | 可选非负逻辑像素。指定最小宽度时，空间不足或图层连同右边距放不下时隐藏 |

人物、枝叶、海浪、旋涡、油画等具象插画禁止使用 `fit: "fill"`。局部插画只设一边尺寸或用 `contain`，满幅铺底用 `cover` + `focal_point` 保住构图重点。

Never use `fit: "fill"` for recognizable artwork such as people, foliage, waves, swirls, or paintings. Set one dimension or use `contain` for spot art. Use `cover` + `focal_point` for full-bleed art.

`extensions.window_chrome.macos_traffic_lights` 可用 `"light"` 或 `"dark"` 为 macOS 窗控提供色调提示。省略时由客户端采样背景。

### 双兼容例子 / Dual-compatible example

```json
{
  "schema": "matou-skin/v2",
  "name": "Evening Paper",
  "zones": {
    "sidebar": {"background":"#27213B","text":"#FFFFFF"},
    "topbar": {"background":"#27213B","text":"#FFFFFF"},
    "settings": {"background":"#FBF4E8","text":"#261F21"},
    "notification_drawer": {
      "outer_radius": 14,
      "frame": {"enabled":true,"style":"rounded","corner_radius":9,"stroke":"#B7ABC4","stroke_width":1}
    }
  },
  "decorations": {
    "sidebar": [{"src":"assets/paper.png","width":200,"height":300,"fit":"cover","opacity":0.25}]
  },
  "tokens": {
    "surface_base":"#FBF4E8","surface_elevated":"#FFFFFF","surface_sunken":"#F1E8DC",
    "surface_chrome":"#27213B","ink_primary":"#261F21","ink_on_chrome":"#FFFFFF",
    "ink_on_accent":"#FFFFFF","accent":"#694B80","radius_md":10
  },
  "extensions": {
    "fills": {
      "topbar_bg":{"type":"linear","angle":90,"stops":[["#27213B",0],["#423257",1]]},
      "settings_provider_card_bg":"#FBF4E8C0"
    },
    "layers": {
      "sidebar_replace":true,
      "sidebar":[{"src":"assets/paper.png","width":"100%","height":"100%","fit":"cover","focal_point":[1,0],
        "opacity":0.25,"fade":{"left":{"start":0.85,"end":1},"bottom":{"start":0.7,"end":1}}}]
    },
    "window_chrome":{"macos_traffic_lights":"dark"}
  }
}
```

导入体检会对声明或由品牌字段派生的文字检查色板和填充对比度。新版填充与旧色共用区域文字时，一键提亮同时检查两种背景。图像可能让局部背景变亮或变暗，需同时检查装饰下方的实际文字。

## 7/9 区撞色与可读性 / Contrast across seven of nine areas

1. 侧栏用深主色、浅文字和单独的活动光条。顶栏可用浅反色及深文字。
2. 画布用低饱和过渡色。任务卡片可用深标题栏与浅终端，分别配可读文字、光标和 ANSI。
3. 设置页使用清楚的主按钮和表头。通知抽屉可用深外壳、浅通知卡，让标题、来源、正文和时间都可读。
4. 底栏延续卡片标题栏，缓存胶囊保留可辨识文本。历史和通用浮层可沿用邻近表面，或单独配色。

Suggested contrast-bearing areas are sidebar, top bar, canvas, task card and terminal, settings, drawer, and footer. Inspect light and dark surfaces, gradient stops and in-between colors, overlays, and semi-transparent text.

体检低于 4.5:1 会列出字段和实际比值。自动调整文字优先达到 7:1，物理条件受限时允许至少 4.5:1。若文字单独无法过线，按诊断调整背景后再打包。

## 当前客户端参考尺寸与安全留白 / Client dimensions and safe areas

- 侧栏宽 260px，侧栏标题区高 48px，顶栏高 40px，底栏高 38px，卡片顶栏约 38px。主画布和设置页随窗口伸缩。
- 给顶栏右侧的调色盘和窗控、侧栏任务文字、卡片标题与终端正文留出干净背景。先配纯色并启用检查，再叠插画。
- The sidebar is 260px wide with a 48px header. The top bar is 40px, the footer is 38px, and card headers are about 38px. The workspace and Settings resize with the window. Keep artwork clear of window controls, the palette button, task labels, card titles, and terminal text. Enable and check plain colors before adding artwork.

## ZIP、位图、SVG / Archive and asset limits

- 仅 Stored / Deflate，压缩文件 ≤15 MiB，解压总计 ≤24 MiB，最多 64 个文件和 64 条显式目录记录。
- 允许后缀 `.json`、`.png`、`.webp`、`.jpg`、`.jpeg`、`.svg`。使用相对路径，避免 `..`、绝对路径、符号链接和大小写重名。
- 位图长宽各 ≤2560 px，整包位图总像素 ≤12,000,000。
- SVG 使用 UTF-8 静态图形。可用本地 `#id`、`url(#id)` 和标准 SVG / XLink 命名空间。脚本、事件属性、`foreignObject`、动画、DOCTYPE / ENTITY、外链和嵌入数据资源均不可用。CSS 仅使用静态规则与本地片段。每张 SVG 最多 4096 个元素、64 层嵌套、256 KiB 路径与顶点数据。
- Use regular archive files and original assets. Keep raster art in separate files and SVG references local to that SVG.

## 原子打包 / Atomic publishing

在只含皮肤文件的暂存目录运行。替换 `<slug>` 为合法 ID。命令先在目标目录创建临时 ZIP，再以同一文件系统的原子方式发布到真实皮肤路径。
Run from a staging directory containing only the skin files. Replace `<slug>` with the chosen ID.

发布前可对暂存的皮肤包运行 `mt skin check <路径.matouskin>`。临时文件名称与最终 ID 不同时，用 `--id <slug>` 指定最终 ID。命令在本地校验包体、资源限制和关键区域可读性，并报告对比度和拉伸告警。
Before publishing, run `mt skin check <path.matouskin>` on the staged pack. Pass `--id <slug>` if its temporary filename differs from the final ID. The check runs locally and reports pack errors, contrast, and stretch warnings.
在 PowerShell 中手填路径时，将路径内的单引号（包括弯引号）写两次。 / When entering a PowerShell path by hand, double any single quotes in the path, including typographic quotes.
"##);

    let (posix, powershell) = packaging_commands(&destination);
    writeln!(doc, "\nmacOS / Linux\n\n```sh\n{posix}\n```\n\nWindows PowerShell\n\n```powershell\n{powershell}\n```").unwrap();
    doc
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "orbit-engine";

    fn manifest(zones: Value) -> Value {
        json!({"schema": "matou-skin/v2", "id": ID, "name": "Orbit Engine", "zones": zones})
    }

    fn archive(manifest: &Value, assets: &[(&str, &[u8])]) -> Vec<u8> {
        let json = serde_json::to_vec(manifest).unwrap();
        let mut entries = vec![("skin.json", json.as_slice())];
        entries.extend_from_slice(assets);
        zip_entries(&entries)
    }

    fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, data) in entries {
            writer
                .start_file(
                    *path,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    fn png_pixel() -> Vec<u8> {
        fn append_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            output.extend((data.len() as u32).to_be_bytes());
            let start = output.len();
            output.extend(kind);
            output.extend(data);
            output.extend(crc32fast::hash(&output[start..]).to_be_bytes());
        }

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let info = png_header(1, 1);
        append_chunk(&mut png, b"IHDR", &info[16..29]);
        let mut pixels = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        pixels.write_all(&[0, 200, 30, 20, 255]).unwrap();
        append_chunk(&mut png, b"IDAT", &pixels.finish().unwrap());
        append_chunk(&mut png, b"IEND", &[]);
        png
    }

    fn dual_compatible_manifest() -> Value {
        let mut skin = manifest(json!({
            "topbar": {"background": "#FBF4E8", "text": "#22162D"},
            "settings": {"background": "#FBF4E8", "text": "#22162D"},
            "notification_drawer": {"frame": {"enabled": true, "stroke_width": 1, "style": "rounded", "corner_radius": 8}}
        }));
        skin["decorations"] = json!({
            "sidebar": [{"src": "assets/art.png", "width": 260, "height": 240}],
            "topbar": [{"src": "assets/art.png", "slot": "trailing-space", "height": 20}],
            "notification_drawer": [{"src": "assets/art.png", "kind": "header-art"}]
        });
        skin["tokens"] = json!({
            "surface_base": "#F2E9DF", "surface_elevated": "#FFFFFF", "surface_sunken": "#EEE6DB",
            "surface_chrome": "#282032", "ink_primary": "#22162D", "ink_secondary": "#534B58",
            "ink_on_chrome": "#FFFFFF", "ink_on_accent": "#FFFFFF",
            "accent": {"type": "linear", "stops": [["#4C3568",0],["#574174",0.5],["#644B7D",1]]},
            "accent_soft": "#EFDFEB", "border": "#53385F44", "border_strong": "#53385F99",
            "success": "#265637", "warning": "#76520A", "danger": "#901C47", "info": "#104480",
            "radius_sm": 6, "radius_md": 9, "radius_lg": 12
        });
        let layer = json!({
            "src": "assets/art.png", "width": "100%", "height": "100%", "fit": "cover",
            "focal_point": [1,0], "fade_bottom": {"start":0.25,"end":0.45},
            "tint": {"color":"#564360","strength":0.1},
            "fade": {
                "top": {"start":0.75,"end":1}, "bottom": {"start":0.6,"end":1},
                "left": {"start":0.7,"end":1}, "right": {"start":0.8,"end":1}
            }
        });
        skin["extensions"] = json!({
            "fills": {
                "topbar_bg": {"type":"linear","stops":[["#F8F4F0",0],["#F0E8E5",0.5],["#ECE3E9",1]]},
                "settings_provider_card_bg": "#FBF4E880"
            },
            "layers": {"sidebar_replace": true, "notification_drawer_replace": true,
                       "sidebar": [layer], "drawer_bg": [layer]},
            "window_chrome": {"macos_traffic_lights": "dark"},
            "future_key": {"kept": "verbatim by repack"}
        });
        skin
    }

    #[test]
    fn complete_new_skin_opens_with_frozen_v2_reader_and_usable_fallbacks() {
        // Model the previous serde reader at the compatibility boundary.
        // Deserializing the full manifest is stronger than removing keys first.
        #[derive(Deserialize)]
        struct LegacyManifest {
            schema: String,
            zones: LegacyZones,
            decorations: SkinDecorations,
        }
        #[derive(Deserialize)]
        struct LegacyZones {
            topbar: LegacyTopbar,
            settings: SettingsSpec,
            notification_drawer: LegacyDrawer,
        }
        #[derive(Deserialize)]
        struct LegacyTopbar {
            #[serde(with = "optional_color")]
            background: Option<u32>,
            #[serde(with = "optional_color")]
            text: Option<u32>,
        }
        #[derive(Deserialize)]
        struct LegacyDrawer {
            frame: LegacyFrame,
        }
        #[derive(Deserialize)]
        struct LegacyFrame {
            enabled: Option<bool>,
            stroke_width: Option<f32>,
        }
        let skin = dual_compatible_manifest();
        let png = png_pixel();
        let pack =
            parse_and_validate_skin_pack(ID, &archive(&skin, &[("assets/art.png", &png)])).unwrap();
        let raw = original_manifest(&pack).unwrap();
        let old: LegacyManifest = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(old.schema, SKIN_SCHEMA);
        assert_eq!(old.zones.notification_drawer.frame.enabled, Some(true));
        assert_eq!(old.zones.notification_drawer.frame.stroke_width, Some(1.));
        assert_eq!(old.decorations.sidebar[0].width, Some(260.));
        assert_eq!(
            old.decorations.topbar[0].slot,
            Some(TopbarDecalSlot::TrailingSpace)
        );
        assert_eq!(
            old.decorations.notification_drawer[0].kind,
            DrawerDecorationKind::HeaderArt
        );
        for (ink, background) in [
            (old.zones.topbar.text, old.zones.topbar.background),
            (old.zones.settings.text, old.zones.settings.background),
        ] {
            assert!(contrast_ratio(ink.unwrap(), background.unwrap()) >= MIN_CONTRAST);
        }

        let new = &pack.manifest;
        assert!(matches!(
            new.tokens.as_ref().unwrap().accent,
            Some(SkinFill::LinearGradient { .. })
        ));
        assert!(matches!(
            new.extensions.fills.topbar_bg,
            Some(SkinFill::LinearGradient { .. })
        ));
        let layer = &new.extensions.layers.sidebar[0];
        assert_eq!(layer.width, Some(LayerDimension::Percent(100.)));
        assert_eq!(layer.fade_edges().bottom.unwrap().start, 0.6);
        assert_eq!(
            new.zones
                .notification_drawer
                .frame
                .as_ref()
                .unwrap()
                .effective_style(),
            DrawerFrameStyle::Rounded
        );
        let serialized = serde_json::to_value(new).unwrap();
        let round_trip: SkinManifest = serde_json::from_value(serialized).unwrap();
        assert_eq!(round_trip, *new);

        let mut legacy = raw.clone();
        legacy.as_object_mut().unwrap().remove("tokens");
        legacy.as_object_mut().unwrap().remove("extensions");
        let frame = legacy["zones"]["notification_drawer"]["frame"]
            .as_object_mut()
            .unwrap();
        frame.remove("style");
        frame.remove("corner_radius");
        let downgraded =
            parse_and_validate_skin_pack(ID, &archive(&legacy, &[("assets/art.png", &png)]))
                .unwrap();
        assert!(downgraded.audit.contrast_warnings.is_empty());
        assert!(downgraded.manifest.tokens.is_none());
        assert!(downgraded.manifest.extensions.is_empty());
        assert_eq!(
            downgraded
                .manifest
                .zones
                .notification_drawer
                .frame
                .unwrap()
                .effective_style(),
            DrawerFrameStyle::Chamfer
        );
        let mut broken = raw.clone();
        broken["zones"]["topbar"]["background"] =
            json!({"type":"linear","stops":[["#000000",0],["#FFFFFF",1]]});
        assert!(serde_json::from_value::<LegacyManifest>(broken).is_err());
        broken = raw;
        broken["decorations"]["sidebar"][0]["width"] = json!("100%");
        assert!(serde_json::from_value::<LegacyManifest>(broken).is_err());
    }

    #[test]
    fn extension_validation_names_the_exact_layer_field() {
        let png = png_pixel();
        for (field, value) in [
            ("width", json!("0%")),
            ("width", json!("-2%")),
            ("width", json!("501%")),
            ("width", json!("wide%")),
            ("height", json!(0)),
            ("focal_point", json!([0.5, 1.01])),
            ("focal_point", json!([0.5])),
            ("fade.left", json!({"start":0.8,"end":0.7})),
            ("fade.right", json!({"start":0.8,"end":1.1})),
            ("tint.strength", json!(1.1)),
            ("scale", json!(-1)),
            ("src", json!("assets/missing.png")),
        ] {
            let mut skin = dual_compatible_manifest();
            set_json_path(
                &mut skin["extensions"]["layers"]["sidebar"][0],
                &field.split('.').collect::<Vec<_>>(),
                value,
            );
            let error =
                parse_and_validate_skin_pack(ID, &archive(&skin, &[("assets/art.png", &png)]))
                    .unwrap_err();
            assert_eq!(
                error.field_path.as_deref(),
                Some(format!("extensions.layers.sidebar.0.{field}").as_str()),
                "{error}"
            );
            assert_eq!(
                error.kind,
                if field == "src" {
                    SkinPackErrorKind::InvalidAssetReference
                } else {
                    SkinPackErrorKind::InvalidManifest
                }
            );
            assert!(error.line.is_some());
        }
        let mut skin = dual_compatible_manifest();
        skin["extensions"]["layers"]["drawer_bg"][0]["src"] = json!("assets/second.png");
        let large = png_header(2560, 2560);
        let error = parse_and_validate_skin_pack(
            ID,
            &archive(
                &skin,
                &[("assets/art.png", &large), ("assets/second.png", &large)],
            ),
        )
        .unwrap_err();
        assert_eq!(error.kind, SkinPackErrorKind::ResourceLimit);
        assert_eq!(error.entry.as_deref(), Some("assets/second.png"));
        assert_eq!(
            error.field_path.as_deref(),
            Some("extensions.layers.drawer_bg.0.src")
        );
    }

    #[test]
    fn extended_fill_audit_and_copy_preserve_the_original_extensions() {
        let mut skin = dual_compatible_manifest();
        skin["zones"]["topbar"]["background"] = json!("#22162D");
        skin["extensions"]["fills"]["topbar_bg"] = json!({
            "type": "linear", "stops": [["#604E63",0],["#624F66",0.5],["#604B64",1]]
        });
        skin["overrides"]["zones.topbar.text"] = json!("#B28AA9");
        let png = png_pixel();
        let pack =
            parse_and_validate_skin_pack(ID, &archive(&skin, &[("assets/art.png", &png)])).unwrap();
        assert!(
            pack.audit
                .contrast_warnings
                .iter()
                .any(|warning| warning.field_path == "zones.topbar.text")
        );
        let repaired = auto_brighten_skin_pack(&pack).unwrap();
        assert!(repaired.audit.contrast_warnings.is_empty());
        let raw = original_manifest(&repaired).unwrap();
        assert_eq!(raw["extensions"], skin["extensions"]);
        assert_eq!(raw["tokens"], skin["tokens"]);
        assert_eq!(raw["zones"], skin["zones"]);
        assert_ne!(raw["overrides"], skin["overrides"]);
        assert_eq!(repaired.assets, pack.assets);
        assert!(
            contrast_ratio(repaired.manifest.zones.topbar.text.unwrap(), 0x22162dff)
                >= MIN_CONTRAST
        );

        let root = tempfile::tempdir().unwrap();
        install_skin_pack(
            root.path(),
            ID,
            &repaired.raw_zip_bytes,
            InstallConflictPolicy::Reject,
        )
        .unwrap();
        let copy = install_skin_pack(
            root.path(),
            ID,
            &repaired.raw_zip_bytes,
            InstallConflictPolicy::KeepBoth,
        )
        .unwrap();
        let copied = load_installed_skin(root.path(), &copy).unwrap();
        assert_eq!(copied.manifest.id.as_deref(), Some(copy.as_str()));
        assert_eq!(
            original_manifest(&copied).unwrap()["extensions"],
            skin["extensions"]
        );
        assert_eq!(copied.manifest.tokens, repaired.manifest.tokens);
        assert_eq!(copied.assets, repaired.assets);

        // A dark fallback and a modern gradient spanning midtones can
        // rule out every shared ink color.
        skin["zones"]["topbar"]["background"] = json!("#000000");
        skin["extensions"]["fills"]["topbar_bg"] = json!({
            "type": "linear", "stops": [["#777777", 0], ["#FFFFFF", 1]]
        });
        let impossible =
            parse_and_validate_skin_pack(ID, &archive(&skin, &[("assets/art.png", &png)])).unwrap();
        assert_eq!(
            auto_brighten_skin_pack(&impossible).unwrap_err().kind,
            SkinPackErrorKind::ContrastUnrepairable
        );
    }

    #[test]
    fn generated_guide_contains_a_valid_dual_compatible_manifest() {
        let doc = render_skin_spec(Path::new("/matou"));
        assert_eq!(doc.matches("具象插画禁止使用 `fit: \"fill\"`").count(), 2);
        assert!(doc.contains("`cover` + `focal_point`"));
        for slot in ExtendedLayersSpec::SLOTS {
            assert!(doc.contains(&format!("`{slot}`")), "{slot}");
        }
        let example = doc
            .split(
                "```json
",
            )
            .nth(1)
            .unwrap()
            .split(
                "
```",
            )
            .next()
            .unwrap();
        let png = png_pixel();
        let pack = parse_and_validate_skin_pack(
            "evening-paper",
            &zip_entries(&[
                (MANIFEST_FILE, example.as_bytes()),
                ("assets/paper.png", &png),
            ]),
        )
        .unwrap();
        assert!(
            pack.audit.contrast_warnings.is_empty(),
            "{:?}",
            pack.audit.contrast_warnings
        );
    }

    #[test]
    fn rename_replaces_only_the_top_level_name_and_publishes_a_new_file() {
        let root = tempfile::tempdir().unwrap();
        let manifest = r##"{
  "schema": "matou-skin/v2",
  "id": "declared-id",
  "na\u006de" : "Old name",
  "zones": {"terminal": {"background": "#332211"}},
  "tokens": { "radius_md" : 1.3e1, "future_token": "\u2605" },
  "extensions": {"future": { "name": "Old name", "value": 1.00 }},
  "unknown": {"name": "Old name", "items": [ true, null, 3 ]}
}
"##;
        let png = png_pixel();
        let assets = [
            ("assets/art.png", png.as_slice()),
            ("assets/extra.json", br#"{"note":"Keep me"}"#.as_slice()),
        ];
        let original = zip_entries(&[(MANIFEST_FILE, manifest.as_bytes()), assets[0], assets[1]]);
        install_skin_pack(root.path(), ID, &original, InstallConflictPolicy::Reject).unwrap();
        let directory = skins_directory(root.path());
        let path = skin_path(&directory, ID);
        let before = root.path().join("original-link");
        fs::hard_link(&path, &before).unwrap();
        let config = ThemeConfig {
            active_skin: Some(ID.into()),
            ..ThemeConfig::default()
        };
        write_theme_config(root.path(), &config).unwrap();

        let name = "星夜 🪐 \"引号\" \\";
        let entry = rename_skin_pack(root.path(), ID, &format!("  {name}  ")).unwrap();
        assert_eq!(entry.id, ID);
        assert_eq!(entry.path, path);
        assert_eq!(entry.manifest.unwrap().name, name);
        assert_eq!(read_theme_config(root.path()).unwrap(), config);
        let updated = load_installed_skin(root.path(), ID).unwrap();
        assert_eq!(updated.manifest.id.as_deref(), Some("declared-id"));
        let expected = manifest.replacen("\"Old name\"", &serde_json::to_string(name).unwrap(), 1);
        assert_eq!(
            original_manifest_bytes(&updated).unwrap(),
            expected.as_bytes()
        );
        for (asset, bytes) in assets {
            assert_eq!(updated.assets[asset], bytes);
        }
        assert_eq!(fs::read(before).unwrap(), original);
        assert_eq!(fs::read(&path).unwrap(), updated.raw_zip_bytes);
        assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
    }

    #[test]
    fn invalid_skin_renames_leave_the_original_bytes_intact() {
        let root = tempfile::tempdir().unwrap();
        let original = archive(&manifest(json!({})), &[]);
        install_skin_pack(root.path(), ID, &original, InstallConflictPolicy::Reject).unwrap();
        let path = skin_path(&skins_directory(root.path()), ID);
        for name in ["  ", &"🪐".repeat(81)] {
            let error = rename_skin_pack(root.path(), ID, name).unwrap_err();
            assert_eq!(error.kind, SkinPackErrorKind::InvalidManifest);
            assert_eq!(error.field_path.as_deref(), Some("name"));
            assert_ne!(error.message_zh, error.message_en);
            assert_eq!(fs::read(&path).unwrap(), original);
        }
        assert_eq!(
            rename_skin_pack(root.path(), "../outside", "Valid")
                .unwrap_err()
                .kind,
            SkinPackErrorKind::InvalidId
        );
        assert_eq!(
            rename_skin_pack(root.path(), "missing", "Valid")
                .unwrap_err()
                .kind,
            SkinPackErrorKind::Io
        );
        rename_skin_pack(root.path(), ID, &"🪐".repeat(80)).unwrap();
        fs::write(&path, b"broken").unwrap();
        assert_eq!(
            rename_skin_pack(root.path(), ID, "Valid").unwrap_err().kind,
            SkinPackErrorKind::InvalidZip
        );
        assert_eq!(fs::read(path).unwrap(), b"broken");
    }

    #[test]
    fn stretch_audit_reports_explicit_fill_paths_and_keeps_import_enabled() {
        let root = tempfile::tempdir().unwrap();
        let mut skin = manifest(json!({}));
        skin["decorations"] = json!({
            "sidebar": [{"src": "art.png"}, {"src": "art.png", "fit": "fill"}],
            "canvas": [{"src": "art.png", "fit": "contain"}],
            "notification_drawer": [{"src": "art.png", "kind": "footer-decal", "fit": "fill"}]
        });
        skin["extensions"] = json!({"layers": {
            "topbar_bg": [{"src": "art.png", "fit": "fill"}],
            "terminal_bg": [{"src": "art.png", "fit": "cover"}]
        }});
        let png = png_pixel();
        let bytes = archive(&skin, &[("art.png", &png)]);
        install_skin_pack(root.path(), ID, &bytes, InstallConflictPolicy::Reject).unwrap();
        let installed = load_installed_skin(root.path(), ID).unwrap();
        assert!(installed.audit.security_ok);
        assert_eq!(
            installed.audit.stretch_warnings,
            [
                "decorations.sidebar[1]",
                "decorations.notification_drawer[0]",
                "extensions.layers.topbar_bg[0]",
            ]
        );
        skin["decorations"]["sidebar"][1]["fit"] = json!("contain");
        skin["decorations"]["notification_drawer"][0]["fit"] = json!("cover");
        skin["extensions"]["layers"]["topbar_bg"][0]["fit"] = json!("cover");
        let no_stretch =
            parse_and_validate_skin_pack(ID, &archive(&skin, &[("art.png", &png)])).unwrap();
        assert!(no_stretch.audit.stretch_warnings.is_empty());
        assert_eq!(
            installed.audit.contrast_warnings,
            no_stretch.audit.contrast_warnings
        );
    }

    #[test]
    fn parses_valid_v2_skin_pack_and_computes_wcag_audit() {
        let manifest = manifest(json!({
            "sidebar": {
                "background": {"type": "linear", "angle": 180, "stops": [["#000000", 0], ["#232323", 0.5], ["#000000", 1]]},
                "text": "#FFFFFF"
            }
        }));
        let png = png_pixel();
        let assets: &[(&str, &[u8])] = &[
            ("assets/art.png", &png),
            ("assets/badge.svg", br##"<svg xmlns="http://www.w3.org/2000/svg"><path fill="#FF0000"/><path fill="#0000FF"/></svg>"##),
        ];
        let pack = parse_and_validate_skin_pack(ID, &archive(&manifest, assets)).unwrap();
        assert!(pack.audit.security_ok);
        assert!(pack.audit.contrast_warnings.is_empty());
        assert_eq!(pack.assets.len(), 2);
        assert_eq!(pack.audit.asset_statuses.len(), 2);
    }

    #[test]
    fn rejects_path_traversal_oversized_zip_bad_ext_and_unsafe_svg() {
        let manifest = manifest(json!({}));
        for assets in [
            vec![("../evil.png", b"".as_slice())],
            vec![("assets/A.json", b""), ("assets/a.json", b"")],
            vec![("assets/a.json", b""), ("assets/./a.json", b"")],
            vec![("evil.js", b"")],
        ] {
            assert!(
                parse_and_validate_skin_pack(ID, &archive(&manifest, &assets)).is_err(),
                "{assets:?}"
            );
        }
        for svg in [
            "<svg><script/></svg>",
            "<svg onclick = 'bad()'/>",
            "<svg><foreignObject/></svg>",
            "<svg><image href='http://example.org/a.png'/></svg>",
            "<!DOCTYPE svg [<!ENTITY a 'boom'>]><svg/>",
        ] {
            assert!(
                parse_and_validate_skin_pack(
                    ID,
                    &archive(&manifest, &[("bad.svg", svg.as_bytes())])
                )
                .is_err(),
                "{svg}"
            );
        }
        assert!(parse_and_validate_skin_pack(ID, &vec![0; 15 * 1024 * 1024 + 1]).is_err());
        let names: Vec<_> = (0..64).map(|n| format!("{n}.json")).collect();
        let assets: Vec<_> = names
            .iter()
            .map(|name| (name.as_str(), b"".as_slice()))
            .collect();
        assert!(parse_and_validate_skin_pack(ID, &archive(&manifest, &assets)).is_err());
    }

    #[test]
    fn detects_low_contrast_and_auto_brighten_repackages_valid_zip() {
        let bytes = archive(
            &manifest(json!({
                "card": {"header_bg": "#1F1F1F", "title_text": "#555555"}
            })),
            &[("assets/sample.json", b"{}")],
        );
        let pack = parse_and_validate_skin_pack(ID, &bytes).unwrap();
        assert_eq!(pack.audit.contrast_warnings.len(), 1);
        let repaired = auto_brighten_skin_pack(&pack).unwrap();
        let roundtrip = parse_and_validate_skin_pack(ID, &repaired.raw_zip_bytes).unwrap();
        assert!(roundtrip.audit.contrast_warnings.is_empty());
        assert!(
            contrast_ratio(
                roundtrip.manifest.zones.card.title_text.unwrap(),
                0x1f1f1fff
            ) >= 7.0
        );
        assert_eq!(pack.assets, roundtrip.assets);
    }

    #[test]
    fn slug_validation_rejects_reserved_names_and_handles_copy_suffix() {
        let root = tempfile::tempdir().unwrap();
        for id in ["CON", "NUL", "con", "nul", "com1", "../outside", "-test"] {
            assert!(!is_valid_skin_id(id), "{id}");
        }
        let bytes = archive(&manifest(json!({})), &[]);
        assert_eq!(
            install_skin_pack(root.path(), ID, &bytes, InstallConflictPolicy::KeepBoth).unwrap(),
            ID
        );
        let copy =
            install_skin_pack(root.path(), ID, &bytes, InstallConflictPolicy::KeepBoth).unwrap();
        assert_eq!(copy, format!("{ID}-2"));
        assert_eq!(
            load_installed_skin(root.path(), &copy)
                .unwrap()
                .manifest
                .id
                .as_deref(),
            Some(copy.as_str())
        );
    }

    #[test]
    fn theme_config_migrates_legacy_preference_and_persists_active_skin() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("theme.json");
        fs::write(&path, br#"{"preference":"dark"}"#).unwrap();
        let mut config = read_theme_config(root.path()).unwrap();
        assert_eq!(config.preference, ThemePreferenceValue::Dark);
        assert_eq!(config.active_skin, None);
        config.active_skin = Some(ID.into());
        write_theme_config(root.path(), &config).unwrap();
        assert_eq!(read_theme_config(root.path()).unwrap(), config);
        for damaged in [b"{broken".as_slice(), br#"["dark",null]"#] {
            fs::write(&path, damaged).unwrap();
            assert_eq!(
                read_theme_config(root.path()).unwrap(),
                ThemeConfig::default()
            );
        }
    }

    #[test]
    fn agent_prompt_and_spec_embed_resolved_data_root_not_hardcoded_home() {
        let root = tempfile::tempdir().unwrap();
        let custom = root.path().join("custom root");
        let path = sync_skin_spec_doc(&custom).unwrap();
        let doc = fs::read_to_string(&path).unwrap();
        assert!(doc.contains(custom.join("skins").to_str().unwrap()));
        assert!(doc.contains("Compress-Archive"));
        assert!(doc.contains("`water_color` | 可选颜色，会话恢复水波纹主色"));
        assert!(
            doc.contains("260px")
                && doc.contains("48px")
                && doc.contains("40px")
                && doc.contains("38px")
        );
        assert!(doc.contains("`mt skin check <path.matouskin>`"));
        let internal_destination = custom.join("skins").join("<slug>.matouskin");
        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            let prompt = build_agent_skin_prompt(&custom, locale);
            assert!(prompt.contains(path.to_str().unwrap()));
            assert!(
                !prompt.contains(internal_destination.to_str().unwrap()),
                "prompt must not tell agents to write directly into the internal skins directory"
            );
            let commands = if windows_absolute(&custom.to_string_lossy()) {
                ["GetFolderPath('Desktop')", "Compress-Archive"]
            } else {
                ["$HOME/Desktop", "mktemp -d"]
            };
            for command in commands {
                assert!(prompt.contains(command));
            }
            assert!(prompt.contains("4.5:1"));
            assert!(prompt.contains("focal_point"));
            assert!(prompt.contains("mt skin check"));
            assert!(prompt.contains(locale.text("导入皮肤", "Import Skin")));
            for guidance in match locale {
                InterfaceLocale::Chinese => [
                    "视觉素材来源",
                    "本地图片或参考图",
                    "AI 生图工具、MCP 或 Skill",
                    "生图提示词和建议比例",
                    "外部生图工具生成后把图片路径发给你",
                    "不要用粗糙的手写 SVG 硬画写实人物或复杂油画",
                    "纯配色与矢量皮肤不需要生图工具",
                ],
                InterfaceLocale::English => [
                    "Visual asset sources",
                    "local images or references I provide",
                    "AI image generator, MCP tool, or skill",
                    "prompts and suggested aspect ratios",
                    "external image generator and send you the image paths",
                    "Avoid crude hand-written SVG for realistic people or complex paintings",
                    "This route works without image generation",
                ],
            } {
                assert!(prompt.contains(guidance), "missing guidance: {guidance}");
            }
            let (first, second, third, import_step) = match locale {
                InterfaceLocale::Chinese => ("第 1 步", "第 2 步", "第 3 步", "导入皮肤"),
                InterfaceLocale::English => ("Step 1", "Step 2", "Step 3", "Import Skin"),
            };
            assert!(prompt.find(first).unwrap() < prompt.find(second).unwrap());
            assert!(prompt.find(second).unwrap() < prompt.find(third).unwrap());
            assert!(prompt.find(third).unwrap() < prompt.find(import_step).unwrap());
            // Windows resolves a rooted path without a drive using the current drive.
            let posix_spec = "/tmp/matou-custom/skins/SKIN_SPEC.md";
            let posix = build_agent_skin_prompt_for_spec(posix_spec, locale);
            assert!(posix.contains(posix_spec));
            assert!(posix.contains("$HOME/Desktop"));
            assert!(posix.contains("mktemp -d"));
            let windows = build_agent_skin_prompt(Path::new(r"C:\Matou Data"), locale);
            assert!(windows.contains(r"C:\Matou Data\skins\SKIN_SPEC.md"));
            assert!(!windows.contains(r"C:\Matou Data\skins\<slug>.matouskin"));
            assert!(windows.contains("GetFolderPath('Desktop')"));
            assert!(windows.contains("Compress-Archive"));
        }
    }

    #[test]
    fn critical_skin_check_rejects_invisible_fields_but_retains_soft_warnings() {
        for (zones, extensions, field) in [
            (
                json!({"terminal":{"background":"#000000","foreground":"#000000"}}),
                json!({}),
                "zones.terminal.foreground",
            ),
            (
                json!({"terminal":{"foreground":"#00000000"}}),
                json!({}),
                "zones.terminal.foreground",
            ),
            (
                json!({"topbar":{"text":"#FFFFFF"}}),
                json!({}),
                "zones.topbar.text",
            ),
            (
                json!({"topbar":{"icon":"#FFFFFF"}}),
                json!({}),
                "zones.topbar.icon",
            ),
            (
                json!({"topbar":{"window_controls_fg":"#FFFFFF00"}}),
                json!({}),
                "zones.topbar.window_controls_fg",
            ),
            (
                json!({"sidebar":{"text":"#FFFFFF00"}}),
                json!({}),
                "zones.sidebar.text",
            ),
            (
                json!({"popover":{"text":"#FFFFFF","background":"#FFFFFF"}}),
                json!({}),
                "zones.popover.text",
            ),
            (
                json!({}),
                json!({"fills":{"topbar_bg":"#15171B"}}),
                "zones.topbar.text",
            ),
            (
                json!({}),
                json!({"fills":{"terminal_bg":"#2F3547"}}),
                "extensions.fills.terminal_bg",
            ),
        ] {
            let mut raw = manifest(zones);
            raw["extensions"] = extensions;
            let pack = parse_and_validate_skin_pack(ID, &archive(&raw, &[])).unwrap();
            let error = check_critical_skin_contrast(&pack.manifest).unwrap_err();
            assert_eq!(error.kind, SkinPackErrorKind::UnreadableSurface);
            for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
                let diagnostic = error.diagnostic(locale);
                assert!(diagnostic.contains(field), "{diagnostic}");
                assert!(diagnostic.contains("1.00:1"), "{diagnostic}");
            }
        }

        for zones in [
            json!({}),
            json!({"terminal":{"background":"#000000"}}),
            json!({"terminal":{"foreground":"#959595","background":"#FFFFFF"}}),
        ] {
            let pack = parse_and_validate_skin_pack(ID, &archive(&manifest(zones), &[])).unwrap();
            check_critical_skin_contrast(&pack.manifest).unwrap();
            if pack.manifest.zones.terminal.foreground.is_some() {
                assert_eq!(pack.audit.contrast_warnings.len(), 1);
            }
        }
    }

    #[test]
    fn windows_packaging_escapes_single_quotes_and_protects_the_previous_file() {
        let (_, command) = packaging_commands(r"C:\用户\A's ‘studio’\skins\orbit.matouskin");
        assert!(command.contains(r"'C:\用户\A''s ‘‘studio’’\skins\orbit.matouskin'"));
        assert!(command.contains("[IO.File]::Replace($tmp, $dest, $backup)"));
        assert!(command.contains("[IO.File]::Move($backup, $dest)"));
        assert!(command.contains("$attempt -le 3"));
        assert!(command.contains("Start-Sleep -Milliseconds 150"));
        assert!(command.contains("Original saved at $backup"));
        assert!(command.contains("finally"));
        assert!(!command.contains("[IO.File]::Delete($dest)"));
    }

    fn jpeg_header(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"\xff\xd8\xff\xe0\x00\x04\x00\x00\xff\xc0\x00\x0b\x08".to_vec();
        bytes.extend(height.to_be_bytes());
        bytes.extend(width.to_be_bytes());
        bytes.extend([1, 1, 0x11, 0]);
        bytes
    }

    fn webp_header(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let padding = data.len() % 2;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((12 + data.len() as u32 + padding as u32).to_le_bytes());
        bytes.extend(b"WEBP");
        bytes.extend(kind);
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        bytes.extend(std::iter::repeat_n(0, padding));
        bytes
    }

    #[test]
    fn bitmap_dimensions_enforce_each_format_and_total_pixel_budget() {
        let manifest = manifest(json!({}));
        let png = png_header(2561, 1);
        let jpeg = jpeg_header(1, 2561);
        let mut lossy = b"\0\0\0\x9d\x01\x2a".to_vec();
        lossy.extend(2561u16.to_le_bytes());
        lossy.extend(1u16.to_le_bytes());
        let mut lossless = vec![0x2f];
        lossless.extend(2560u32.to_le_bytes());
        let extended = [0, 0, 0, 0, 0, 10, 0, 0, 0, 0];
        for (name, bytes) in [
            ("large.png", png),
            ("large.JPEG", jpeg),
            ("large.webp", webp_header(b"VP8 ", &lossy)),
            ("large.webp", webp_header(b"VP8L", &lossless)),
            ("large.webp", webp_header(b"VP8X", &extended)),
        ] {
            let error = parse_and_validate_skin_pack(ID, &archive(&manifest, &[(name, &bytes)]))
                .unwrap_err();
            assert_eq!(error.kind, SkinPackErrorKind::ResourceLimit, "{error}");
            assert_eq!(error.entry.as_deref(), Some(name));
        }
        let a = png_header(2560, 2560);
        let b = jpeg_header(2400, 2400);
        let error =
            parse_and_validate_skin_pack(ID, &archive(&manifest, &[("a.png", &a), ("b.jpg", &b)]))
                .unwrap_err();
        assert!(error.message_en.contains("12,000,000"), "{error}");
        assert_eq!(
            parse_and_validate_skin_pack(ID, &archive(&manifest, &[("bad.png", b"PNG")]))
                .unwrap_err()
                .kind,
            SkinPackErrorKind::InvalidBitmap
        );
        let bytes = archive(
            &manifest,
            &[
                ("a.png", &a),
                ("b.jpg", &jpeg_header(2200, 2400)),
                ("c.webp", &webp_header(b"VP8L", &[0x2f, 0, 0, 0, 0])),
            ],
        );
        let pack = parse_and_validate_skin_pack(ID, &bytes).unwrap();
        assert_eq!(pack.audit.asset_statuses[2].dimensions, Some((1, 1)));
    }

    #[test]
    fn zip_rejects_truncation_duplicate_central_entries_links_and_expanded_limit() {
        let skin = manifest(json!({}));
        let bytes = archive(&skin, &[("first.json", b"A"), ("other.json", b"B")]);
        assert_eq!(
            parse_and_validate_skin_pack(ID, &bytes[..bytes.len() - 5])
                .unwrap_err()
                .kind,
            SkinPackErrorKind::InvalidZip
        );
        let mut duplicate = bytes.clone();
        let locations: Vec<_> = duplicate
            .windows(b"other.json".len())
            .enumerate()
            .filter_map(|(pos, name)| (name == b"other.json").then_some(pos))
            .collect();
        assert_eq!(locations.len(), 2);
        for pos in locations {
            duplicate[pos..pos + b"first.json".len()].copy_from_slice(b"first.json");
        }
        assert_eq!(
            parse_and_validate_skin_pack(ID, &duplicate)
                .unwrap_err()
                .kind,
            SkinPackErrorKind::DuplicateEntry
        );
        for unsafe_name in [
            "/var/bad.json",
            r"C:\bad.json",
            r"assets\..\bad.json",
            "assets/trap.json:stream",
            "con.json",
        ] {
            assert_eq!(
                parse_and_validate_skin_pack(ID, &archive(&skin, &[(unsafe_name, b"")]))
                    .unwrap_err()
                    .kind,
                SkinPackErrorKind::UnsafePath
            );
        }
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file(MANIFEST_FILE, options).unwrap();
        serde_json::to_writer(&mut writer, &skin).unwrap();
        writer
            .add_symlink("asset.png", "../outside.png", options)
            .unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        assert_eq!(
            parse_and_validate_skin_pack(ID, &bytes).unwrap_err().kind,
            SkinPackErrorKind::UnsafePath
        );

        let huge = vec![0; MAX_UNCOMPRESSED_BYTES];
        let bytes = archive(&skin, &[("large.json", &huge)]);
        assert_eq!(
            parse_and_validate_skin_pack(ID, &bytes).unwrap_err().kind,
            SkinPackErrorKind::ResourceLimit
        );
    }

    #[test]
    fn manifest_errors_are_copyable_and_overrides_are_whitelisted() {
        for (raw, line) in [
            (
                b"{\n\"schema\":\"wrong\",\n\"name\":\"Orbit\"\n}".as_slice(),
                2,
            ),
            (b"{\n\"schema\":\"matou-skin/v2\"\n}", 3),
            (b"{\n\"schema\":\"matou-skin/v2\", \"name\":\"\xff\"\n}", 2),
            (
                br##"{
"schema": "matou-skin/v2",
"name": "Orbit",
"zones": {"terminal": {"background":"#12345G"}}
}"##
                .as_slice(),
                4,
            ),
        ] {
            let bytes = zip_entries(&[(MANIFEST_FILE, raw)]);
            let error = parse_and_validate_skin_pack(ID, &bytes).unwrap_err();
            assert_eq!(error.kind, SkinPackErrorKind::InvalidManifest);
            assert_eq!(error.line, Some(line), "{error}");
            assert!(
                error
                    .diagnostic(InterfaceLocale::Chinese)
                    .contains(&format!("skin.json:{line}:"))
            );
        }
        let mut skin = manifest(json!({"canvas":{"split_divider":"#AA22Bb"}}));
        skin["overrides"] = json!({
            "zones.canvas.split_divider": "#1234AB80",
            "zones.notification_drawer.frame.stroke_width": 1.25,
            "zones.popover.typo": true,
        });
        let pack = parse_and_validate_skin_pack(ID, &archive(&skin, &[])).unwrap();
        assert_eq!(pack.manifest.zones.canvas.split_divider, Some(0x1234ab80));
        assert_eq!(
            pack.manifest
                .zones
                .notification_drawer
                .frame
                .unwrap()
                .stroke_width,
            Some(1.25)
        );
        assert_eq!(pack.audit.unknown_override_paths, ["zones.popover.typo"]);
        skin["overrides"]["zones.canvas.split_divider"] = json!("blue");
        let error = parse_and_validate_skin_pack(ID, &archive(&skin, &[])).unwrap_err();
        assert_eq!(
            error.field_path.as_deref(),
            Some("zones.canvas.split_divider")
        );
    }

    #[test]
    fn canvas_water_tint_is_optional_and_can_be_overridden() {
        let legacy = manifest(json!({"canvas": {"split_divider": "#AA22BB"}}));
        let pack = parse_and_validate_skin_pack(ID, &archive(&legacy, &[])).unwrap();
        assert_eq!(pack.manifest.zones.canvas.water_color, None);
        assert!(OVERRIDE_PATHS.contains(&"zones.canvas.water_color"));

        let mut skin = manifest(json!({"canvas": {"water_color": "#C9372A"}}));
        let pack = parse_and_validate_skin_pack(ID, &archive(&skin, &[])).unwrap();
        assert_eq!(pack.manifest.zones.canvas.water_color, Some(0xc9372aff));
        skin["overrides"] = json!({"zones.canvas.water_color": "#8F201D80"});
        let pack = parse_and_validate_skin_pack(ID, &archive(&skin, &[])).unwrap();
        assert_eq!(pack.manifest.zones.canvas.water_color, Some(0x8f201d80));
        assert!(pack.audit.unknown_override_paths.is_empty());
    }

    #[test]
    fn gradient_and_decorations_validate_and_round_trip_authoring_values() {
        let fill =
            json!({"type":"linear","stops":[["#aBcDeF",0],["#10203040",0.5],["#654321",0.5]]});
        let mut skin = manifest(json!({
            "sidebar": {"background": fill, "backdrop": "solid"},
            "terminal": {"ansi": vec!["#fFeEDD"; 16], "cursor_style": "block-hollow"},
            "notification_drawer": {"frame": {"stroke":"#122334","enabled":true,"cut_size":12}},
        }));
        skin["decorations"] = json!({"sidebar":[{
            "src": "assets/./art.png", "anchor":"top-right", "offset":[12, -5], "opacity":0.34,
            "fade_bottom":{"start":0.5,"end":1}, "tint":{"color":"#902210","strength":0.25}
        }]});
        let png = png_header(150, 200);
        let pack =
            parse_and_validate_skin_pack(ID, &archive(&skin, &[("assets/art.png", &png)])).unwrap();
        assert_eq!(pack.manifest.decorations.sidebar[0].src, "assets/art.png");
        assert_eq!(pack.manifest.zones.terminal.ansi, Some([0xffeeddff; 16]));
        assert_eq!(
            pack.manifest.zones.sidebar.background,
            Some(SkinFill::LinearGradient {
                angle_deg: 180.0,
                stops: vec![(0xabcdefff, 0.0), (0x10203040, 0.5), (0x654321ff, 0.5)]
            })
        );
        assert_eq!(
            serde_json::from_value::<SkinManifest>(serde_json::to_value(&pack.manifest).unwrap())
                .unwrap(),
            pack.manifest
        );
        for stops in [
            json!([["#121212", 0]]),
            json!([["#121212", 0.7], ["#111111", 0.4]]),
            json!([["#121212", -0.1], ["#111111", 1.0]]),
        ] {
            skin["zones"]["sidebar"]["background"]["stops"] = stops;
            assert_eq!(
                parse_and_validate_skin_pack(ID, &archive(&skin, &[]))
                    .unwrap_err()
                    .kind,
                SkinPackErrorKind::InvalidManifest
            );
        }
    }

    #[test]
    fn svg_references_remain_local_and_diagnostics_have_line_numbers() {
        let local = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
<defs><linearGradient id="ink"><stop stop-color="#f00"/></linearGradient></defs>
<style><![CDATA[.label { fill: url(#ink); }]]></style>
<path id="badge" d="M0 0H20V10Z" fill="url(#ink)"/><use xlink:href="&#35;badge"/>
</svg>"##;
        validate_svg("art.svg", local).unwrap();
        for body in [
            "<image href='&#x68;ttps://example.org/b.png'/>",
            "<image href='//example.org/b.png'/>",
            "<image href='file:///image.png'/>",
            "<image href='../image.png'/>",
            "<image href='data:image/png;base64,AAAA'/>",
            "<g xml:base='relative/'/>",
            "<svg:script/>",
            "<g m:onload='noop()'/>",
            "<g style='fill: url(relative.svg#ink)'/>",
            "<style>.a {fill: u<![CDATA[rl(//example.org/ink)]]>}</style>",
            "<animate attributeName='href' to='relative.svg'/>",
        ] {
            let svg = format!("<svg>\n{body}\n</svg>");
            let error = validate_svg("art.svg", svg.as_bytes()).unwrap_err();
            assert_eq!(error.kind, SkinPackErrorKind::UnsafeSvg);
            assert_eq!(error.line, Some(2), "{error}");
        }
    }

    #[test]
    fn repair_falls_back_to_aa_on_midtone_and_reports_unrepairable_gradient() {
        let skin = manifest(json!({"settings":{"background":"#777777","text":"#777777"}}));
        let pack = parse_and_validate_skin_pack(ID, &archive(&skin, &[])).unwrap();
        let repaired = auto_brighten_skin_pack(&pack).unwrap();
        assert!(repaired.audit.contrast_warnings.is_empty());
        assert_eq!(repaired.manifest.zones.settings.text, Some(BLACK));
        assert_eq!(
            repaired.manifest.zones.settings.background,
            Some(0x777777ff)
        );
        assert!((contrast_ratio(BLACK, 0x777777ff) - 4.6895).abs() < 0.001);

        let skin = manifest(json!({"sidebar":{
            "background":{"type":"linear","stops":[["#000000",0],["#ffffff",1]]},
            "text":"#777777"
        }}));
        let bytes = archive(&skin, &[]);
        let pack = parse_and_validate_skin_pack(ID, &bytes).unwrap();
        let error = auto_brighten_skin_pack(&pack).unwrap_err();
        assert_eq!(error.kind, SkinPackErrorKind::ContrastUnrepairable);
        assert_eq!(error.field_path.as_deref(), Some("zones.sidebar.text"));
        assert!(error.message_zh.contains("调整该区域背景"));
        assert!(error.message_en.contains("1.00:1"), "{error}");
        assert_eq!(error.best_contrast_ratio, Some(1.0));
        assert_eq!(pack.raw_zip_bytes, bytes);
    }

    #[test]
    fn contrast_uses_drawer_card_composite_and_rewrites_effective_override() {
        let mut skin = manifest(json!({
            "notification_drawer": {"background":"#000000","card_bg":"#FFFFFF80","card_body_text":"#888888"},
            "settings": {"background":"#000000","card_bg":"#FFFFFF","table_header_bg":"#00000080","table_header_text":"#000000"}
        }));
        skin["overrides"] = json!({"zones.notification_drawer.card_body_text":"#222222AA"});
        let pack = parse_and_validate_skin_pack(ID, &archive(&skin, &[])).unwrap();
        let warning = &pack.audit.contrast_warnings[0];
        assert_eq!(
            warning.field_path,
            "zones.notification_drawer.card_body_text"
        );
        assert_eq!(warning.background_color, 0x808080ff);
        assert_eq!(warning.foreground_color, 0x222222aa);
        let repaired = auto_brighten_skin_pack(&pack).unwrap();
        assert!(repaired.audit.contrast_warnings.is_empty());
        let json = original_manifest(&repaired).unwrap();
        assert_eq!(
            json["zones"]["notification_drawer"]["card_body_text"],
            "#888888"
        );
        assert_ne!(
            json["overrides"]["zones.notification_drawer.card_body_text"],
            "#222222AA"
        );
    }

    #[test]
    fn bundled_starry_night_is_a_valid_skin_pack() {
        let pack = parse_and_validate_skin_pack(STARRY_NIGHT_ID, STARRY_NIGHT_PACK).unwrap();
        assert_eq!(pack.manifest.id.as_deref(), Some(STARRY_NIGHT_ID));
        assert_eq!(pack.manifest.name, "梵高星空 · 星月夜");
        assert_eq!(
            pack.manifest.description.as_deref(),
            Some("梵高《星月夜》灵感配色，夜空深蓝与暖纸终端的撞色皮肤。")
        );
    }

    #[test]
    fn bundled_skin_is_editable_and_stays_deleted() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        assert!(seed_bundled_default_skins(root).unwrap());
        assert!(!root.join(THEME_PREFERENCE_FILE).exists());
        assert!(!seed_bundled_default_skins(root).unwrap());
        let entries = list_installed_skins(root);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, STARRY_NIGHT_ID);
        assert!(entries[0].error.is_none());
        let pack = load_installed_skin(root, STARRY_NIGHT_ID).unwrap();
        assert_eq!(pack.raw_zip_bytes.as_slice(), STARRY_NIGHT_PACK);
        rename_skin_pack(root, STARRY_NIGHT_ID, "My Starry Night").unwrap();
        assert_eq!(
            load_installed_skin(root, STARRY_NIGHT_ID)
                .unwrap()
                .manifest
                .name,
            "My Starry Night"
        );
        delete_skin_pack(root, STARRY_NIGHT_ID).unwrap();
        assert!(!seed_bundled_default_skins(root).unwrap());
        assert!(list_installed_skins(root).is_empty());
    }

    #[test]
    fn bundled_skin_seed_preserves_an_existing_pack_theme_and_marker_entries() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let mut custom = manifest(json!({}));
        custom["id"] = json!(STARRY_NIGHT_ID);
        let bytes = archive(&custom, &[]);
        install_skin_pack(root, STARRY_NIGHT_ID, &bytes, InstallConflictPolicy::Reject).unwrap();
        let theme = ThemeConfig {
            preference: ThemePreferenceValue::Dark,
            active_skin: None,
        };
        write_theme_config(root, &theme).unwrap();
        let marker = root.join(BUNDLED_SKINS_SEEDED_FILE);
        fs::write(&marker, br#"["another-skin"]"#).unwrap();

        assert!(!seed_bundled_default_skins(root).unwrap());
        assert_eq!(read_theme_config(root).unwrap(), theme);
        assert_eq!(
            fs::read(skin_path(&skins_directory(root), STARRY_NIGHT_ID)).unwrap(),
            bytes
        );
        assert_eq!(
            serde_json::from_slice::<Vec<String>>(&fs::read(&marker).unwrap()).unwrap(),
            ["another-skin", STARRY_NIGHT_ID]
        );
        delete_skin_pack(root, STARRY_NIGHT_ID).unwrap();
        assert!(!seed_bundled_default_skins(root).unwrap());
        assert!(list_installed_skins(root).is_empty());
    }

    #[test]
    fn damaged_seed_marker_does_not_restore_a_skin() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join(BUNDLED_SKINS_SEEDED_FILE);
        let truncated = br#"["starry-night""#;
        fs::write(&marker, truncated).unwrap();
        assert!(!seed_bundled_default_skins(root.path()).unwrap());
        assert!(!skins_directory(root.path()).exists());
        assert_eq!(fs::read(&marker).unwrap(), truncated);
    }

    #[cfg(unix)]
    #[test]
    fn bundled_skin_seed_does_not_leave_an_unmarked_pack() {
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let directory = ensure_skins_directory(root.path()).unwrap();
        let permissions = fs::metadata(root.path()).unwrap().permissions();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let result = seed_bundled_default_skins(root.path());
        fs::set_permissions(root.path(), permissions).unwrap();

        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(!skin_path(&directory, STARRY_NIGHT_ID).exists());
        assert!(!root.path().join(BUNDLED_SKINS_SEEDED_FILE).exists());
        assert!(seed_bundled_default_skins(root.path()).unwrap());
    }

    #[test]
    fn concurrent_bundled_skin_seeds_install_once() {
        let root = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            let seed = || seed_bundled_default_skins(root.path()).unwrap();
            let first = scope.spawn(seed);
            let second = scope.spawn(seed);
            assert_ne!(first.join().unwrap(), second.join().unwrap());
        });
        assert_eq!(list_installed_skins(root.path()).len(), 1);
    }

    #[test]
    fn storage_reads_overwrites_and_deletes_without_traversal() {
        let root = tempfile::tempdir().unwrap();
        assert!(list_installed_skins(root.path()).is_empty());
        let original = archive(&manifest(json!({})), &[]);
        install_skin_pack(root.path(), ID, &original, InstallConflictPolicy::Reject).unwrap();
        let directory = skins_directory(root.path());
        let outside = root.path().join("outside.matouskin");
        fs::write(&outside, b"untouched").unwrap();
        for id in [
            "../outside",
            "../../outside",
            ".",
            "nested/name",
            r"nested\name",
        ] {
            assert_eq!(
                delete_skin_pack(root.path(), id).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(fs::read(&outside).unwrap(), b"untouched");
        assert!(
            install_skin_pack(
                root.path(),
                ID,
                b"incomplete",
                InstallConflictPolicy::Overwrite
            )
            .is_err()
        );
        assert_eq!(fs::read(skin_path(&directory, ID)).unwrap(), original);
        let mut modified = manifest(json!({}));
        modified["name"] = json!("Orbit Updated");
        install_skin_pack(
            root.path(),
            ID,
            &archive(&modified, &[]),
            InstallConflictPolicy::Overwrite,
        )
        .unwrap();
        let entries = list_installed_skins(root.path());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].manifest.as_ref().unwrap().name, "Orbit Updated");
        fs::write(skin_path(&directory, "broken"), b"corrupt").unwrap();
        assert_eq!(
            list_installed_skins(root.path())[0]
                .error
                .as_ref()
                .unwrap()
                .kind,
            SkinPackErrorKind::InvalidZip
        );

        write_theme_config(
            root.path(),
            &ThemeConfig {
                preference: ThemePreferenceValue::Light,
                active_skin: Some(ID.into()),
            },
        )
        .unwrap();
        delete_skin_pack(root.path(), ID).unwrap();
        assert!(!skin_path(&directory, ID).exists());
        assert_eq!(
            read_theme_config(root.path()).unwrap(),
            ThemeConfig {
                preference: ThemePreferenceValue::Light,
                active_skin: None,
            }
        );
    }

    #[test]
    fn concurrent_keep_both_publishes_complete_distinct_packs() {
        let root = tempfile::tempdir().unwrap();
        let id = "x".repeat(64);
        let bytes = archive(&manifest(json!({})), &[]);
        let mut ids = std::thread::scope(|scope| {
            let install = || {
                install_skin_pack(root.path(), &id, &bytes, InstallConflictPolicy::KeepBoth)
                    .unwrap()
            };
            let a = scope.spawn(install);
            let b = scope.spawn(install);
            [a.join().unwrap(), b.join().unwrap()]
        });
        ids.sort();
        let copy = format!("{}-2", "x".repeat(62));
        assert_eq!(ids, [copy.clone(), id]);
        let pack = load_installed_skin(root.path(), &copy).unwrap();
        assert_eq!(pack.manifest.id.as_deref(), Some(copy.as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn skin_store_rejects_a_symlinked_directory_and_file() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = skin_path(outside.path(), ID);
        fs::write(&victim, b"untouched").unwrap();
        let directory = skins_directory(root.path());
        symlink(outside.path(), &directory).unwrap();
        assert!(seed_bundled_default_skins(root.path()).is_err());
        assert!(!root.path().join(BUNDLED_SKINS_SEEDED_FILE).exists());
        assert!(!skin_path(outside.path(), STARRY_NIGHT_ID).exists());
        assert!(delete_skin_pack(root.path(), ID).is_err());
        assert!(list_installed_skins(root.path()).is_empty());

        fs::remove_file(&directory).unwrap();
        fs::create_dir(&directory).unwrap();
        symlink(&victim, skin_path(&directory, ID)).unwrap();
        assert!(delete_skin_pack(root.path(), ID).is_err());
        let bytes = archive(&manifest(json!({})), &[]);
        assert!(
            install_skin_pack(root.path(), ID, &bytes, InstallConflictPolicy::Overwrite).is_err()
        );
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn published_shell_command_creates_and_overwrites_a_valid_pack_with_assets() {
        let root = tempfile::tempdir().unwrap();
        let data_root = root.path().join("Matou's agent data");
        let stage = root.path().join("stage");
        fs::create_dir_all(stage.join("assets")).unwrap();
        fs::write(
            stage.join(MANIFEST_FILE),
            serde_json::to_vec(&manifest(json!({}))).unwrap(),
        )
        .unwrap();
        let badge = "assets/badge.svg";
        let original = br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;
        let updated = br#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="16"/>"#;
        sync_skin_spec_doc(&data_root).unwrap();
        let destination = display_path(&data_root, Some("orbit-engine.matouskin"));
        let (sh, powershell) = packaging_commands(&destination);
        #[cfg(unix)]
        {
            for file in [".DS_Store", "assets/.DS_Store", "old.matouskin"] {
                fs::write(stage.join(file), b"junk").unwrap();
            }
            fs::create_dir(stage.join("__MACOSX")).unwrap();
            fs::write(stage.join("__MACOSX/asset.json"), b"junk").unwrap();
        }
        for expected in [original.as_slice(), updated.as_slice()] {
            fs::write(stage.join(badge), expected).unwrap();
            let result = if cfg!(windows) {
                std::process::Command::new("powershell.exe")
                    .args(["-NoProfile", "-NonInteractive", "-Command", &powershell])
                    .current_dir(&stage)
                    .output()
            } else {
                std::process::Command::new("sh")
                    .args(["-c", &sh])
                    .current_dir(&stage)
                    .output()
            }
            .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let pack = load_installed_skin(&data_root, ID).unwrap();
            assert_eq!(pack.assets[badge], expected);
            assert_eq!(pack.assets.len(), 1);
        }
        let directory = skins_directory(&data_root).join("directory.matouskin");
        fs::create_dir(&directory).unwrap();
        let (sh, powershell) = packaging_commands(&directory.to_string_lossy());
        let result = if cfg!(windows) {
            std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &powershell])
                .current_dir(&stage)
                .output()
        } else {
            std::process::Command::new("sh")
                .args(["-c", &sh])
                .current_dir(&stage)
                .output()
        }
        .unwrap();
        assert!(!result.status.success());
        assert_eq!(fs::read_dir(directory).unwrap().count(), 0);
    }
}
