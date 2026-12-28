//! Inline image previews for the transcript.
//!
//! The terminal decides the shape: kitty/Ghostty paint Unicode placeholder
//! grids (`U+10EEEE`), every other terminal gets truecolor half-blocks. Ported
//! from the reference `ui-tui/src/lib/terminalGraphics.ts` and
//! `agent/terminal_image.py`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use base64::Engine;
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// Largest preview drawn in the transcript, in cells.
pub const PREVIEW_COLS: usize = 64;
/// Tallest preview, in cells (one cell is two pixel rows).
pub const PREVIEW_ROWS: usize = 16;
/// How many decoded previews the cache keeps.
const CACHE_CAPACITY: usize = 48;
/// Pixels below this alpha show the terminal background.
const MIN_ALPHA: u8 = 32;
/// The kitty placeholder character.
const KITTY_PLACEHOLDER: char = '\u{10EEEE}';
/// Row diacritics, from kitty's rowcolumn-diacritics table.
///
/// shortcut: covers the 16-row preview budget, extend the table for taller
/// grids.
const ROWCOL_DIACRITICS: [u32; PREVIEW_ROWS] = [
    0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C,
    0x0350, 0x0351, 0x0352, 0x0357,
];

/// Which image form the terminal paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Graphics {
    /// kitty Unicode placeholders.
    Kitty,
    /// Truecolor half-blocks (`▀` / `▄`).
    HalfBlock,
}

/// Pick the image form from environment values, like the reference.
///
/// `env` looks up one variable, so tests need no process environment.
pub fn detect_terminal_graphics(env: &dyn Fn(&str) -> Option<String>) -> Graphics {
    let raw = |key: &str| env(key).unwrap_or_default();
    let lower = |value: String| value.trim().to_lowercase();
    let term = lower(raw("TERM"));
    let program = lower(raw("TERM_PROGRAM"));
    let set = |key: &str| !raw(key).is_empty();

    // VS Code/Cursor don't scrub an inherited KITTY_WINDOW_ID; xterm.js shows
    // tofu.
    if program == "vscode" || raw("HERMES_PTY_HOST") == "dashboard" {
        return Graphics::HalfBlock;
    }
    // Multiplexers swallow the APC transmit (tmux without allow-passthrough,
    // screen always).
    if set("TMUX") || set("STY") {
        return Graphics::HalfBlock;
    }
    // WezTerm speaks kitty APC but paints placeholders as tofu.
    if program == "wezterm" || set("WEZTERM_PANE") {
        return Graphics::HalfBlock;
    }
    let kitty = set("KITTY_WINDOW_ID")
        || set("GHOSTTY_RESOURCES_DIR")
        || term.contains("kitty")
        || term.contains("ghostty")
        || program == "ghostty";
    if kitty {
        Graphics::Kitty
    } else {
        Graphics::HalfBlock
    }
}

/// The current process's image form.
pub fn terminal_graphics() -> Graphics {
    detect_terminal_graphics(&|key| std::env::var(key).ok())
}

/// One half-block cell: `▀` with the top pixel as foreground and the bottom as
/// background; a transparent half shows the terminal background.
fn half_block(top: [u8; 4], bottom: [u8; 4]) -> Span<'static> {
    let rgb = |p: [u8; 4]| Color::Rgb(p[0], p[1], p[2]);
    match (top[3] >= MIN_ALPHA, bottom[3] >= MIN_ALPHA) {
        (false, false) => Span::raw(" "),
        (false, true) => Span::styled("▄", Style::default().fg(rgb(bottom))),
        (true, false) => Span::styled("▀", Style::default().fg(rgb(top))),
        (true, true) => Span::styled("▀", Style::default().fg(rgb(top)).bg(rgb(bottom))),
    }
}

/// Downscale to half-block lines: `target_cols` wide, keeping the aspect
/// unless `rows` pins the cell height.
pub fn half_block_lines(
    pixels: &RgbaImage,
    target_cols: usize,
    rows: Option<usize>,
) -> Vec<Line<'static>> {
    if pixels.width() == 0 || pixels.height() == 0 || target_cols == 0 {
        return Vec::new();
    }
    let (cols, pixel_rows) = match rows {
        None => {
            let cols = target_cols.clamp(4, PREVIEW_COLS);
            let aspect = pixels.height() as f64 / pixels.width() as f64;
            let cell_rows = ((cols as f64 * aspect * 0.5).round() as usize).clamp(2, PREVIEW_ROWS);
            (cols, cell_rows)
        }
        Some(rows) => (
            target_cols.clamp(1, PREVIEW_COLS),
            rows.clamp(1, PREVIEW_ROWS),
        ),
    };
    let scaled = image::imageops::resize(
        pixels,
        cols as u32,
        (pixel_rows * 2) as u32,
        image::imageops::FilterType::Lanczos3,
    );
    let pixel = |x: u32, y: u32| {
        let p = scaled.get_pixel(x, y);
        [p[0], p[1], p[2], p[3]]
    };
    (0..pixel_rows as u32)
        .map(|y| {
            Line::from(
                (0..cols as u32)
                    .map(|x| half_block(pixel(x, y * 2), pixel(x, y * 2 + 1)))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

/// One kitty APC escape for `data`, chunked into ≤4096-byte `m` pieces.
fn kitty_apc(ctrl: &str, data: &str) -> String {
    let pieces: Vec<&str> = if data.is_empty() {
        vec![""]
    } else {
        data.as_bytes()
            .chunks(4096)
            .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
            .collect()
    };
    let last = pieces.len() - 1;
    pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| {
            let head = if index == 0 {
                format!("{ctrl},")
            } else {
                String::new()
            };
            format!("\x1b_G{head}m={};{piece}\x1b\\", usize::from(index != last))
        })
        .collect()
}

/// Encode `pixels` as PNG base64 for a kitty transfer.
fn png_b64(pixels: &RgbaImage) -> Option<String> {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            pixels.as_raw(),
            pixels.width(),
            pixels.height(),
            ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(png))
}

/// kitty virtual placement (`U=1`): transmit once, then paint placeholders.
///
/// `q=2` mutes replies that would corrupt the screen; re-sending the same `i`
/// replaces the image in place.
pub fn encode_kitty_virtual(pixels: &RgbaImage, image_id: u32, cols: usize, rows: usize) -> String {
    let Some(data) = png_b64(pixels) else {
        return String::new();
    };
    kitty_apc(
        &format!(
            "a=T,U=1,i={image_id},c={},r={},f=100,q=2",
            cols.max(1),
            rows.max(1)
        ),
        &data,
    )
}

/// The foreground color that encodes `image_id` for kitty (`#rrggbb`).
pub fn kitty_color(image_id: u32) -> Color {
    Color::Rgb(
        ((image_id >> 16) & 0xFF) as u8,
        ((image_id >> 8) & 0xFF) as u8,
        (image_id & 0xFF) as u8,
    )
}

/// Placeholder text grid: the first cell carries the row diacritic, the rest
/// auto-increment the column; the foreground color encodes the image id.
pub fn kitty_placeholder_lines(cols: usize, rows: usize, image_id: u32) -> Vec<Line<'static>> {
    let cols = cols.max(1);
    let style = Style::default().fg(kitty_color(image_id));
    (0..rows.max(1))
        .map(|row| {
            let diacritic = char::from_u32(ROWCOL_DIACRITICS[row.min(ROWCOL_DIACRITICS.len() - 1)])
                .unwrap_or_default();
            let mut text = String::from(KITTY_PLACEHOLDER);
            text.push(diacritic);
            text.push_str(&KITTY_PLACEHOLDER.to_string().repeat(cols - 1));
            Line::styled(text, style)
        })
        .collect()
}

/// Least-recently-used store of rendered previews, keyed by image path.
#[derive(Default)]
pub struct PreviewCache {
    entries: HashMap<PathBuf, Vec<Line<'static>>>,
    order: VecDeque<PathBuf>,
}

impl PreviewCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn touch(&mut self, path: &Path) {
        self.order.retain(|known| known != path);
        self.order.push_back(path.to_path_buf());
    }

    fn insert(&mut self, path: PathBuf, lines: Vec<Line<'static>>) {
        if let Some(oldest) = self.order.front().cloned() {
            if self.entries.len() >= CACHE_CAPACITY && !self.entries.contains_key(&path) {
                self.entries.remove(&oldest);
                self.order.pop_front();
            }
        }
        self.touch(&path);
        self.entries.insert(path, lines);
    }

    /// The preview for `path`, decoding it once; `render` builds the lines for
    /// a freshly decoded image.
    pub fn lines(
        &mut self,
        path: &Path,
        render: impl FnOnce(&RgbaImage) -> Vec<Line<'static>>,
    ) -> Option<&[Line<'static>]> {
        if !self.entries.contains_key(path) {
            let pixels = image::open(path).ok()?.to_rgba8();
            let lines = render(&pixels);
            self.insert(path.to_path_buf(), lines);
        }
        self.touch(path);
        self.entries.get(path).map(Vec::as_slice)
    }
}

/// Renders image previews for the transcript and keeps what the terminal
/// needs to paint them.
pub struct Previewer {
    graphics: Graphics,
    cache: std::cell::RefCell<PreviewCache>,
    /// Escape sequences the runtime must write after the frame (kitty
    /// transmits are out-of-band).
    pending: std::cell::RefCell<Vec<String>>,
}

impl Previewer {
    pub fn new(graphics: Graphics) -> Self {
        Self {
            graphics,
            cache: std::cell::RefCell::new(PreviewCache::new()),
            pending: std::cell::RefCell::new(Vec::new()),
        }
    }

    pub fn graphics(&self) -> Graphics {
        self.graphics
    }

    /// The preview lines for `path`, or `None` when the file is not a
    /// decodable image.
    pub fn preview(&self, path: &Path, cols: usize) -> Option<Vec<Line<'static>>> {
        let graphics = self.graphics;
        let pending = &self.pending;
        self.cache
            .borrow_mut()
            .lines(path, |pixels| match graphics {
                Graphics::HalfBlock => half_block_lines(pixels, cols, None),
                Graphics::Kitty => {
                    let cols = cols.clamp(1, PREVIEW_COLS);
                    let aspect = pixels.height() as f64 / pixels.width().max(1) as f64;
                    let rows =
                        ((cols as f64 * aspect * 0.5).round() as usize).clamp(1, PREVIEW_ROWS);
                    let id = image_id(path);
                    pending
                        .borrow_mut()
                        .push(encode_kitty_virtual(pixels, id, cols, rows));
                    kitty_placeholder_lines(cols, rows, id)
                }
            })
            .map(<[Line<'static>]>::to_vec)
    }

    /// Escapes to write to the terminal after the current frame.
    pub fn take_pending(&self) -> Vec<String> {
        std::mem::take(&mut self.pending.borrow_mut())
    }
}

/// A stable kitty image id for `path` (never zero: kitty treats 0 as "none").
fn image_id(path: &Path) -> u32 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    (hasher.finish() as u32 & 0xFFFFFF).max(1)
}

/// Pictures that this process attached, by the content hash of their stored copy. A marker in
/// a submitted text turns into a picture only when its hash is here, so a text that imitates a
/// marker (a chat message, a reply of the model) attaches nothing.
fn attached() -> &'static std::sync::Mutex<HashMap<String, hermes_core::ImageAttachment>> {
    static ATTACHED: std::sync::OnceLock<
        std::sync::Mutex<HashMap<String, hermes_core::ImageAttachment>>,
    > = std::sync::OnceLock::new();
    ATTACHED.get_or_init(Default::default)
}

const MARKER_OPEN: &str = "\u{27E6}img:";
const MARKER_CLOSE: char = '\u{27E7}';

/// Register a stored picture and return the marker that stands for it in a submitted text.
pub(crate) fn register_attachment(image: &hermes_core::ImageAttachment) -> String {
    let stem = Path::new(&image.path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Ok(mut map) = attached().lock() {
        map.insert(stem.clone(), image.clone());
    }
    format!("{MARKER_OPEN}{stem}{MARKER_CLOSE}")
}

/// Split a submitted text into its markers and the plain parts. `render` decides what a known
/// picture becomes in the text; an unknown marker stays as typed.
fn replace_markers(
    text: &str,
    mut render: impl FnMut(&hermes_core::ImageAttachment) -> String,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(MARKER_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + MARKER_OPEN.len()..];
        let known = after.find(MARKER_CLOSE).and_then(|end| {
            let image = attached().lock().ok()?.get(&after[..end]).cloned()?;
            Some((end, image))
        });
        match known {
            Some((end, image)) => {
                out.push_str(&render(&image));
                rest = &after[end + MARKER_CLOSE.len_utf8()..];
            }
            None => {
                out.push_str(MARKER_OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The text of a submitted draft and its pictures: every known marker becomes `[Image #N]` in
/// the text and one entry of the list.
pub(crate) fn split_pictures(text: &str) -> (String, Vec<hermes_core::ImageAttachment>) {
    let mut images = Vec::new();
    let text = replace_markers(text, |image| {
        images.push(image.clone());
        format!("[Image #{}]", images.len())
    });
    (text, images)
}

/// The draft text of a sent message that is taken back: its `[Image #N]` placeholders become
/// chips again, one per stored picture, and pictures without a placeholder are appended.
pub(crate) fn restore_chips(text: &str, images: &[hermes_core::ImageAttachment]) -> String {
    let mut rest = text;
    let mut out = String::with_capacity(text.len());
    let mut used = 0;
    while let Some(start) = rest.find("[Image #") {
        let after = &rest[start + "[Image #".len()..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        let numbered = digits > 0 && after[digits..].starts_with(']');
        let number: usize = if numbered {
            after[..digits].parse().unwrap_or(0)
        } else {
            0
        };
        match images.get(number.wrapping_sub(1)) {
            Some(image) => {
                out.push_str(&rest[..start]);
                out.push_str(&register_attachment(image));
                used += 1;
                rest = &after[digits + 1..];
            }
            None => {
                out.push_str(&rest[..start + "[Image #".len()]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    if used == 0 {
        for image in images {
            out.push_str(&register_attachment(image));
        }
    }
    out
}

/// The text of a draft with each known marker shown as a `[Image #N]` label, and the pairs of
/// label and marker for the chips of the composer.
pub(crate) fn chips_of(text: &str, chips: &mut Vec<(String, String)>) -> String {
    replace_markers(text, |image| {
        let label = format!("[Image #{}]", chips.len() + 1);
        chips.push((label.clone(), register_attachment(image)));
        label
    })
}

/// The text for a model that cannot see: each marker becomes the note for `vision_analyze`.
pub(crate) fn blind_text(text: &str) -> String {
    replace_markers(text, |image| image_note(Path::new(&image.path)))
}

/// The text for the history of the draft: a marker is only a chip there.
pub(crate) fn plain_text(text: &str) -> String {
    let mut number = 0;
    replace_markers(text, |_| {
        number += 1;
        format!("[Image #{number}]")
    })
}

/// True when a draft holds a registered picture marker.
#[cfg(test)]
pub(crate) fn has_pictures(text: &str) -> bool {
    let mut found = false;
    replace_markers(text, |_| {
        found = true;
        String::new()
    });
    found
}

/// `vision_analyze` is registered only with this key.
pub(crate) fn vision_tool_available() -> bool {
    std::env::var_os("OPENAI_API_KEY").is_some()
}

/// The two lines that tell the model about an attached image.
pub(crate) fn image_note(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    format!(
        "[The user attached an image: {name}]\n\
         [Examine it with the vision_analyze tool using image_url: {}]",
        path.display()
    )
}

/// The image file named by a paste or by `/image`: the quoted, shell-escaped, `file://` and
/// `~/` forms that terminals send for a dropped file.
pub(crate) fn image_path(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.contains('\n') {
        return None;
    }
    let unquoted = ['\'', '"']
        .iter()
        .find_map(|&quote| text.strip_prefix(quote)?.strip_suffix(quote));
    let path = match (unquoted, text.strip_prefix("file://")) {
        (Some(path), _) => path.to_owned(),
        (None, Some(uri)) => urlencoding::decode(uri).ok()?.into_owned(),
        (None, None) => {
            let mut chars = text.chars();
            std::iter::from_fn(|| match chars.next()? {
                '\\' => chars.next(),
                ch => Some(ch),
            })
            .collect()
        }
    };
    let path = match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(path),
    };
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    ["png", "jpg", "jpeg", "gif", "webp", "bmp"]
        .contains(&extension.as_str())
        .then_some(path)
        .filter(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn graphics_follow_the_reference_rules() {
        assert_eq!(detect_terminal_graphics(&env(&[])), Graphics::HalfBlock);
        assert_eq!(
            detect_terminal_graphics(&env(&[("KITTY_WINDOW_ID", "1")])),
            Graphics::Kitty
        );
        assert_eq!(
            detect_terminal_graphics(&env(&[("GHOSTTY_RESOURCES_DIR", "/x")])),
            Graphics::Kitty
        );
        assert_eq!(
            detect_terminal_graphics(&env(&[("TERM", "xterm-ghostty")])),
            Graphics::Kitty
        );
        // A multiplexer or WezTerm drops the kitty placeholders.
        assert_eq!(
            detect_terminal_graphics(&env(&[("KITTY_WINDOW_ID", "1"), ("TMUX", "/tmp/x")])),
            Graphics::HalfBlock
        );
        assert_eq!(
            detect_terminal_graphics(&env(&[("TERM_PROGRAM", "WezTerm")])),
            Graphics::HalfBlock
        );
        assert_eq!(
            detect_terminal_graphics(&env(&[
                ("KITTY_WINDOW_ID", "1"),
                ("TERM_PROGRAM", "vscode")
            ])),
            Graphics::HalfBlock
        );
    }

    fn pixel(r: u8, g: u8, b: u8, a: u8) -> RgbaImage {
        RgbaImage::from_pixel(1, 1, image::Rgba([r, g, b, a]))
    }

    #[test]
    fn half_blocks_pair_two_pixel_rows() {
        // 1×2 image: red over opaque blue -> one ▀ cell, fg red, bg blue.
        let mut image = RgbaImage::new(1, 2);
        image.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        image.put_pixel(0, 1, image::Rgba([0, 0, 255, 255]));
        let lines = half_block_lines(&image, 8, Some(1));
        assert_eq!(lines.len(), 1);
        let span = &lines[0].spans[0];
        assert_eq!(span.content, "▀");
        assert_eq!(span.style.fg, Some(Color::Rgb(255, 0, 0)));
        assert_eq!(span.style.bg, Some(Color::Rgb(0, 0, 255)));

        // A transparent bottom half keeps only the foreground.
        let mut faded = RgbaImage::new(1, 2);
        faded.put_pixel(0, 0, image::Rgba([0, 255, 0, 255]));
        faded.put_pixel(0, 1, image::Rgba([0, 0, 0, 10]));
        let lines = half_block_lines(&faded, 8, Some(1));
        let span = &lines[0].spans[0];
        assert_eq!(span.content, "▀");
        assert_eq!(span.style.fg, Some(Color::Rgb(0, 255, 0)));
        assert_eq!(span.style.bg, None);

        // Both halves transparent -> a blank cell.
        let blank = half_block_lines(&pixel(0, 0, 0, 0), 8, Some(1));
        assert_eq!(blank[0].spans[0].content, " ");
    }

    #[test]
    fn kitty_placeholders_encode_rows_and_color() {
        let lines = kitty_placeholder_lines(3, 2, 0x123456);
        assert_eq!(lines.len(), 2);
        let first: String = lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(
            first,
            format!("\u{10EEEE}\u{0305}{}{}", '\u{10EEEE}', '\u{10EEEE}')
        );
        assert_eq!(lines[0].style.fg, Some(Color::Rgb(0x12, 0x34, 0x56)));
        let second: String = lines[1]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(second.starts_with("\u{10EEEE}\u{030D}"));
    }

    #[test]
    fn kitty_transmit_is_one_apc_escape() {
        let escape = encode_kitty_virtual(&pixel(255, 0, 0, 255), 7, 2, 1);
        assert!(escape.starts_with("\x1b_G"), "{escape:?}");
        assert!(escape.contains("a=T,U=1,i=7,c=2,r=1,f=100,q=2,m=0;"));
        assert!(escape.ends_with("\x1b\\"));
    }

    #[test]
    fn preview_cache_evicts_the_oldest_entry() {
        let mut cache = PreviewCache::new();
        for index in 0..CACHE_CAPACITY + 1 {
            cache.insert(PathBuf::from(format!("{index}.png")), Vec::new());
        }
        assert_eq!(cache.len(), CACHE_CAPACITY);
        assert!(!cache.entries.contains_key(Path::new("0.png")));
        assert!(cache.entries.contains_key(Path::new("48.png")));
        // Reading an entry makes it the newest again.
        cache.touch(Path::new("1.png"));
        cache.insert(PathBuf::from("new.png"), Vec::new());
        assert!(cache.entries.contains_key(Path::new("1.png")));
        assert!(!cache.entries.contains_key(Path::new("2.png")));
    }
}
