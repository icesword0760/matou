use std::{env, fs, thread, time::Instant};

use anyhow::{Result, ensure};
use matou_native_terminal::{
    Cell, Color, CursorStyle, Screen, Scrollbar, Terminal, TerminalOptions, Theme,
};
use serde::Deserialize;
use serde_json::{Value, json};

const REFERENCE: &str = include_str!("fixtures/reference.json");

#[derive(Deserialize)]
struct PaintInputs {
    cases: Vec<PaintCase>,
}

#[derive(Deserialize)]
struct PaintCase {
    id: String,
    cols: u16,
    rows: u16,
    steps: Vec<PaintStep>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum PaintStep {
    Write { bytes: Vec<u8> },
    Resize { cols: u16, rows: u16 },
    Scroll { lines: i32 },
}

#[test]
#[ignore = "evidence capture; run with the K-terminal-paint fixture paths"]
fn capture_terminal_paint() -> Result<()> {
    let input = env::var("MATOU_TERMINAL_PAINT_INPUT")?;
    let output = env::var("MATOU_TERMINAL_PAINT_OUTPUT")?;
    let inputs: PaintInputs = serde_json::from_slice(&fs::read(input)?)?;
    let mut cases = Vec::new();
    for case in inputs.cases {
        let mut terminal = Terminal::new(TerminalOptions::new(case.cols, case.rows, 10, 19))?;
        let mut steps = Vec::new();
        for step in case.steps {
            match step {
                PaintStep::Write { bytes } => terminal.feed(&bytes),
                PaintStep::Resize { cols, rows } => terminal.resize(cols, rows, 10, 19)?,
                PaintStep::Scroll { lines } => terminal.scroll(lines)?,
            }
            steps.push(json!({
                "screen": terminal.screen()?,
                "modes": terminal.input_modes()?,
                "replies": terminal.drain_responses(),
            }));
        }
        cases.push(json!({ "id": case.id, "steps": steps }));
    }
    fs::write(
        output,
        serde_json::to_string(&json!({ "cases": cases }))? + "\n",
    )?;
    println!("Captured {} native terminal cases", cases.len());
    Ok(())
}

#[derive(Deserialize)]
struct Reference {
    themes: Value,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    cols: u16,
    rows: u16,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    data: String,
    expected: ExpectedScreen,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedScreen {
    cols: usize,
    rows: Vec<ExpectedRow>,
    cursor_col: usize,
    cursor_row: usize,
    cursor_style: CursorStyle,
    cursor_blink: bool,
    cursor_visible: bool,
    history_lines: usize,
    alternate: bool,
    application_cursor_keys: bool,
    bracketed_paste: bool,
    replies: Vec<String>,
}

#[derive(Deserialize)]
struct ExpectedRow {
    continuation: bool,
    cells: Vec<ExpectedCell>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct ExpectedCell {
    text: String,
    width: u8,
    fg: Color,
    bg: Color,
    bold: bool,
    italic: bool,
    dim: bool,
    underline: bool,
    inverse: bool,
    invisible: bool,
    strikethrough: bool,
    overline: bool,
}

impl From<&Cell> for ExpectedCell {
    fn from(cell: &Cell) -> Self {
        Self {
            text: cell.text.clone(),
            width: cell.width,
            fg: cell.fg,
            bg: cell.bg,
            bold: cell.bold,
            italic: cell.italic,
            dim: cell.dim,
            underline: cell.underline,
            inverse: cell.inverse,
            invisible: cell.invisible,
            strikethrough: cell.strikethrough,
            overline: cell.overline,
        }
    }
}

fn compare_fixture(name: &str) -> Result<()> {
    let reference: Reference = serde_json::from_str(REFERENCE)?;
    let case = reference
        .cases
        .into_iter()
        .find(|case| case.name == name)
        .unwrap();
    let mut terminal = Terminal::new(TerminalOptions::new(case.cols, case.rows, 10, 19))?;
    let mut differences = Vec::new();
    for (step, Step { data, expected }) in case.steps.into_iter().enumerate() {
        terminal.feed(data.as_bytes());
        let screen = terminal.screen()?;
        let modes = terminal.input_modes()?;
        let replies = terminal.drain_responses();
        macro_rules! compare {
            ($field:literal, $actual:expr, $expected:expr) => {
                if $actual != $expected {
                    differences.push(format!(
                        "step {step} {}: native {:?}; reference {:?}",
                        $field, $actual, $expected,
                    ));
                }
            };
        }
        compare!("columns", screen.cols, expected.cols);
        compare!("rows", screen.rows, expected.rows.len());
        compare!(
            "cursor position available",
            screen.cursor_has_position,
            true
        );
        compare!("cursor column", screen.cursor_col, expected.cursor_col);
        compare!("cursor row", screen.cursor_row, expected.cursor_row);
        compare!("cursor style", screen.cursor_style, expected.cursor_style);
        compare!(
            "cursor blink",
            screen.cursor_blinking,
            expected.cursor_blink
        );
        compare!(
            "cursor visibility",
            screen.cursor_visible,
            expected.cursor_visible
        );
        compare!(
            "history lines",
            screen.history_lines,
            expected.history_lines
        );
        compare!("alternate screen", screen.alternate, expected.alternate);
        compare!(
            "application cursor keys",
            modes.application_cursor_keys,
            expected.application_cursor_keys
        );
        compare!(
            "bracketed paste",
            modes.bracketed_paste,
            expected.bracketed_paste
        );
        let expected_replies = expected.replies.concat();
        compare!(
            "PTY replies",
            replies.as_slice(),
            expected_replies.as_bytes()
        );

        for (row, line) in expected.rows.iter().enumerate().take(screen.rows) {
            let metadata = screen.row_metadata[row];
            if metadata.wrap_continuation != line.continuation {
                differences.push(format!(
                    "step {step} row {row}: wrap continuation is {}, expected {}",
                    metadata.wrap_continuation, line.continuation
                ));
            }
            let wrap = expected
                .rows
                .get(row + 1)
                .is_some_and(|next| next.continuation);
            if metadata.wrap != wrap {
                differences.push(format!(
                    "step {step} row {row}: wrap is {}, expected {wrap}",
                    metadata.wrap
                ));
            }
            for (col, expected) in line.cells.iter().enumerate().take(screen.cols) {
                let actual = ExpectedCell::from(&screen.cells[row * screen.cols + col]);
                if &actual != expected {
                    differences.push(format!(
                        "step {step} row {row} column {col}: native {actual:?}; reference {expected:?}"
                    ));
                }
            }
        }
    }
    ensure!(differences.is_empty(), "{name}\n{}", differences.join("\n"));
    Ok(())
}

#[test]
fn unicode_wrap() -> Result<()> {
    compare_fixture("unicode-wrap")
}

#[test]
fn modern_emoji_and_text_symbols_use_expected_cell_widths() -> Result<()> {
    let symbols = [
        ("🐋🌗🙂⚡✨🏠📁🔧", 2),
        ("⚠✳✦⌸⛶❯✓", 1),
        ("中方品", 2),
    ];
    let mut terminal = Terminal::new(TerminalOptions::new(40, 2, 10, 19))?;
    for (text, _) in symbols {
        terminal.feed(text.as_bytes());
    }

    let screen = terminal.screen()?;
    let mut col = 0;
    for (text, width) in symbols {
        for symbol in text.chars() {
            let cell = &screen.cells[col];
            assert_eq!(cell.text, symbol.to_string(), "column {col}");
            assert_eq!(cell.width, width, "{symbol} at column {col}");
            if width == 2 {
                let tail = &screen.cells[col + 1];
                assert!(tail.text.is_empty(), "spacer after {symbol}");
                assert_eq!(tail.width, 0, "spacer after {symbol}");
            }
            col += usize::from(width);
        }
    }
    assert_eq!(screen.cursor_col, col);
    Ok(())
}

#[test]
fn style_colors() -> Result<()> {
    compare_fixture("style-colors")
}
#[test]
fn alternate() -> Result<()> {
    compare_fixture("alternate")
}
#[test]
fn input_modes_and_reply() -> Result<()> {
    compare_fixture("input-modes-and-reply")
}
#[test]
fn cursor_shape() -> Result<()> {
    compare_fixture("cursor-shape")
}
#[test]
fn history() -> Result<()> {
    compare_fixture("history")
}

#[test]
fn del_in_text_does_not_take_a_cell_in_any_chunking() -> Result<()> {
    for (before, after) in [
        ("abcdefghijklmnopqrstuvwxyz", "Z"),
        ("中abcdefghijklmnopqrstuvwxyz", "Z"),
    ] {
        let bytes = format!("{before}\x7f{after}\x1b[6\x7fn").into_bytes();
        for chunk_size in [1, bytes.len()] {
            let mut terminal = Terminal::new(TerminalOptions::new(40, 3, 10, 19))?;
            for chunk in bytes.chunks(chunk_size) {
                terminal.feed(chunk);
            }
            let screen = terminal.screen()?;
            assert_eq!(
                screen.cells[..screen.cols]
                    .iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<String>()
                    .trim_end_matches(' '),
                format!("{before}{after}")
            );
            let col = if before.starts_with('中') { 30 } else { 28 };
            assert_eq!(
                terminal.drain_responses(),
                format!("\x1b[1;{col}R").as_bytes()
            );
        }
    }
    Ok(())
}

#[test]
fn decrqss_sgr_reports_zero_without_changing_the_active_style() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
    terminal.feed(b"\x1b[1;31m\x1bP$qm\x1b\\X\x1bP$qz\x1b\\");
    assert_eq!(
        terminal.drain_responses(),
        b"\x1bP1$r0m\x1b\\\x1bP0$r\x1b\\"
    );
    let cell = &terminal.screen()?.cells[0];
    assert_eq!(cell.text, "X");
    assert!(cell.bold);
    assert_eq!(cell.fg, Color::Palette(1));
    Ok(())
}

#[test]
fn can_and_sub_abort_decrqss_and_allow_the_next_request() -> Result<()> {
    for cancel in [0x18, 0x1a] {
        let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
        terminal.feed(b"A\x1bP$qm");
        assert!(terminal.drain_responses().is_empty());
        terminal.feed(&[cancel]);
        assert!(terminal.drain_responses().is_empty());
        terminal.feed(b"B\x1b[6n\x1bP$q");
        assert_eq!(terminal.drain_responses(), b"\x1b[1;3R");
        terminal.feed(b"r\x1b");
        terminal.feed(b"\\");
        assert_eq!(terminal.drain_responses(), b"\x1bP1$r1;3r\x1b\\");
    }
    Ok(())
}

#[test]
fn standard_cpr_reports_the_absolute_row_under_origin_mode() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 12, 10, 19))?;
    terminal.feed(b"\x1b[7;11r\x1b[?6h\x1b[4;12H\x1b[6n\x1b[?6n\x1bP$qr\x1b\\");
    assert_eq!(
        terminal.drain_responses(),
        b"\x1b[10;12R\x1b[?4;12;1R\x1bP1$r7;11r\x1b\\"
    );
    let screen = terminal.screen()?;
    assert_eq!(screen.cursor_row, 9);
    assert_eq!(screen.cursor_col, 11);
    Ok(())
}

#[test]
fn alternate_47_clears_on_exit_without_erasing_primary_or_repeated_enter() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
    terminal.feed(b"MAIN\x1b[2;4H\x1b[?47hALT\x1b[?47h");
    let alt = terminal.screen()?;
    assert!(alt.alternate);
    assert_eq!(alt.cells[alt.cols + 3].text, "A");
    terminal.feed(b"\x1b[?47l");
    let primary = terminal.screen()?;
    assert!(!primary.alternate);
    assert_eq!(primary.cells[0].text, "M");
    assert_eq!((primary.cursor_row, primary.cursor_col), (1, 6));
    terminal.feed(b"\x1b[?47h");
    let alt = terminal.screen()?;
    assert!(alt.alternate);
    assert!(alt.cells.iter().all(|cell| cell.text == " "));
    assert_eq!((alt.cursor_row, alt.cursor_col), (1, 6));
    Ok(())
}

#[test]
fn sgr_59_sets_explicit_white_until_the_next_underline_color_or_full_reset() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
    terminal.feed(b"\x1b[4:3;58:5:59mA\x1b[59;1mB\x1b[58:2::1:2:3mC\x1b[0mD");
    let screen = terminal.screen()?;
    let cells = &screen.cells[..4];
    assert_eq!(cells[0].underline_color, Color::Palette(59));
    assert_eq!(cells[1].underline_color, Color::Rgb(0xffffff));
    assert_eq!(cells[1].underline_style, cells[0].underline_style);
    assert!(cells[1].bold && cells[1].underline);
    assert_eq!(cells[2].underline_color, Color::Rgb(0x010203));
    assert_eq!(cells[3].underline_color, Color::Default);
    Ok(())
}

#[test]
fn unsupported_cursor_style_changes_only_blinking() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
    terminal.feed(b"\x1b[6 q\x1b[");
    assert!(!terminal.screen()?.cursor_blinking);
    terminal.feed(b"9 q");
    let screen = terminal.screen()?;
    assert_eq!(screen.cursor_style, CursorStyle::Bar);
    assert!(screen.cursor_blinking);
    terminal.feed(b"\x1b[8 q");
    let screen = terminal.screen()?;
    assert_eq!(screen.cursor_style, CursorStyle::Bar);
    assert!(!screen.cursor_blinking);
    terminal.feed(b"\x1b[3 q");
    let screen = terminal.screen()?;
    assert_eq!(screen.cursor_style, CursorStyle::Underline);
    assert!(screen.cursor_blinking);
    Ok(())
}

#[test]
fn set_theme_updates_default_cursor_style_and_preserves_explicit_decscusr() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
    let initial = terminal.screen()?;
    assert_eq!(initial.cursor_style, CursorStyle::Bar);
    assert!(initial.cursor_blinking);

    terminal.set_theme(Theme {
        default_cursor_style: CursorStyle::Block,
        ..Theme::LIGHT
    })?;
    assert_eq!(terminal.screen()?.cursor_style, CursorStyle::Block);

    // An explicit request for even the current default shape must claim it.
    terminal.feed(b"\x1b[2 q");
    terminal.set_theme(Theme::DARK)?;
    let explicit_block = terminal.screen()?;
    assert_eq!(explicit_block.cursor_style, CursorStyle::Block);
    assert!(!explicit_block.cursor_blinking);

    terminal.feed(b"\x1b[");
    terminal.feed(b"3 q\x1b]12;#112233\x07");
    let hollow = Theme {
        default_cursor_style: CursorStyle::BlockHollow,
        ..Theme::LIGHT
    };
    terminal.set_theme(hollow)?;
    let explicit_underline = terminal.screen()?;
    assert_eq!(explicit_underline.cursor_style, CursorStyle::Underline);
    assert!(explicit_underline.cursor_blinking);
    assert_eq!(explicit_underline.background, hollow.background);
    assert_eq!(explicit_underline.cursor_color, Some(0x112233));

    terminal.feed(b"\x1b[0 q\x1b]112\x07");
    let reset = terminal.screen()?;
    assert_eq!(reset.cursor_style, CursorStyle::BlockHollow);
    assert_eq!(reset.cursor_color, Some(hollow.cursor));

    let underline = Theme {
        default_cursor_style: CursorStyle::Underline,
        ..Theme::DARK
    };
    terminal.set_theme(underline)?;
    assert_eq!(terminal.screen()?.cursor_style, CursorStyle::Underline);
    let mut options = TerminalOptions::new(12, 3, 10, 19);
    options.theme = hollow;
    assert_eq!(
        Terminal::new(options)?.screen()?.cursor_style,
        CursorStyle::BlockHollow
    );
    Ok(())
}

#[test]
fn theme_serde_backwards_compatible_with_legacy_json() -> Result<()> {
    for original in [Theme::LIGHT, Theme::DARK] {
        let theme: Theme = serde_json::from_value(serde_json::json!({
            "foreground": original.foreground,
            "background": original.background,
            "cursor": original.cursor,
            "cursor_accent": original.cursor_accent,
            "selection_background": original.selection_background,
            "ansi": original.ansi,
        }))?;
        assert_eq!(theme, original);
        assert_eq!(theme.default_cursor_style, CursorStyle::Bar);
        assert_eq!(theme.selection_background_rgba, None);
        assert_eq!(theme.selection_foreground, None);
        assert_eq!(
            theme.effective_selection_rgba(),
            (original.selection_background << 8) | 0xff
        );
    }

    let translucent = Theme {
        selection_background_rgba: Some(0xe7c66788),
        ..Theme::LIGHT
    };
    assert_eq!(translucent.effective_selection_rgba(), 0xe7c66788);
    Ok(())
}

#[test]
fn invalid_raw_utf8_is_dropped_at_every_split_without_losing_valid_utf8_or_controls() -> Result<()>
{
    let bytes = b"A\xff\xc0\xaf\xe2(\xa1\xed\xa0\x80\xf4\x90\x80\x80\xe2\x82\
                  \xe4\xb8\xad\xf0\x9f\x99\x82\xef\xbf\xbd\xf0\x9f\x1b[6n";
    for split in 0..=bytes.len() {
        let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
        terminal.feed(&bytes[..split]);
        terminal.feed(b"");
        terminal.feed(&bytes[split..]);
        let screen = terminal.screen()?;
        assert_eq!(
            screen.cells[..screen.cols]
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .trim_end_matches(' '),
            "A(中🙂�",
            "split at byte {split}"
        );
        assert_eq!(terminal.drain_responses(), b"\x1b[1;8R", "split {split}");
    }
    Ok(())
}

fn theme_colors_match(screen: &Screen, theme: Theme, expected: &Value) -> Result<()> {
    let hex = |name: &str| -> Result<u32> {
        Ok(u32::from_str_radix(
            expected[name].as_str().unwrap().trim_start_matches('#'),
            16,
        )?)
    };
    assert_eq!(screen.foreground, hex("foreground")?);
    assert_eq!(screen.background, hex("background")?);
    assert_eq!(screen.cursor_color, Some(hex("cursor")?));
    assert_eq!(theme.cursor_accent, hex("cursorAccent")?);
    assert_eq!(theme.selection_background, hex("selectionBackground")?);
    let names = [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "brightBlack",
        "brightRed",
        "brightGreen",
        "brightYellow",
        "brightBlue",
        "brightMagenta",
        "brightCyan",
        "brightWhite",
    ];
    for (index, name) in names.into_iter().enumerate() {
        assert_eq!(screen.palette[index], hex(name)?, "{name}");
    }
    for (index, rgb) in [
        (16, 0x000000),
        (17, 0x00005f),
        (123, 0x87ffff),
        (231, 0xffffff),
        (232, 0x080808),
        (255, 0xeeeeee),
    ] {
        assert_eq!(screen.palette[index], rgb, "palette {index}");
    }
    Ok(())
}

#[test]
fn reference_themes_apply_to_existing_cells_and_keep_raw_color_tags() -> Result<()> {
    let reference: Reference = serde_json::from_str(REFERENCE)?;
    let mut terminal = Terminal::new(TerminalOptions::new(15, 2, 10, 19))?;
    terminal.feed(b"\x1b[31mA\x1b[0mB\x1b[38;2;228;86;73mC\x1b[0m");
    let light = terminal.screen()?;
    theme_colors_match(&light, Theme::LIGHT, &reference.themes["light"])?;
    assert_eq!(light.cells[0].fg, Color::Palette(1));
    assert_eq!(light.cells[1].fg, Color::Default);
    // The same RGB as the light red palette slot remains an explicit color.
    assert_eq!(light.cells[2].fg, Color::Rgb(0xe45649));

    terminal.set_theme(Theme::DARK)?;
    let dark = terminal.screen()?;
    theme_colors_match(&dark, Theme::DARK, &reference.themes["dark"])?;
    assert_eq!(dark.cells, light.cells);
    assert_eq!(
        (dark.cursor_col, dark.cursor_row),
        (light.cursor_col, light.cursor_row)
    );
    Ok(())
}

#[test]
fn blank_background_and_osc_colors_are_preserved() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 2, 10, 19))?;
    terminal.feed(
        b"\x1b[48;5;123m\x1b[2X\x1b[0m\x1b[3G\x1b[48;2;1;2;3m\x1b[2X\x1b[0m\
          \x1b]4;123;#123456\x1b\\\x1b]10;#abcdef\x1b\\\x1b]11;#456789\x1b\\\x1b]12;#cba987\x1b\\\
          \x1b[5G\x1b[4:2;58:2::7:8:9;53mD\x1b[0m",
    );
    let screen = terminal.screen()?;
    assert_eq!(&screen.cells[0].text, " ");
    assert_eq!(screen.cells[0].bg, Color::Palette(123));
    assert_eq!(&screen.cells[2].text, " ");
    assert_eq!(screen.cells[2].bg, Color::Rgb(0x010203));
    assert_eq!(screen.palette[123], 0x123456);
    assert_eq!(screen.foreground, 0xabcdef);
    assert_eq!(screen.background, 0x456789);
    assert_eq!(screen.cursor_color, Some(0xcba987));
    assert!(screen.cells[4].underline && screen.cells[4].overline);
    assert_eq!(screen.cells[4].underline_style, 2);
    assert_eq!(screen.cells[4].underline_color, Color::Rgb(0x070809));
    Ok(())
}

#[test]
fn reports_measured_cell_size_and_pixel_extent_after_resize() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 5, 10, 19))?;
    terminal.feed(b"\x1b[16t\x1b[14t");
    assert_eq!(terminal.drain_responses(), b"\x1b[6;19;10t\x1b[4;95;120t");
    terminal.resize(13, 6, 11, 23)?;
    terminal.feed(b"\x1b[16t\x1b[14t");
    assert_eq!(terminal.drain_responses(), b"\x1b[6;23;11t\x1b[4;138;143t");
    assert!(terminal.resize(13, 6, 0, 23).is_err());
    terminal.feed(b"\x1b[16t");
    assert_eq!(terminal.drain_responses(), b"\x1b[6;23;11t");
    Ok(())
}

#[test]
fn scroll_move_and_resize_pull_are_independent() -> Result<()> {
    for pull in [true, false] {
        let mut options = TerminalOptions::new(12, 2, 10, 19);
        options.resize_pull_scrollback = pull;
        let mut terminal = Terminal::new(options)?;
        terminal.feed(b"one\r\ntwo\r\nthree\r\nfour");
        assert_eq!(
            terminal.screen()?.scrollbar,
            Scrollbar {
                offset: 2,
                total: 4,
                len: 2
            }
        );
        terminal.scroll(1)?;
        let screen = terminal.screen()?;
        assert_eq!(
            screen.scrollbar,
            Scrollbar {
                offset: 1,
                total: 4,
                len: 2
            }
        );
        assert_eq!(screen.cells[0].text, "t"); // "two"
        assert!(!screen.cursor_has_position);
        terminal.scroll(-1)?;
        terminal.resize(12, 4, 10, 19)?;
        let screen = terminal.screen()?;
        let (history, first) = if pull { (0, "o") } else { (2, "t") };
        assert_eq!(screen.history_lines, history);
        assert_eq!(screen.cells[0].text, first);
    }
    Ok(())
}

#[test]
fn resize_anchors_the_visible_rows_and_keeps_the_track_position() -> Result<()> {
    let mut options = TerminalOptions::new(80, 20, 9, 14);
    options.resize_pull_scrollback = true;
    let mut terminal = Terminal::new(options)?;
    let contents = (0..80)
        .map(|row| format!("ROW_{row:05}"))
        .collect::<Vec<_>>()
        .join("\r\n");
    terminal.feed(contents.as_bytes());
    terminal.scroll_to(16, false)?;
    terminal.resize(80, 30, 9, 14)?;
    let screen = terminal.screen()?;
    assert_eq!(screen.scrollbar.offset, 6);
    assert_eq!(screen.resize_position_row, Some(16));

    terminal.scroll_to(37, false)?;
    assert_eq!(terminal.screen()?.scrollbar.offset, 47);
    terminal.resize(80, 15, 9, 14)?;
    let screen = terminal.screen()?;
    assert_eq!(screen.scrollbar.offset, 62);
    assert_eq!(screen.resize_position_row, Some(47));

    terminal.scroll_to(42, true)?;
    let screen = terminal.screen()?;
    assert_eq!(screen.scrollbar.offset, 42);
    assert_eq!(screen.resize_position_row, None);
    terminal.scroll_to(0, false)?;
    assert_eq!(terminal.screen()?.scrollbar.offset, 0);
    Ok(())
}

#[test]
fn synchronized_output_ends_on_sequence_resize_and_expiry() -> Result<()> {
    let mut terminal = Terminal::new(TerminalOptions::new(12, 3, 10, 19))?;
    terminal.feed(b"\x1b[?2026h");
    let first_deadline = terminal.sync_deadline().unwrap();
    assert!(first_deadline > Instant::now());
    terminal.feed(b"held\x1b[?2026l");
    assert!(!terminal.render_held());

    terminal.feed(b"\x1b[?2026h");
    terminal.resize(13, 3, 10, 19)?;
    assert!(!terminal.render_held());
    terminal.feed(b"\x1b[?2026h\x1b[2;");
    let deadline = terminal.sync_deadline().unwrap();
    thread::sleep(deadline.saturating_duration_since(Instant::now()));
    terminal.expire_sync()?;
    assert!(!terminal.render_held());
    // Ending the hold must not break an escape sequence received in two chunks.
    terminal.feed(b"3H\x1b[6n");
    assert_eq!(terminal.drain_responses(), b"\x1b[2;3R");
    Ok(())
}
