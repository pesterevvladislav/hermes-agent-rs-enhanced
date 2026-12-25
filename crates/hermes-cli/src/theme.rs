//! Theme / skin engine (Requirement 9.8).
//!
//! Defines color themes and text styles for the TUI. Supports loading
//! custom themes from TOML/JSON files and provides built-in dark and
//! light themes.
//!
//! Color roles and the derived tone ladder are ported from the reference
//! TUI (`ui-tui/src/theme.ts` in the hermes-agent repo, MIT, © Nous
//! Research): a theme is a handful of seeds and every secondary tone is an
//! sRGB color-mix derivative of them against the background.

use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// ThemeError
// ---------------------------------------------------------------------------

/// Errors that can occur when loading a theme.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ThemeError {
    #[error("IO error: {0}")]
    Io(String),
    #[error("Parse error: {0}")]
    Parse(String),
    #[error("Validation error: {0}")]
    Validation(String),
}

// ---------------------------------------------------------------------------
// sRGB color math
// ---------------------------------------------------------------------------
//
// Ported from `@hermes/shared/color` and `ui-tui/src/lib/color.ts` (MIT).
// Mixing is an sRGB lerp, deliberately: the desktop token ladder is
// `color-mix(in srgb, ...)` and the terminal must produce the same bytes.

/// An sRGB color: red, green and blue channels.
pub type Rgb = (u8, u8, u8);

fn clamp_channel(value: f64) -> u8 {
    value.clamp(0.0, 255.0).round() as u8
}

fn rgb_to_hex((red, green, blue): Rgb) -> String {
    format!("#{red:02x}{green:02x}{blue:02x}")
}

/// Parse `#rgb` or `#rrggbb` (the leading `#` is optional) into channels.
fn parse_rgb(input: &str) -> Option<Rgb> {
    let value = input.trim();
    parse_hex(value.strip_prefix('#').unwrap_or(value)).ok()
}

/// sRGB lerp `a → b` by `t`; unparseable inputs return `a`.
fn mix(a: &str, b: &str, t: f64) -> String {
    let (Some(from), Some(to)) = (parse_rgb(a), parse_rgb(b)) else {
        return a.to_owned();
    };
    let channel =
        |from: u8, to: u8| clamp_channel(f64::from(from) + (f64::from(to) - f64::from(from)) * t);
    rgb_to_hex((
        channel(from.0, to.0),
        channel(from.1, to.1),
        channel(from.2, to.2),
    ))
}

fn channel_luminance(value: u8) -> f64 {
    let normalized = f64::from(value) / 255.0;
    if normalized <= 0.03928 {
        normalized / 12.92
    } else {
        ((normalized + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance in `[0, 1]`.
fn relative_luminance(color: &str) -> Option<f64> {
    parse_rgb(color).map(|(red, green, blue)| {
        0.2126 * channel_luminance(red)
            + 0.7152 * channel_luminance(green)
            + 0.0722 * channel_luminance(blue)
    })
}

/// The luminance-weighted gray of a color (its perceptual brightness).
fn gray_of(color: &str) -> String {
    parse_rgb(color).map_or_else(
        || color.to_owned(),
        |(red, green, blue)| {
            let gray = clamp_channel(
                0.2126 * f64::from(red) + 0.7152 * f64::from(green) + 0.0722 * f64::from(blue),
            );
            rgb_to_hex((gray, gray, gray))
        },
    )
}

/// Pull a color toward its own gray by `amount` in `[0, 1]`.
fn desaturate(color: &str, amount: f64) -> String {
    mix(color, &gray_of(color), amount)
}

/// WCAG contrast ratio between two colors, `1.0..=21.0`.
fn contrast_ratio(a: &str, b: &str) -> Option<f64> {
    let (first, second) = (relative_luminance(a)?, relative_luminance(b)?);
    Some((first.max(second) + 0.05) / (first.min(second) + 0.05))
}

/// xterm.js's minimum-contrast lift (`Color.ts` reduce/increaseLuminance):
/// multiplicative 10% channel steps toward the readable pole preserve the
/// channel ratios (hue and perceived chroma). Colors already at or above
/// `ratio` pass through byte-identical. Ported from `ui-tui/src/lib/color.ts`
/// (MIT).
pub fn lift_for_contrast(color: &str, bg: &str, ratio: f64) -> String {
    let (Some(channels), Some(bg_luminance)) = (parse_rgb(color), relative_luminance(bg)) else {
        return color.to_owned();
    };
    if contrast_ratio(color, bg).unwrap_or(21.0) >= ratio {
        return color.to_owned();
    }
    let (mut red, mut green, mut blue) = (
        i32::from(channels.0),
        i32::from(channels.1),
        i32::from(channels.2),
    );
    let current = |red: i32, green: i32, blue: i32| {
        contrast_ratio(&rgb_to_hex((red as u8, green as u8, blue as u8)), bg).unwrap_or(21.0)
    };
    let mut ratio_now = current(red, green, blue);
    if bg_luminance > 0.5 {
        // reduceLuminance: darken multiplicatively.
        while ratio_now < ratio && (red > 0 || green > 0 || blue > 0) {
            red -= (f64::from(red) * 0.1).ceil() as i32;
            green -= (f64::from(green) * 0.1).ceil() as i32;
            blue -= (f64::from(blue) * 0.1).ceil() as i32;
            ratio_now = current(red, green, blue);
        }
    } else {
        // increaseLuminance: brighten toward white in 10% headroom steps.
        while ratio_now < ratio && (red < 255 || green < 255 || blue < 255) {
            red = (red + (f64::from(255 - red) * 0.1).ceil() as i32).min(255);
            green = (green + (f64::from(255 - green) * 0.1).ceil() as i32).min(255);
            blue = (blue + (f64::from(255 - blue) * 0.1).ceil() as i32).min(255);
            ratio_now = current(red, green, blue);
        }
    }
    rgb_to_hex((red as u8, green as u8, blue as u8))
}

/// RGB → HSL, all channels in `[0, 1]`.
fn rgb_to_hsl((red, green, blue): Rgb) -> (f64, f64, f64) {
    let red = f64::from(red) / 255.0;
    let green = f64::from(green) / 255.0;
    let blue = f64::from(blue) / 255.0;
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let lightness = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, lightness);
    }
    let delta = max - min;
    let saturation = if lightness > 0.5 {
        delta / (2.0 - max - min)
    } else {
        delta / (max + min)
    };
    let hue = if max == red {
        (green - blue) / delta + if green < blue { 6.0 } else { 0.0 }
    } else if max == green {
        (blue - red) / delta + 2.0
    } else {
        (red - green) / delta + 4.0
    };
    (hue / 6.0, saturation, lightness)
}

// ---------------------------------------------------------------------------
// ANSI-256 quantizer
// ---------------------------------------------------------------------------
//
// Ported from `ui-tui/src/theme.ts:80-83,104-207` (MIT): the xterm-256 cube
// and grey ramp, the reference's cheap pick, and its readability search for
// light terminals. The Apple_Terminal-only rule that decides WHEN to use this
// stays in `skin_engine`.

/// The six channel levels of the xterm 6×6×6 color cube.
const XTERM_6_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
/// Above this luminance a foreground is unreadable on a light terminal.
const ANSI_LIGHT_MAX_LUMINANCE: f64 = 0.72;
/// Lightness the readability search aims for on a light terminal.
const ANSI_LIGHT_TARGET_LUMINANCE: f64 = 0.34;
/// Saturation floor below which a candidate reads as washed-out gray.
const ANSI_LIGHT_MIN_SATURATION: f64 = 0.22;
/// The reference pins every muted foreground to this grey bucket.
const ANSI_MUTED_BUCKET: u8 = 245;

/// The `#rrggbb` an xterm-256 index paints.
fn xterm_eight_bit_rgb(color_number: u8) -> Rgb {
    if color_number >= 232 {
        let value = 8 + (color_number - 232) * 10;
        return (value, value, value);
    }
    if color_number >= 16 {
        let offset = color_number - 16;
        return (
            XTERM_6_LEVELS[usize::from(offset / 36 % 6)],
            XTERM_6_LEVELS[usize::from(offset / 6 % 6)],
            XTERM_6_LEVELS[usize::from(offset % 6)],
        );
    }
    (0, 0, 0)
}

fn rgb_luminance(rgb: Rgb) -> f64 {
    relative_luminance(&rgb_to_hex(rgb)).unwrap_or(0.0)
}

/// The reference's first pick: grey ramp for near-greys, the color cube
/// otherwise. This is the cheap mapping, before the readability search.
fn rich_eight_bit_color_number(rgb: Rgb) -> u8 {
    let (_, saturation, lightness) = rgb_to_hsl(rgb);
    if saturation < 0.15 {
        let gray = (lightness * 25.0).round() as u8;
        return match gray {
            0 => 16,
            25 => 231,
            _ => 231 + gray,
        };
    }
    let six = |value: u8| {
        if value < 95 {
            f64::from(value) / 95.0
        } else {
            1.0 + f64::from(value - 95) / 40.0
        }
    };
    16 + 36 * six(rgb.0).round() as u8 + 6 * six(rgb.1).round() as u8 + six(rgb.2).round() as u8
}

fn circular_distance(a: f64, b: f64) -> f64 {
    let distance = (a - b).abs();
    distance.min(1.0 - distance)
}

/// Search the 256-color palette for the most readable foreground on a light
/// terminal: closest hue, saturation and lightness, with a floor that keeps
/// candidates from washing out.
fn best_readable_ansi_color(rgb: Rgb) -> u8 {
    let (hue, saturation, lightness) = rgb_to_hsl(rgb);
    let mut best_color = rich_eight_bit_color_number(rgb);
    let mut best_score = f64::INFINITY;
    for color_number in 16..=255 {
        let candidate = xterm_eight_bit_rgb(color_number);
        if rgb_luminance(candidate) > ANSI_LIGHT_MAX_LUMINANCE {
            continue;
        }
        let (candidate_hue, candidate_saturation, candidate_lightness) = rgb_to_hsl(candidate);
        let saturation_floor_penalty = if candidate_saturation < ANSI_LIGHT_MIN_SATURATION {
            (ANSI_LIGHT_MIN_SATURATION - candidate_saturation) * 3.0
        } else {
            0.0
        };
        let score = circular_distance(candidate_hue, hue) * 4.0
            + (candidate_saturation - ANSI_LIGHT_MIN_SATURATION.max(saturation)).abs() * 0.8
            + (candidate_lightness - lightness.min(ANSI_LIGHT_TARGET_LUMINANCE)).abs() * 2.0
            + saturation_floor_penalty;
        if score < best_score {
            best_color = color_number;
            best_score = score;
        }
    }
    best_color
}

/// Map an RGB color to an ANSI-256 index the way the reference does for
/// limited-palette terminals (`normalizeAnsiForeground`, theme.ts:156-207):
/// grey ramp for near-greys, the 6×6×6 cube otherwise, then the readability
/// search when the picked color is too bright for a light terminal.
pub(crate) fn to_ansi256(rgb: Rgb) -> u8 {
    let rich = rich_eight_bit_color_number(rgb);
    if rgb_luminance(xterm_eight_bit_rgb(rich)) > ANSI_LIGHT_MAX_LUMINANCE {
        best_readable_ansi_color(rgb)
    } else {
        rich
    }
}

/// How many colors the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColorLevel {
    TrueColor,
    Ansi256,
}

/// Quantize a color string for an ANSI-256 terminal; unparseable input stays.
fn quantize_ansi(color: &str) -> String {
    parse_rgb(color).map_or_else(|| color.to_owned(), |rgb| to_ansi256(rgb).to_string())
}

// ---------------------------------------------------------------------------
// ThemeColors
// ---------------------------------------------------------------------------

/// Named color palette for a theme.
///
/// The fields follow the reference `ThemeColors` (theme.ts:6-51). The legacy
/// names are kept for the rest of the TUI: `foreground` is the reference
/// `text`, `secondary` is `muted`, `success` is `ok` and `warning` is `warn`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ThemeColors {
    pub primary: String,
    pub secondary: String,
    pub accent: String,
    pub border: String,
    pub background: String,
    pub foreground: String,
    pub error: String,
    pub warning: String,
    pub success: String,

    /// Secondary/dim text: receded accent (dark) / primary-ink blend (light).
    pub muted: String,
    /// Field labels: one step brighter than muted, same family.
    pub label: String,
    /// Tool-call markers (the `●` bullet, tool spinner).
    pub tool: String,
    /// Reasoning/thinking body text.
    pub thinking: String,

    /// Code-block syntax highlight.
    pub syntax_string: String,
    pub syntax_number: String,
    pub syntax_keyword: String,
    pub syntax_comment: String,

    pub prompt: String,
    pub session_label: String,
    pub session_border: String,

    pub status_bg: String,
    pub status_fg: String,
    pub status_good: String,
    pub status_warn: String,
    pub status_bad: String,
    pub status_critical: String,
    pub selection_bg: String,

    pub diff_added: String,
    pub diff_removed: String,
    pub diff_added_word: String,
    pub diff_removed_word: String,

    /// Completion menu fills: raised surface and the active row chip.
    pub completion_bg: String,
    pub completion_current_bg: String,
    pub completion_meta_bg: String,
    pub completion_meta_current_bg: String,

    pub shell_dollar: String,
}

impl Default for ThemeColors {
    fn default() -> Self {
        build_palette(&dark_seeds(), false)
    }
}

impl ThemeColors {
    /// Parse a color string into a ratatui Color.
    ///
    /// Supports:
    /// - Named colors: "red", "blue", "green", etc.
    /// - Hex: "#ff0000", "#00ff00"
    /// - Indexed: "7" (ANSI index)
    pub fn parse_color(s: &str) -> Color {
        let lower = s.trim().to_lowercase();
        match lower.as_str() {
            "black" => Color::Black,
            "red" => Color::Red,
            "green" => Color::Green,
            "yellow" => Color::Yellow,
            "blue" => Color::Blue,
            "magenta" => Color::Magenta,
            "cyan" => Color::Cyan,
            "white" => Color::White,
            "gray" | "grey" => Color::Gray,
            "darkgray" | "dark_grey" | "dark-grey" => Color::DarkGray,
            "lightred" | "light_red" | "light-red" => Color::LightRed,
            "lightgreen" | "light_green" | "light-green" => Color::LightGreen,
            "lightyellow" | "light_yellow" | "light-yellow" => Color::LightYellow,
            "lightblue" | "light_blue" | "light-blue" => Color::LightBlue,
            "lightmagenta" | "light_magenta" | "light-magenta" => Color::LightMagenta,
            "lightcyan" | "light_cyan" | "light-cyan" => Color::LightCyan,
            _ => {
                // Try hex
                if let Some(hex) = s.strip_prefix('#') {
                    if let Ok(rgb) = parse_hex(hex) {
                        Color::Rgb(rgb.0, rgb.1, rgb.2)
                    } else {
                        Color::White
                    }
                } else {
                    // Try ANSI index
                    if let Ok(idx) = s.parse::<u8>() {
                        Color::Indexed(idx)
                    } else {
                        Color::White
                    }
                }
            }
        }
    }

    /// Convert the base palette to ratatui Colors.
    pub fn to_ratatui_colors(&self) -> RatatuiColors {
        RatatuiColors {
            primary: Self::parse_color(&self.primary),
            secondary: Self::parse_color(&self.secondary),
            accent: Self::parse_color(&self.accent),
            background: Self::parse_color(&self.background),
            foreground: Self::parse_color(&self.foreground),
            error: Self::parse_color(&self.error),
            warning: Self::parse_color(&self.warning),
            success: Self::parse_color(&self.success),
        }
    }

    /// The palette for a terminal with the given color depth.
    ///
    /// `Ansi256` follows the reference's light-terminal normalization
    /// (theme.ts:209-225, 782-793): foreground roles are quantized with the
    /// readability search, muted roles collapse to one grey bucket, and
    /// fills/backgrounds stay as authored.
    pub(crate) fn for_color_level(&self, level: ColorLevel) -> Self {
        match level {
            ColorLevel::TrueColor => self.clone(),
            ColorLevel::Ansi256 => self.quantized(),
        }
    }

    fn quantized(&self) -> Self {
        let mut out = self.clone();
        for field in [
            &mut out.foreground,
            &mut out.label,
            &mut out.success,
            &mut out.error,
            &mut out.warning,
            &mut out.prompt,
            &mut out.status_fg,
            &mut out.status_good,
            &mut out.status_warn,
            &mut out.status_bad,
            &mut out.status_critical,
            &mut out.shell_dollar,
            &mut out.tool,
        ] {
            *field = quantize_ansi(field);
        }
        for field in [
            &mut out.muted,
            &mut out.secondary,
            &mut out.session_label,
            &mut out.session_border,
            &mut out.thinking,
        ] {
            *field = ANSI_MUTED_BUCKET.to_string();
        }
        out
    }
}

/// Resolved ratatui Color values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RatatuiColors {
    pub primary: Color,
    pub secondary: Color,
    pub accent: Color,
    pub background: Color,
    pub foreground: Color,
    pub error: Color,
    pub warning: Color,
    pub success: Color,
}

// ---------------------------------------------------------------------------
// ThemeStyles
// ---------------------------------------------------------------------------

/// Text styles for different content types in the TUI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ThemeStyles {
    pub user_input: StyleDef,
    pub assistant_response: StyleDef,
    pub system_message: StyleDef,
    pub tool_call: StyleDef,
    pub tool_result: StyleDef,
    pub error: StyleDef,
}

/// Serializable style definition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StyleDef {
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

impl StyleDef {
    /// Convert to a ratatui Style.
    pub fn to_style(&self) -> Style {
        let mut style = Style::default();
        if let Some(ref fg) = self.fg {
            style = style.fg(ThemeColors::parse_color(fg));
        }
        if let Some(ref bg) = self.bg {
            style = style.bg(ThemeColors::parse_color(bg));
        }
        if self.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.italic {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if self.underline {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        style
    }
}

fn style_def(fg: &str, bold: bool, italic: bool) -> StyleDef {
    StyleDef {
        fg: Some(fg.to_owned()),
        bg: None,
        bold,
        italic,
        underline: false,
    }
}

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

/// A complete theme definition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Theme {
    /// Human-readable theme name.
    pub name: String,
    /// Named color palette.
    pub colors: ThemeColors,
    /// Text styles for content types.
    pub styles: ThemeStyles,
}

impl Default for Theme {
    fn default() -> Self {
        default_theme()
    }
}

impl Theme {
    /// Create a default theme.
    pub fn default_theme() -> Self {
        Self::default()
    }

    /// Load a theme from a file (JSON, TOML or YAML).
    pub fn load_theme(path: &Path) -> Result<Self, ThemeError> {
        let content = std::fs::read_to_string(path).map_err(|e| ThemeError::Io(e.to_string()))?;

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        match ext.as_str() {
            "json" => serde_json::from_str(&content).map_err(|e| ThemeError::Parse(e.to_string())),
            "toml" => toml::from_str(&content).map_err(|e| ThemeError::Parse(e.to_string())),
            "yaml" | "yml" => {
                serde_yaml::from_str(&content).map_err(|e| ThemeError::Parse(e.to_string()))
            }
            _ => serde_json::from_str(&content)
                .or_else(|_| toml::from_str(&content))
                .map_err(|_| {
                    ThemeError::Parse(format!(
                        "Unsupported theme file format: {ext}. Use .json, .toml or .yaml"
                    ))
                }),
        }
    }

    /// Resolve all style definitions to ratatui Styles.
    pub fn resolved_styles(&self) -> ResolvedStyles {
        ResolvedStyles {
            user_input: self.styles.user_input.to_style(),
            assistant_response: self.styles.assistant_response.to_style(),
            system_message: self.styles.system_message.to_style(),
            tool_call: self.styles.tool_call.to_style(),
            tool_result: self.styles.tool_result.to_style(),
            error: self.styles.error.to_style(),
        }
    }
}

/// Resolved ratatui Styles for each content type.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedStyles {
    pub user_input: Style,
    pub assistant_response: Style,
    pub system_message: Style,
    pub tool_call: Style,
    pub tool_result: Style,
    pub error: Style,
}

// ---------------------------------------------------------------------------
// Seeds and the derived tone ladder
// ---------------------------------------------------------------------------
//
// Ported from `ui-tui/src/theme.ts:272-418,558-639` (MIT). A palette is
// BUILT, not enumerated: seeds carry the identity, and muted/label/status/
// surface/selection/border tones are color-mix derivatives of the seeds
// against the background, so a "dim" tone can never be incoherent with the
// theme it belongs to.

/// Identity seeds for one polarity.
struct ThemeSeeds {
    accent: String,
    active_row: Option<String>,
    bg: String,
    border: Option<String>,
    error: String,
    muted: Option<String>,
    ok: String,
    primary: String,
    prompt: Option<String>,
    selection: Option<String>,
    shell_dollar: String,
    status_bad: String,
    status_critical: String,
    status_good: String,
    status_warn: String,
    surface: Option<String>,
    text: String,
    warn: String,
}

fn dark_seeds() -> ThemeSeeds {
    ThemeSeeds {
        accent: "#FFBF00".into(),
        // The classic Hermes navy surfaces are identity, not derivation drift.
        active_row: Some("#333355".into()),
        bg: "#101014".into(),
        border: Some("#CD7F32".into()),
        error: "#ef5350".into(),
        muted: None,
        ok: "#4caf50".into(),
        primary: "#FFD700".into(),
        prompt: Some("#FFF8DC".into()),
        selection: Some("#3a3a55".into()),
        shell_dollar: "#4dabf7".into(),
        status_bad: "#FF8C00".into(),
        status_critical: "#FF6B6B".into(),
        status_good: "#8FBC8F".into(),
        status_warn: "#FFD700".into(),
        surface: Some("#1a1a2e".into()),
        text: "#FFF8DC".into(),
        warn: "#ffa726".into(),
    }
}

/// Light-terminal seeds: the dark golds lifted for contrast against white
/// (`liftForContrast(dark, '#ffffff', 4.5)`), exactly as the reference
/// (theme.ts:395-418). Text and prompt are ink, not lifts: the reference
/// keeps body copy near-black on light hosts (theme.ts:401-402).
fn light_seeds() -> ThemeSeeds {
    let dark = dark_seeds();
    let lift = |color: &str| lift_for_contrast(color, "#ffffff", 4.5);
    ThemeSeeds {
        accent: lift(&dark.accent),
        active_row: None,
        bg: "#ffffff".into(),
        border: dark.border.as_deref().map(lift),
        error: lift(&dark.error),
        muted: None,
        ok: lift(&dark.ok),
        primary: lift(&dark.primary),
        prompt: Some("#2B2014".into()),
        selection: None,
        shell_dollar: lift(&dark.shell_dollar),
        status_bad: lift(&dark.status_bad),
        status_critical: lift(&dark.status_critical),
        status_good: lift(&dark.status_good),
        status_warn: lift(&dark.status_warn),
        surface: None,
        text: "#3D2F13".into(),
        warn: lift(&dark.warn),
    }
}

/// Diff tones; light variants are the reference `DIFF_LIGHT` ladder.
const DIFF_DARK: (&str, &str, &str, &str) = ("#dcffdc", "#ffdcdc", "#248a3d", "#cf222e");
const DIFF_LIGHT: (&str, &str, &str, &str) = ("#c8f0c8", "#f0c8c8", "#1b5e20", "#b71c1c");

// Contrast floors against the real background plus fill polarity, from
// theme.ts:455-543. Display text gets a barely-visible rescue; semantic alert
// colors must never vanish. Light terminals use a near-invisible floor so the
// authored golds stay vivid.
const DISPLAY_MIN_CONTRAST: f64 = 1.45;
const SEMANTIC_MIN_CONTRAST: f64 = 2.2;
const LIGHT_DISPLAY_MIN_CONTRAST: f64 = 1.18;
const LIGHT_SEMANTIC_MIN_CONTRAST: f64 = 1.6;
const LIGHT_BG_MIN_LUMINANCE: f64 = 0.4;
const DARK_BG_MAX_LUMINANCE: f64 = 0.35;

/// Tones derived from the seeds by the mix ladder.
struct Tones {
    muted: String,
    label: String,
    status_fg: String,
    surface: String,
    active_row: String,
    selection: String,
    border: String,
}

fn derive_tones(accent: &str, bg: &str, text: &str, shell_dollar: Option<&str>) -> Tones {
    let is_light = relative_luminance(bg).unwrap_or(0.0) > 0.5;
    // Fill tint keeps most of the accent's chroma; a heavier desaturate read
    // as washed-out next to authored fills.
    let surface = mix(
        bg,
        &desaturate(accent, 0.15),
        if is_light { 0.045 } else { 0.09 },
    );
    Tones {
        muted: if is_light {
            desaturate(accent, 0.05)
        } else {
            desaturate(&mix(accent, bg, 0.19), 0.16)
        },
        label: if is_light {
            desaturate(&mix(accent, text, 0.03), 0.15)
        } else {
            desaturate(&mix(accent, bg, 0.13), 0.16)
        },
        status_fg: gray_of(&mix(text, bg, if is_light { 0.3 } else { 0.24 })),
        active_row: mix(&surface, accent, 0.25),
        selection: if is_light {
            shell_dollar.map_or_else(|| mix(&surface, accent, 0.28), |shell| mix(bg, shell, 0.2))
        } else {
            mix(&surface, accent, 0.28)
        },
        border: mix(accent, bg, 0.25),
        surface,
    }
}

fn build_palette(seeds: &ThemeSeeds, is_light: bool) -> ThemeColors {
    let tones = derive_tones(
        &seeds.accent,
        &seeds.bg,
        &seeds.text,
        Some(&seeds.shell_dollar),
    );
    let surface = seeds
        .surface
        .as_deref()
        .map_or_else(|| tones.surface.clone(), str::to_owned);
    let active_row = seeds.active_row.as_deref().map_or_else(
        || {
            if seeds.surface.is_some() {
                mix(&surface, &seeds.accent, 0.22)
            } else {
                tones.active_row.clone()
            }
        },
        str::to_owned,
    );
    let muted = seeds
        .muted
        .as_deref()
        .map_or_else(|| tones.muted.clone(), str::to_owned);
    let border = seeds
        .border
        .as_deref()
        .map_or_else(|| tones.border.clone(), str::to_owned);
    let (diff_added, diff_removed, diff_added_word, diff_removed_word) =
        if is_light { DIFF_LIGHT } else { DIFF_DARK };
    // Derived fills before adaptation, kept for the polarity guard.
    let derived_surface = surface.clone();
    let derived_active_row = active_row.clone();
    let derived_selection = tones.selection.clone();

    let mut colors = ThemeColors {
        primary: seeds.primary.to_owned(),
        secondary: muted.clone(),
        accent: seeds.accent.to_owned(),
        border: border.clone(),
        background: seeds.bg.clone(),
        foreground: seeds.text.clone(),
        error: seeds.error.clone(),
        warning: seeds.warn.clone(),
        success: seeds.ok.clone(),

        muted: muted.clone(),
        label: tones.label,
        tool: seeds.accent.clone(),
        thinking: muted.clone(),

        syntax_string: seeds.accent.clone(),
        syntax_number: seeds.text.clone(),
        syntax_keyword: border,
        syntax_comment: muted.clone(),

        prompt: seeds.prompt.as_deref().unwrap_or(&seeds.text).to_owned(),
        session_label: muted.clone(),
        session_border: muted.clone(),

        status_bg: surface.clone(),
        status_fg: tones.status_fg,
        status_good: seeds.status_good.clone(),
        status_warn: seeds.status_warn.clone(),
        status_bad: seeds.status_bad.clone(),
        status_critical: seeds.status_critical.clone(),
        selection_bg: seeds
            .selection
            .as_deref()
            .map_or_else(|| tones.selection.clone(), str::to_owned),

        diff_added: diff_added.to_owned(),
        diff_removed: diff_removed.to_owned(),
        diff_added_word: diff_added_word.to_owned(),
        diff_removed_word: diff_removed_word.to_owned(),

        completion_bg: surface.clone(),
        completion_current_bg: active_row.clone(),
        completion_meta_bg: surface,
        completion_meta_current_bg: active_row,

        shell_dollar: seeds.shell_dollar.clone(),
    };
    adapt_colors_to_background(
        &mut colors,
        is_light,
        &derived_surface,
        &derived_active_row,
        &derived_selection,
    );
    colors
}

/// Contrast floors against the real background plus fill polarity
/// (theme.ts:517-543): rescue barely-readable foregrounds, never touch colors
/// that already pass, and fall a wrong-polarity fill back to its derived value.
fn adapt_colors_to_background(
    colors: &mut ThemeColors,
    is_light: bool,
    derived_surface: &str,
    derived_active_row: &str,
    derived_selection: &str,
) {
    let bg = colors.background.clone();
    let display_floor = if is_light {
        LIGHT_DISPLAY_MIN_CONTRAST
    } else {
        DISPLAY_MIN_CONTRAST
    };
    let semantic_floor = if is_light {
        LIGHT_SEMANTIC_MIN_CONTRAST
    } else {
        SEMANTIC_MIN_CONTRAST
    };
    for value in [
        &mut colors.primary,
        &mut colors.accent,
        &mut colors.foreground,
        &mut colors.label,
        &mut colors.prompt,
        &mut colors.status_fg,
        &mut colors.border,
        &mut colors.muted,
        &mut colors.session_label,
        &mut colors.session_border,
        &mut colors.shell_dollar,
    ] {
        *value = lift_for_contrast(value, &bg, display_floor);
    }
    for value in [
        &mut colors.success,
        &mut colors.error,
        &mut colors.warning,
        &mut colors.status_good,
        &mut colors.status_warn,
        &mut colors.status_bad,
        &mut colors.status_critical,
    ] {
        *value = lift_for_contrast(value, &bg, semantic_floor);
    }
    for (value, base) in [
        (&mut colors.completion_bg, derived_surface),
        (&mut colors.completion_current_bg, derived_active_row),
        (&mut colors.completion_meta_bg, derived_surface),
        (&mut colors.completion_meta_current_bg, derived_active_row),
        (&mut colors.status_bg, derived_surface),
        (&mut colors.selection_bg, derived_selection),
    ] {
        let Some(luminance) = relative_luminance(value) else {
            continue;
        };
        if (is_light && luminance < LIGHT_BG_MIN_LUMINANCE)
            || (!is_light && luminance > DARK_BG_MAX_LUMINANCE)
        {
            *value = base.to_owned();
        }
    }
}

fn styles_for(colors: &ThemeColors) -> ThemeStyles {
    ThemeStyles {
        user_input: style_def(&colors.label, true, false),
        assistant_response: style_def(&colors.foreground, false, false),
        system_message: style_def(&colors.muted, false, true),
        tool_call: style_def(&colors.accent, false, false),
        tool_result: style_def(&colors.muted, false, false),
        error: style_def(&colors.error, true, false),
    }
}

// ---------------------------------------------------------------------------
// Built-in themes
// ---------------------------------------------------------------------------

/// Default dark theme (the golden Hermes palette).
pub fn default_theme() -> Theme {
    let colors = build_palette(&dark_seeds(), false);
    Theme {
        name: "dark".to_string(),
        styles: styles_for(&colors),
        colors,
    }
}

/// Built-in light theme.
pub fn light_theme() -> Theme {
    let colors = build_palette(&light_seeds(), true);
    Theme {
        name: "light".to_string(),
        styles: styles_for(&colors),
        colors,
    }
}

/// Apply this theme's colors and styles to a Tui instance.
///
/// This sets the terminal background color and updates all rendering
/// styles used by the TUI components.
impl Theme {
    pub fn apply_theme_to_tui(&self, tui: &mut crate::tui::Tui) {
        tui.set_theme(self.clone());
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse a hex color string (without `#` prefix) into an RGB tuple.
fn parse_hex(hex: &str) -> Result<(u8, u8, u8), ()> {
    let hex = hex.trim();
    if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(());
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| ())?;
            let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| ())?;
            let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| ())?;
            Ok((r, g, b))
        }
        3 => {
            let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).map_err(|_| ())?;
            let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).map_err(|_| ())?;
            let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).map_err(|_| ())?;
            Ok((r, g, b))
        }
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_theme() {
        let theme = default_theme();
        assert_eq!(theme.name, "dark");
        assert!(!theme.colors.primary.is_empty());
        assert!(!theme.styles.user_input.fg.is_none());
    }

    #[test]
    fn test_light_theme() {
        let theme = light_theme();
        assert_eq!(theme.name, "light");
    }

    #[test]
    fn test_theme_serialization() {
        let theme = default_theme();
        let json = serde_json::to_string(&theme).unwrap();
        let back: Theme = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "dark");
        assert_eq!(back.colors.primary, theme.colors.primary);
        assert_eq!(back.colors.completion_bg, theme.colors.completion_bg);
    }

    /// An old JSON theme without the new roles still loads: missing fields
    /// fall back to the default palette.
    #[test]
    fn test_theme_deserialization_fills_missing_roles() {
        let json = r##"{
            "name": "legacy",
            "colors": {
                "primary": "#ffd700", "secondary": "#ca9e1d", "accent": "#ffbf00",
                "background": "#101014", "foreground": "#fff8dc", "error": "#ef5350",
                "warning": "#ffa726", "success": "#4caf50"
            },
            "styles": {
                "user_input": {"fg": null, "bg": null, "bold": false, "italic": false, "underline": false},
                "assistant_response": {"fg": null, "bg": null, "bold": false, "italic": false, "underline": false},
                "system_message": {"fg": null, "bg": null, "bold": false, "italic": false, "underline": false},
                "tool_call": {"fg": null, "bg": null, "bold": false, "italic": false, "underline": false},
                "tool_result": {"fg": null, "bg": null, "bold": false, "italic": false, "underline": false},
                "error": {"fg": null, "bg": null, "bold": false, "italic": false, "underline": false}
            }
        }"##;
        let theme: Theme = serde_json::from_str(json).unwrap();
        assert_eq!(theme.colors.primary, "#ffd700");
        assert_eq!(theme.colors.muted, default_theme().colors.muted);
    }

    #[test]
    fn load_theme_reads_toml_and_yaml_files() {
        let dir = std::env::temp_dir().join(format!("hermes-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let theme = default_theme();
        let toml_path = dir.join("skin.toml");
        std::fs::write(&toml_path, toml::to_string(&theme).unwrap()).unwrap();
        let loaded = Theme::load_theme(&toml_path).unwrap();
        assert_eq!(loaded.colors.primary, theme.colors.primary);
        let yaml_path = dir.join("skin.yaml");
        std::fs::write(&yaml_path, serde_yaml::to_string(&theme).unwrap()).unwrap();
        let loaded = Theme::load_theme(&yaml_path).unwrap();
        assert_eq!(loaded.colors.foreground, theme.colors.foreground);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_color_named() {
        assert_eq!(ThemeColors::parse_color("red"), Color::Red);
        assert_eq!(ThemeColors::parse_color("blue"), Color::Blue);
        assert_eq!(ThemeColors::parse_color("Green"), Color::Green);
    }

    #[test]
    fn test_parse_color_hex() {
        match ThemeColors::parse_color("#ff0000") {
            Color::Rgb(255, 0, 0) => {}
            other => panic!("Expected Rgb(255, 0, 0), got {:?}", other),
        }
    }

    #[test]
    fn test_parse_color_indexed() {
        assert_eq!(ThemeColors::parse_color("7"), Color::Indexed(7));
    }

    #[test]
    fn test_parse_hex() {
        assert_eq!(parse_hex("ff0000").unwrap(), (255, 0, 0));
        assert_eq!(parse_hex("f00").unwrap(), (255, 0, 0));
        assert!(parse_hex("xyz").is_err());
    }

    #[test]
    fn test_style_def_to_style() {
        let def = StyleDef {
            fg: Some("red".to_string()),
            bg: None,
            bold: true,
            italic: false,
            underline: false,
        };
        let style = def.to_style();
        assert!(style.fg.is_some());
    }

    #[test]
    fn test_load_theme_missing_file() {
        let result = Theme::load_theme(Path::new("/nonexistent/theme.json"));
        assert!(result.is_err());
    }

    #[test]
    fn test_resolved_styles() {
        let theme = default_theme();
        let styles = theme.resolved_styles();
        // Just verify that we can resolve all styles without panic
        assert!(styles.user_input.fg.is_some());
        assert!(styles.assistant_response.fg.is_some());
        assert!(styles.error.fg.is_some());
    }

    #[test]
    fn dark_palette_matches_reference_ladder() {
        let colors = default_theme().colors;
        assert_eq!(colors.primary, "#FFD700");
        assert_eq!(colors.accent, "#FFBF00");
        assert_eq!(colors.border, "#CD7F32");
        assert_eq!(colors.background, "#101014");
        assert_eq!(colors.foreground, "#FFF8DC");
        // Derived tones (deriveTones at theme.ts:613-639).
        assert_eq!(colors.muted, "#ca9e1d");
        assert_eq!(colors.label, "#d7a81d");
        assert_eq!(colors.status_fg, "#c0c0c0");
        assert_eq!(colors.completion_bg, "#1a1a2e");
        assert_eq!(colors.completion_current_bg, "#333355");
        assert_eq!(colors.selection_bg, "#3a3a55");
    }

    #[test]
    fn light_palette_matches_reference_ladder() {
        let colors = light_theme().colors;
        assert_eq!(colors.primary, "#867000");
        assert_eq!(colors.accent, "#956e00");
        assert_eq!(colors.border, "#a56628");
        assert_eq!(colors.background, "#ffffff");
        assert_eq!(colors.foreground, "#3D2F13");
        assert_eq!(colors.muted, "#936e06");
        assert_eq!(colors.label, "#8c6c11");
        assert_eq!(colors.status_fg, "#6e6e6e");
        assert_eq!(colors.completion_bg, "#faf8f4");
        assert_eq!(colors.completion_current_bg, "#e1d6b7");
        assert_eq!(colors.selection_bg, "#d7e5f0");
    }

    #[test]
    fn tone_ladder_is_a_pure_function_of_the_seeds() {
        // Same seeds, same ladder; a different background recedes differently.
        let first = derive_tones("#FFBF00", "#101014", "#FFF8DC", Some("#4dabf7"));
        let second = derive_tones("#FFBF00", "#101014", "#FFF8DC", Some("#4dabf7"));
        assert_eq!(first.muted, second.muted);
        assert_eq!(first.surface, second.surface);
        let light = derive_tones("#956E00", "#ffffff", "#3D2F13", Some("#377BB3"));
        assert_ne!(first.muted, light.muted);
        assert_eq!(light.selection, "#d7e5f0");
    }

    #[test]
    fn light_seeds_are_the_lift_canon_of_dark() {
        // The reference light seeds are liftForContrast(dark, '#ffffff', 4.5)
        // (theme.ts:395-418); these are its values.
        let light = light_seeds();
        assert_eq!(light.accent, "#956e00");
        assert_eq!(light.primary, "#867000");
        assert_eq!(light.border.as_deref(), Some("#a56628"));
        assert_eq!(light.error, "#c14240");
        assert_eq!(light.ok, "#367e39");
        assert_eq!(light.shell_dollar, "#377bb3");
        assert_eq!(light.status_bad, "#a65a00");
        assert_eq!(light.status_critical, "#b94d4d");
        assert_eq!(light.status_good, "#5c7a5c");
        assert_eq!(light.status_warn, "#867000");
        assert_eq!(light.warn, "#956115");
        // Text and prompt are ink, not lifts (theme.ts:401-402).
        assert_eq!(light.text, "#3D2F13");
        assert_eq!(light.prompt.as_deref(), Some("#2B2014"));
    }

    #[test]
    fn lift_for_contrast_matches_xterm_semantics() {
        // Colors that already clear the ratio pass through byte-identical.
        assert_eq!(lift_for_contrast("#3D2F13", "#ffffff", 4.5), "#3D2F13");
        assert_eq!(lift_for_contrast("#FFF8DC", "#101014", 1.45), "#FFF8DC");
        // Failing colors step toward the readable pole.
        assert_eq!(lift_for_contrast("#FFD700", "#ffffff", 4.5), "#867000");
        assert_eq!(lift_for_contrast("#000000", "#101014", 2.2), "#595959");
    }

    #[test]
    fn adaptation_rescues_unreadable_foregrounds_and_flips_wrong_polarity_fills() {
        let mut colors = ThemeColors::default();
        colors.background = "#ffffff".into();
        colors.foreground = "#FFF8DC".into();
        colors.completion_bg = "#000000".into();
        adapt_colors_to_background(&mut colors, true, "#f0f0f0", "#e0e0e0", "#d0d0d0");
        assert_ne!(colors.foreground, "#FFF8DC");
        assert!(
            contrast_ratio(&colors.foreground, "#ffffff").unwrap() >= LIGHT_DISPLAY_MIN_CONTRAST
        );
        assert_eq!(colors.completion_bg, "#f0f0f0");

        // On the dark background the authored palette already reads: untouched.
        let mut dark = ThemeColors::default();
        let before = dark.primary.clone();
        adapt_colors_to_background(&mut dark, false, "#000000", "#000000", "#000000");
        assert_eq!(dark.primary, before);
    }

    #[test]
    fn ansi256_quantizes_known_values() {
        // Near-black and near-white sit on the grey-ramp ends of the cube.
        assert_eq!(rich_eight_bit_color_number((0, 0, 0)), 16);
        assert_eq!(rich_eight_bit_color_number((255, 255, 255)), 231);
        // Pure gold maps to cube index 220.
        assert_eq!(to_ansi256((255, 215, 0)), 220);
        // Mid grey is bucket 245, the muted bucket the reference pins.
        assert_eq!(to_ansi256((138, 138, 138)), 245);
        // Pure red is cube index 196.
        assert_eq!(to_ansi256((255, 0, 0)), 196);
        // White is too bright as a light-terminal foreground, so the
        // readability search replaces 231 with a darker tone (theme.ts:219-224).
        assert_eq!(to_ansi256((255, 255, 255)), 95);
    }

    #[test]
    fn ansi256_level_quantizes_foregrounds_and_keeps_fills() {
        let colors = default_theme().colors.for_color_level(ColorLevel::Ansi256);
        assert_eq!(colors.muted, "245");
        assert_eq!(colors.secondary, "245");
        assert_eq!(colors.session_label, "245");
        assert_eq!(colors.foreground, "136");
        assert!(matches!(
            ThemeColors::parse_color(&colors.foreground),
            Color::Indexed(_)
        ));
        // Fills and the background stay as authored, like the reference.
        assert_eq!(colors.primary, "#FFD700");
        assert_eq!(colors.background, "#101014");
        assert_eq!(colors.completion_bg, "#1a1a2e");
    }

    #[test]
    fn truecolor_level_is_the_identity() {
        let colors = default_theme().colors;
        assert_eq!(colors.for_color_level(ColorLevel::TrueColor), colors);
    }

    #[test]
    fn xterm_cube_round_trips_its_own_colors() {
        // Colors bright enough to trigger the light-terminal search (e.g. 231,
        // pure white) are excluded: there the search deliberately answers
        // something darker than the cube.
        for index in [16_u8, 21, 196, 220, 233, 245] {
            assert_eq!(to_ansi256(xterm_eight_bit_rgb(index)), index);
        }
    }
}
