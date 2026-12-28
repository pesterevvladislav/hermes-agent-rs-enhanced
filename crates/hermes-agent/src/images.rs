//! Pictures attached to a user message: the checks, the stored copy and the loader that the
//! providers use at the request build.
//!
//! Limits from the guides of the providers:
//! - Anthropic vision guide: JPEG, PNG, GIF and WebP; at most 8000x8000 px per image; at most
//!   10 MB per image when base64 encoded (so about 7.5 MB of raw bytes); the model reads the long
//!   edge at 1568 px (standard) or 2576 px (high resolution), so a larger picture only costs
//!   upload time.
//! - OpenAI images guide: PNG, JPEG, WebP and non-animated GIF; data URLs are accepted by the
//!   chat completions `image_url` part and by the responses `input_image` part.
//!
//! A picture above those sizes is scaled down to a long edge of 2576 px, or refused.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use base64::Engine;
use hermes_core::ImageAttachment;
use sha2::{Digest, Sha256};

/// Token estimate of one picture. The documented maximum of the standard tier is 1568 visual
/// tokens; a base64 length would be wrong by orders of magnitude.
pub const TOKENS_PER_IMAGE: usize = 1600;

/// The raw size above which a picture is scaled (10 MB of base64 is about 7.5 MB of bytes).
const MAX_RAW_BYTES: usize = 7_500_000;
/// The edge above which a picture is scaled.
const MAX_EDGE: u32 = 8000;
/// The long edge of a scaled picture.
const SCALED_EDGE: u32 = 2576;
/// A file above this size is never read.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// The side above which a picture is refused before any decoding.
const MAX_SIDE: u32 = 20_000;
/// The memory the decoder may allocate for one picture.
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// The media type of the bytes by their magic number, or `None` when they are no picture of a
/// supported format.
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// The folder of the stored copies.
pub fn images_dir(home: &Path) -> PathBuf {
    home.join("images")
}

/// True when the model can take a picture. Known models follow the metadata; an unknown name is
/// judged by its family.
pub fn model_sees_images(model: &str) -> bool {
    if let Some(info) = hermes_intelligence::model_metadata::get_model_info(model) {
        return info.supports_vision;
    }
    let name = model.to_ascii_lowercase();
    if gpt_version_sees_images(&name) {
        return true;
    }
    ["claude", "gemini", "llava", "vision", "-vl", "gemma3"]
        .iter()
        .any(|family| name.contains(family))
}

/// True for a `gpt-<version>` name whose version reads as 4o, 4.1 or newer, or 5 and newer.
/// The version is parsed as a number, so a later major version needs no new list entry.
fn gpt_version_sees_images(name: &str) -> bool {
    let Some(start) = name.find("gpt-") else {
        return false;
    };
    let rest = &name[start + 4..];
    let major_len = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    let Ok(major) = rest[..major_len].parse::<u32>() else {
        return false;
    };
    if major >= 5 {
        return true;
    }
    if major != 4 {
        return false;
    }
    let after = &rest[major_len..];
    if after.starts_with('o') {
        return true;
    }
    let minor: String = after
        .strip_prefix('.')
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    minor.parse::<u32>().is_ok_and(|m| m >= 1)
}

/// The decoder limits applied before any decoding.
fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits
}

fn limited_reader(bytes: &[u8]) -> image::ImageReader<Cursor<&[u8]>> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes));
    reader.limits(decode_limits());
    reader
}

fn scale_down(bytes: &[u8], media_type: &str) -> Result<(Vec<u8>, &'static str), String> {
    let decoded = limited_reader(bytes)
        .with_guessed_format()
        .map_err(|e| format!("the picture cannot be decoded: {e}"))?
        .decode()
        .map_err(|e| format!("the picture cannot be decoded: {e}"))?;
    let small = decoded.thumbnail(SCALED_EDGE, SCALED_EDGE);
    let encode = |format: image::ImageFormat| -> Result<Vec<u8>, String> {
        let mut out = Cursor::new(Vec::new());
        let prepared = if format == image::ImageFormat::Jpeg {
            image::DynamicImage::ImageRgb8(small.to_rgb8())
        } else {
            small.clone()
        };
        prepared
            .write_to(&mut out, format)
            .map_err(|e| format!("the picture cannot be scaled: {e}"))?;
        Ok(out.into_inner())
    };
    if media_type != "image/jpeg" {
        let png = encode(image::ImageFormat::Png)?;
        if png.len() <= MAX_RAW_BYTES {
            return Ok((png, "image/png"));
        }
    }
    let jpeg = encode(image::ImageFormat::Jpeg)?;
    if jpeg.len() <= MAX_RAW_BYTES {
        Ok((jpeg, "image/jpeg"))
    } else {
        Err("the picture is too big for the model even after scaling".to_string())
    }
}

/// Check the bytes of a picture, scale them when a provider would refuse them, and return the
/// bytes to keep with their media type.
pub fn prepare_bytes(bytes: Vec<u8>) -> Result<(Vec<u8>, &'static str), String> {
    let media_type = detect_media_type(&bytes).ok_or_else(|| {
        "the file is not a PNG, JPEG, GIF or WebP picture (checked by its content)".to_string()
    })?;
    let dimensions = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());
    if dimensions.is_some_and(|(w, h)| w > MAX_SIDE || h > MAX_SIDE) {
        return Err(format!(
            "the picture is larger than {MAX_SIDE} px on a side and is refused"
        ));
    }
    let too_wide = dimensions.is_some_and(|(w, h)| w > MAX_EDGE || h > MAX_EDGE);
    if bytes.len() > MAX_RAW_BYTES || too_wide {
        return scale_down(&bytes, media_type);
    }
    Ok((bytes, media_type))
}

/// Keep the bytes in `<home>/images`, named by their content hash, mode 0600. The same bytes
/// give the same file, so every request of a chat sends the same picture.
pub fn store_bytes(home: &Path, bytes: Vec<u8>) -> Result<ImageAttachment, String> {
    let (bytes, media_type) = prepare_bytes(bytes)?;
    let hash = sha256_hex(&bytes);
    let dir = images_dir(home);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create the image folder: {e}"))?;
    let path = dir.join(format!("{hash}.{}", extension(media_type)));
    if !path.is_file() {
        write_private(&path, &bytes).map_err(|e| format!("cannot keep the picture: {e}"))?;
    }
    Ok(ImageAttachment {
        path: path.to_string_lossy().into_owned(),
        media_type: media_type.to_string(),
    })
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// Attach a file: the read guard (after links are resolved), a regular file, the magic bytes,
/// then the stored copy.
pub fn attach_file(home: &Path, source: &Path) -> Result<ImageAttachment, String> {
    hermes_tools::guarded_files::check_read_access(source).map_err(|e| e.to_string())?;
    let resolved = source
        .canonicalize()
        .map_err(|e| format!("cannot open the file: {e}"))?;
    hermes_tools::guarded_files::check_read_access(&resolved).map_err(|e| e.to_string())?;
    let meta = std::fs::metadata(&resolved).map_err(|e| format!("cannot open the file: {e}"))?;
    if !meta.is_file() {
        return Err("only a regular file can be attached".to_string());
    }
    if meta.len() > MAX_SOURCE_BYTES {
        return Err("the file is too big to attach".to_string());
    }
    let bytes = std::fs::read(&resolved).map_err(|e| format!("cannot read the file: {e}"))?;
    store_bytes(home, bytes)
}

/// The total bytes of base64 text that the in-memory cache of loaded pictures may hold.
const CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;

/// Base64 texts of stored copies by content hash, oldest first out when the total is above the
/// bound.
#[derive(Default)]
struct Base64Cache {
    entries: std::collections::HashMap<String, (&'static str, std::sync::Arc<String>)>,
    order: std::collections::VecDeque<String>,
    total: usize,
}

impl Base64Cache {
    fn get(&self, hash: &str) -> Option<(&'static str, std::sync::Arc<String>)> {
        self.entries.get(hash).cloned()
    }

    fn insert(
        &mut self,
        hash: &str,
        media_type: &'static str,
        data: std::sync::Arc<String>,
        cap: usize,
    ) {
        if data.len() > cap || self.entries.contains_key(hash) {
            return;
        }
        self.total += data.len();
        self.entries.insert(hash.to_owned(), (media_type, data));
        self.order.push_back(hash.to_owned());
        while self.total > cap {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((_, gone)) = self.entries.remove(&oldest) {
                self.total -= gone.len();
            }
        }
    }
}

fn base64_cache() -> &'static std::sync::Mutex<Base64Cache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Base64Cache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The hash part of a stored copy name: 64 lowercase hex digits and a known extension.
fn stored_name_hash(name: &str) -> Option<&str> {
    let (stem, ext) = name.split_once('.')?;
    let valid_stem =
        stem.len() == 64 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (valid_stem && matches!(ext, "png" | "jpg" | "gif" | "webp")).then_some(stem)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The base64 of a stored copy of the running profile (`hermes_home()`).
pub fn load_base64(image: &ImageAttachment) -> Option<(&'static str, String)> {
    load_base64_in(&hermes_config::hermes_home(), image)
}

/// The base64 of a stored copy with its media type, or `None` when the copy is gone, is not a
/// stored copy of `home`, or is no longer a picture. A path is accepted only when, after links
/// are resolved, the file lies directly in the image folder of `home`, is named
/// `<64 hex>.<ext>`, is a regular file of at most `MAX_RAW_BYTES`, and its content hash equals
/// the name. The media type follows the bytes, not the saved record.
pub fn load_base64_in(home: &Path, image: &ImageAttachment) -> Option<(&'static str, String)> {
    let resolved = Path::new(&image.path).canonicalize().ok()?;
    let dir = images_dir(home).canonicalize().ok()?;
    if resolved.parent()? != dir {
        return None;
    }
    let hash = stored_name_hash(resolved.file_name()?.to_str()?)?.to_owned();
    let meta = std::fs::metadata(&resolved).ok()?;
    if !meta.is_file() || meta.len() > MAX_RAW_BYTES as u64 {
        return None;
    }
    if let Some((media_type, data)) = base64_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&hash)
    {
        return Some((media_type, data.as_str().to_owned()));
    }
    let bytes = std::fs::read(&resolved).ok()?;
    if bytes.len() > MAX_RAW_BYTES || sha256_hex(&bytes) != hash {
        return None;
    }
    let media_type = detect_media_type(&bytes)?;
    let data = std::sync::Arc::new(base64::engine::general_purpose::STANDARD.encode(bytes));
    base64_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(&hash, media_type, data.clone(), CACHE_MAX_BYTES);
    Some((media_type, data.as_str().to_owned()))
}

/// The short text part that stands in for a picture whose copy is gone.
pub const MISSING_IMAGE_TEXT: &str = "[An attached picture is no longer available]";

/// The short text part that stands in for a picture that a blind model cannot see.
pub const BLIND_MODEL_IMAGE_TEXT: &str =
    "[An attached picture is not shown: this model cannot see pictures]";

/// The messages as the model gets them: a model that cannot see gets no picture.
pub fn visible_to<'a>(
    messages: &'a [hermes_core::Message],
    model: &str,
) -> std::borrow::Cow<'a, [hermes_core::Message]> {
    if messages.iter().all(|m| m.images.is_empty()) || model_sees_images(model) {
        return std::borrow::Cow::Borrowed(messages);
    }
    std::borrow::Cow::Owned(
        messages
            .iter()
            .cloned()
            .map(|mut m| {
                if !m.images.is_empty() {
                    let notes = vec![BLIND_MODEL_IMAGE_TEXT; m.images.len()].join("\n");
                    m.content = Some(match m.content.take().filter(|text| !text.is_empty()) {
                        Some(text) => format!("{text}\n{notes}"),
                        None => notes,
                    });
                    m.images.clear();
                }
                m
            })
            .collect(),
    )
}

fn missing_text_part(kind: &str) -> serde_json::Value {
    serde_json::json!({"type": kind, "text": MISSING_IMAGE_TEXT})
}

/// Anthropic image blocks (base64 source), or a short text block for a missing copy.
pub fn anthropic_blocks(images: &[ImageAttachment]) -> Vec<serde_json::Value> {
    images
        .iter()
        .map(|image| match load_base64(image) {
            Some((media_type, data)) => serde_json::json!({
                "type": "image",
                "source": {"type": "base64", "media_type": media_type, "data": data},
            }),
            None => missing_text_part("text"),
        })
        .collect()
}

/// The `content` of a Chat Completions user message with pictures: the text part, then one
/// `image_url` part per picture with a data URL.
pub fn chat_content(text: Option<&str>, images: &[ImageAttachment]) -> serde_json::Value {
    let mut parts = Vec::new();
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        parts.push(serde_json::json!({"type": "text", "text": text}));
    }
    for image in images {
        parts.push(match load_base64(image) {
            Some((media_type, data)) => serde_json::json!({
                "type": "image_url",
                "image_url": {"url": format!("data:{media_type};base64,{data}")},
            }),
            None => missing_text_part("text"),
        });
    }
    serde_json::Value::Array(parts)
}

/// The `content` of a Responses user item with pictures: `input_text`, then `input_image`.
pub fn responses_content(text: Option<&str>, images: &[ImageAttachment]) -> serde_json::Value {
    let mut parts = Vec::new();
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        parts.push(serde_json::json!({"type": "input_text", "text": text}));
    }
    for image in images {
        parts.push(match load_base64(image) {
            Some((media_type, data)) => serde_json::json!({
                "type": "input_image",
                "image_url": format!("data:{media_type};base64,{data}"),
            }),
            None => missing_text_part("input_text"),
        });
    }
    serde_json::Value::Array(parts)
}

/// The base64 list of the ollama `images` field. A missing copy is skipped.
pub fn ollama_images(images: &[ImageAttachment]) -> Vec<String> {
    images
        .iter()
        .filter_map(|image| load_base64(image).map(|(_, data)| data))
        .collect()
}

/// A real 2x2 PNG and its stored copy, for the tests of the providers.
#[cfg(test)]
pub(crate) fn tiny_png() -> Vec<u8> {
    let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        2,
        2,
        image::Rgb([200, 10, 10]),
    ));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_named_png_that_is_no_picture_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("fake.png");
        std::fs::write(&fake, b"not a picture at all").unwrap();
        let err = attach_file(&tmp.path().join("home"), &fake).unwrap_err();
        assert!(err.contains("not a PNG"), "{err}");
    }

    #[test]
    fn a_copy_is_named_by_hash_and_private() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("a b.png");
        std::fs::write(&source, tiny_png()).unwrap();
        let first = attach_file(tmp.path(), &source).unwrap();
        let second = attach_file(tmp.path(), &source).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.media_type, "image/png");
        assert!(first
            .path
            .starts_with(&*images_dir(tmp.path()).to_string_lossy()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&first.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(std::fs::read(&first.path).unwrap(), tiny_png());
    }

    #[test]
    fn a_blind_model_gets_a_note_in_place_of_each_picture() {
        let picture = ImageAttachment {
            path: "/tmp/none.png".to_owned(),
            media_type: "image/png".to_owned(),
        };
        let mut message = hermes_core::Message::user("look [Image #1] and [Image #2]");
        message.images = vec![picture.clone(), picture];
        let messages = [message];
        let seen = visible_to(&messages, "o3-mini");
        let content = seen[0].content.clone().unwrap_or_default();
        assert!(seen[0].images.is_empty());
        assert_eq!(
            content.matches(BLIND_MODEL_IMAGE_TEXT).count(),
            2,
            "{content}"
        );
        assert!(content.starts_with("look [Image #1]"), "{content}");
        let sighted = visible_to(&messages, "gpt-6-luna");
        assert!(sighted[0]
            .content
            .as_deref()
            .is_some_and(|text| !text.contains(BLIND_MODEL_IMAGE_TEXT)));
    }

    #[test]
    fn newer_gpt_and_claude_models_see_pictures() {
        for name in [
            "claude-opus-5-6",
            "claude-sonnet-5-5",
            "gpt-6.2-sol",
            "gpt-6-luna",
            "openai-codex:gpt-6.2-sol",
            "openai-codex:gpt-6-luna",
            "anthropic:claude-opus-5-6",
            "gpt-5.1-codex",
            "gpt-4o-2024-08-06",
            "gpt-4.1",
            "gpt-12",
        ] {
            assert!(model_sees_images(name), "{name} must see pictures");
        }
        for name in [
            "o3-mini",
            "gpt-3.5-turbo",
            "gpt-4",
            "some-unknown-model",
            "gpt-",
        ] {
            assert!(!model_sees_images(name), "{name} must stay blind");
        }
    }

    #[test]
    fn a_missing_copy_loads_as_none() {
        let gone = ImageAttachment {
            path: "/nonexistent/none.png".into(),
            media_type: "image/png".into(),
        };
        assert!(load_base64(&gone).is_none());
    }

    fn stored_in(home: &Path) -> ImageAttachment {
        store_bytes(home, tiny_png()).unwrap()
    }

    #[test]
    fn load_accepts_a_stored_copy_of_the_home() {
        let home = tempfile::tempdir().unwrap();
        let copy = stored_in(home.path());
        let (media_type, data) = load_base64_in(home.path(), &copy).unwrap();
        assert_eq!(media_type, "image/png");
        assert_eq!(
            data,
            base64::engine::general_purpose::STANDARD.encode(tiny_png())
        );
    }

    #[test]
    fn load_refuses_a_path_outside_the_image_folder() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        stored_in(home.path());
        let elsewhere = other.path().join("secret.png");
        std::fs::write(&elsewhere, tiny_png()).unwrap();
        let outside = ImageAttachment {
            path: elsewhere.to_string_lossy().into_owned(),
            media_type: "image/png".into(),
        };
        assert!(load_base64_in(home.path(), &outside).is_none());
        // A picture stored under another home is not a copy of this home.
        let foreign = stored_in(other.path());
        assert!(load_base64_in(home.path(), &foreign).is_none());
    }

    #[test]
    fn load_refuses_a_wrong_name_a_wrong_hash_and_a_link() {
        let home = tempfile::tempdir().unwrap();
        let copy = stored_in(home.path());
        let dir = images_dir(home.path());
        let attach = |path: &Path| ImageAttachment {
            path: path.to_string_lossy().into_owned(),
            media_type: "image/png".into(),
        };
        let plain = dir.join("photo.png");
        std::fs::write(&plain, tiny_png()).unwrap();
        assert!(load_base64_in(home.path(), &attach(&plain)).is_none());
        let wrong_hash = dir.join(format!("{}.png", "a".repeat(64)));
        std::fs::write(&wrong_hash, tiny_png()).unwrap();
        assert!(load_base64_in(home.path(), &attach(&wrong_hash)).is_none());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("x.png");
            std::fs::write(&target, tiny_png()).unwrap();
            let link = dir.join(format!("{}.png", "b".repeat(64)));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(load_base64_in(home.path(), &attach(&link)).is_none());
        }
        assert!(load_base64_in(home.path(), &copy).is_some());
    }

    #[test]
    fn load_refuses_a_copy_whose_bytes_changed() {
        let home = tempfile::tempdir().unwrap();
        let other = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            3,
            3,
            image::Rgb([1, 2, 3]),
        ));
        let mut out = Cursor::new(Vec::new());
        other.write_to(&mut out, image::ImageFormat::Png).unwrap();
        let name = format!("{}.png", "c".repeat(64));
        let dir = images_dir(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(&name), out.into_inner()).unwrap();
        let forged = ImageAttachment {
            path: dir.join(name).to_string_lossy().into_owned(),
            media_type: "image/png".into(),
        };
        assert!(load_base64_in(home.path(), &forged).is_none());
    }

    #[test]
    fn the_base64_cache_stays_within_its_byte_bound() {
        let mut cache = Base64Cache::default();
        for key in ["a", "b", "c"] {
            cache.insert(key, "image/png", std::sync::Arc::new("x".repeat(40)), 100);
        }
        assert!(cache.total <= 100, "{}", cache.total);
        assert!(cache.get("a").is_none(), "the oldest entry goes first");
        assert!(cache.get("c").is_some());
        cache.insert(
            "big",
            "image/png",
            std::sync::Arc::new("y".repeat(101)),
            100,
        );
        assert!(cache.get("big").is_none());
    }

    #[test]
    fn a_second_load_comes_from_the_cache() {
        let home = tempfile::tempdir().unwrap();
        let copy = stored_in(home.path());
        let first = load_base64_in(home.path(), &copy).unwrap();
        let hash = stored_name_hash(Path::new(&copy.path).file_name().unwrap().to_str().unwrap())
            .unwrap()
            .to_owned();
        assert!(base64_cache().lock().unwrap().get(&hash).is_some());
        assert_eq!(load_base64_in(home.path(), &copy).unwrap(), first);
    }

    #[test]
    fn a_picture_with_a_side_above_the_limit_is_refused() {
        let wide = image::DynamicImage::ImageRgb8(image::RgbImage::new(MAX_SIDE + 1, 1));
        let mut out = Cursor::new(Vec::new());
        wide.write_to(&mut out, image::ImageFormat::Png).unwrap();
        let err = prepare_bytes(out.into_inner()).unwrap_err();
        assert!(err.contains("20000 px"), "{err}");
    }
}
