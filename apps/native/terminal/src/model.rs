use serde::{Deserialize, Serialize};

/// A raw cell color. Default and indexed colors follow the active terminal theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum Color {
    Default,
    Palette(u8),
    Rgb(u32),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum CursorStyle {
    #[default]
    Bar = 0,
    Block = 1,
    Underline = 2,
    BlockHollow = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    pub cursor_accent: u32,
    pub selection_background: u32,
    /// Selection fill in 0xRRGGBBAA. None uses the legacy opaque RGB fill.
    #[serde(default)]
    pub selection_background_rgba: Option<u32>,
    /// Selected text color in 0xRRGGBB. None keeps the cell foreground.
    #[serde(default)]
    pub selection_foreground: Option<u32>,
    #[serde(default)]
    pub default_cursor_style: CursorStyle,
    /// Search match fill in 0xRRGGBBAA.
    #[serde(default = "default_search_match_background")]
    pub search_match_background: u32,
    /// Active search match fill in 0xRRGGBBAA.
    #[serde(default = "default_search_active_background")]
    pub search_active_background: u32,
    pub ansi: [u32; 16],
}

const fn default_search_match_background() -> u32 {
    0xffe792ff
}

const fn default_search_active_background() -> u32 {
    0xff9632ff
}

impl Theme {
    pub const LIGHT: Self = Self {
        foreground: 0x2f3547,
        background: 0xfcfcfd,
        cursor: 0xff7809,
        cursor_accent: 0xffffff,
        selection_background: 0xbfceff,
        selection_background_rgba: None,
        selection_foreground: None,
        default_cursor_style: CursorStyle::Bar,
        search_match_background: default_search_match_background(),
        search_active_background: default_search_active_background(),
        ansi: [
            0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xa0a1a7,
            0x4f525e, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0x383a42,
        ],
    };

    pub const DARK: Self = Self {
        foreground: 0xfafafa,
        background: 0x1b1b1b,
        cursor: 0xff7809,
        cursor_accent: 0x0d1117,
        selection_background: 0x264f78,
        selection_background_rgba: None,
        selection_foreground: None,
        default_cursor_style: CursorStyle::Bar,
        search_match_background: default_search_match_background(),
        search_active_background: default_search_active_background(),
        ansi: [
            0x484f58, 0xff7b72, 0x3fb950, 0xd29922, 0x58a6ff, 0xbc8cff, 0x39d353, 0xb1bac4,
            0x6e7681, 0xffa198, 0x56d364, 0xe3b341, 0x79c0ff, 0xd2a8ff, 0x56d364, 0xf0f6fc,
        ],
    };

    pub const fn effective_selection_rgba(self) -> u32 {
        match self.selection_background_rgba {
            Some(rgba) => rgba,
            None => (self.selection_background << 8) | 0xff,
        }
    }

    pub fn palette(self) -> [u32; 256] {
        let mut palette = [0; 256];
        palette[..16].copy_from_slice(&self.ansi);
        let levels = [0, 95, 135, 175, 215, 255];
        for (index, color) in palette[16..232].iter_mut().enumerate() {
            let (red, green, blue) = (
                levels[index / 36],
                levels[(index / 6) % 6],
                levels[index % 6],
            );
            *color = (red << 16) | (green << 8) | blue;
        }
        for (index, color) in palette[232..].iter_mut().enumerate() {
            let channel = 8 + 10 * index as u32;
            *color = channel * 0x010101;
        }
        palette
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::LIGHT
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    /// Invisible text remains available to selection, search, and copy.
    pub text: String,
    /// Whether this cell contains an explicit character, including a literal space.
    pub has_content: bool,
    /// 0 for the continuation cell after a wide glyph, otherwise 1 or 2.
    pub width: u8,
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
    pub underline: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub blink: bool,
    /// Ghostty SGR underline style (0 is none, 1 is single, 2 is double).
    pub underline_style: u8,
    pub underline_color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowMetadata {
    pub wrap: bool,
    pub wrap_continuation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCell {
    pub text: String,
    /// Whether this cell contains an explicit character, including a literal space.
    pub has_content: bool,
    /// 0 for the continuation cell after a wide glyph, otherwise 1 or 2.
    pub width: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    pub cells: Vec<HistoryCell>,
    pub metadata: RowMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scrollbar {
    pub offset: u64,
    pub total: u64,
    pub len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    pub row_metadata: Vec<RowMetadata>,
    /// Coordinates describe the viewport and are valid when cursor_has_position holds.
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub cursor_has_position: bool,
    pub cursor_visible: bool,
    pub cursor_style: CursorStyle,
    pub cursor_blinking: bool,
    pub foreground: u32,
    pub background: u32,
    pub cursor_color: Option<u32>,
    #[serde(with = "palette_serde")]
    pub palette: [u32; 256],
    pub history_lines: usize,
    pub scrollbar: Scrollbar,
    /// The track can retain its previous position when resize moves the first visible row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resize_position_row: Option<u64>,
    pub alternate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputModes {
    pub application_cursor_keys: bool,
    pub bracketed_paste: bool,
    pub mouse_protocol: crate::MouseProtocol,
    pub mouse_encoding: crate::MouseEncoding,
    pub input_epoch: usize,
}

mod palette_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(
        palette: &[u32; 256],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        palette.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u32; 256], D::Error> {
        let palette = Vec::<u32>::deserialize(deserializer)?;
        palette.try_into().map_err(|palette: Vec<u32>| {
            <D::Error as serde::de::Error>::invalid_length(
                palette.len(),
                &"exactly 256 palette entries",
            )
        })
    }
}
