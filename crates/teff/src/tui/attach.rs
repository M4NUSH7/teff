//! Images for the prompt: the clipboard, a file path, and the encoding the engine accepts.

use std::fmt;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbaImage};
use teff_core::protocol::ImageInput;

/// The longest edge sent, in pixels.
pub const MAX_EDGE: u32 = 1568;
/// The largest encoded image the engine takes.
pub const MAX_BYTES: usize = 5 * 1024 * 1024;
/// A PNG over this many bytes is sent as JPEG when it has no alpha.
const JPEG_ABOVE: usize = 1024 * 1024;
const JPEG_QUALITY: u8 = 85;
/// Files larger than this are not read.
const MAX_FILE: u64 = 64 * 1024 * 1024;
const EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

/// Reads the clipboard's image; a seam so the shell's tests never touch the real clipboard.
pub type ClipboardFn = fn() -> Result<ImageInput, AttachError>;

/// One image in the prompt, shown as `[image n]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub n: u32,
    pub input: ImageInput,
    /// Encoded size in bytes.
    pub bytes_len: usize,
}

impl Attachment {
    pub fn new(n: u32, input: ImageInput) -> Self {
        let bytes_len = decoded_len(&input.data);
        Attachment { n, input, bytes_len }
    }

    /// The text that stands for the image in the prompt.
    pub fn token(&self) -> String {
        token(self.n)
    }

    /// `image 1 · 640x480 · 12 KB · shot.png`
    pub fn line(&self) -> String {
        format!(
            "image {} \u{b7} {}x{} \u{b7} {} KB \u{b7} {}",
            self.n,
            self.input.width,
            self.input.height,
            self.bytes_len.div_ceil(1024),
            self.input.name.as_deref().unwrap_or("image"),
        )
    }
}

pub fn token(n: u32) -> String {
    format!("[image {n}]")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachError {
    NoImage,
    NotAnImage(String),
    TooLarge { bytes: usize },
    Clipboard(String),
    Io(String),
}

impl fmt::Display for AttachError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AttachError::NoImage => f.write_str("clipboard has no image"),
            AttachError::NotAnImage(what) => {
                write!(f, "{what} is not a png, jpeg, gif or webp image")
            }
            AttachError::TooLarge { bytes } => write!(
                f,
                "image is {:.1} MB after encoding, over the {} MB limit",
                *bytes as f64 / (1024.0 * 1024.0),
                MAX_BYTES / (1024 * 1024)
            ),
            AttachError::Clipboard(why) => write!(f, "clipboard: {why}"),
            AttachError::Io(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for AttachError {}

/// The clipboard's image, normalised.
pub fn from_clipboard() -> Result<ImageInput, AttachError> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|e| AttachError::Clipboard(e.to_string()))?;
    let data = match clipboard.get_image() {
        Ok(data) => data,
        Err(arboard::Error::ContentNotAvailable) => return Err(AttachError::NoImage),
        Err(e) => return Err(AttachError::Clipboard(e.to_string())),
    };
    let (w, h) = (data.width as u32, data.height as u32);
    let rgba = RgbaImage::from_raw(w, h, data.bytes.into_owned())
        .ok_or_else(|| AttachError::Clipboard("the image data is malformed".into()))?;
    normalise(DynamicImage::ImageRgba8(rgba), Some("clipboard".into()))
}

/// An image file, by its content and not its extension, normalised.
pub fn from_path(path: &Path) -> Result<ImageInput, AttachError> {
    let shown = path.display().to_string();
    let io = |e: std::io::Error| AttachError::Io(format!("{shown}: {e}"));
    let meta = std::fs::metadata(path).map_err(io)?;
    if !meta.is_file() {
        return Err(AttachError::NotAnImage(shown));
    }
    if meta.len() > MAX_FILE {
        return Err(AttachError::TooLarge {
            bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
        });
    }
    let bytes = std::fs::read(path).map_err(io)?;
    let format = image::guess_format(&bytes).ok().filter(|f| {
        matches!(
            f,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
        )
    });
    let img = format
        .and_then(|f| image::load_from_memory_with_format(&bytes, f).ok())
        .ok_or(AttachError::NotAnImage(shown))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    normalise(img, name)
}

/// Scales to at most [`MAX_EDGE`] on the long edge and encodes as PNG, or as JPEG when the
/// PNG is large and the image is opaque; refuses what is still over [`MAX_BYTES`].
pub fn normalise(img: DynamicImage, name: Option<String>) -> Result<ImageInput, AttachError> {
    let img = if img.width().max(img.height()) > MAX_EDGE {
        img.resize(MAX_EDGE, MAX_EDGE, FilterType::Lanczos3)
    } else {
        img
    };
    let alpha = img.color().has_alpha() && img.to_rgba8().pixels().any(|p| p.0[3] != 255);
    let img = if alpha {
        img
    } else {
        DynamicImage::ImageRgb8(img.to_rgb8())
    };
    let encode = |format| -> Result<Vec<u8>, AttachError> {
        let mut out = Cursor::new(Vec::new());
        match format {
            ImageFormat::Jpeg => img.write_with_encoder(
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY),
            ),
            _ => img.write_to(&mut out, ImageFormat::Png),
        }
        .map_err(|e| AttachError::Io(format!("cannot encode the image: {e}")))?;
        Ok(out.into_inner())
    };
    let mut bytes = encode(ImageFormat::Png)?;
    let mut mime = "image/png";
    if bytes.len() > JPEG_ABOVE && !alpha {
        bytes = encode(ImageFormat::Jpeg)?;
        mime = "image/jpeg";
    }
    if bytes.len() > MAX_BYTES {
        return Err(AttachError::TooLarge { bytes: bytes.len() });
    }
    Ok(ImageInput {
        mime: mime.into(),
        data: base64(&bytes),
        width: img.width(),
        height: img.height(),
        name,
    })
}

/// The path a pasted or dropped text names: one line, optional quotes or `file://`, `%20`
/// escapes, an image extension, and a file that exists.
pub fn looks_like_image_path(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() || text.contains(['\n', '\r']) {
        return None;
    }
    let quoted = |q: char| text.len() > 1 && text.starts_with(q) && text.ends_with(q);
    let text = if quoted('"') || quoted('\'') {
        &text[1..text.len() - 1]
    } else {
        text
    };
    let path = match text.strip_prefix("file://") {
        Some(uri) => {
            let decoded = percent_decode(uri)?;
            let b = decoded.as_bytes();
            if b.len() > 2 && b[0] == b'/' && b[2] == b':' {
                decoded[1..].to_owned()
            } else {
                decoded
            }
        }
        None if cfg!(windows) => text.to_owned(),
        None => text.replace("\\ ", " "),
    };
    let path = PathBuf::from(path);
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    (EXTENSIONS.contains(&ext.as_str()) && path.is_file()).then_some(path)
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(TABLE[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Bytes a base64 string decodes to.
fn decoded_len(data: &str) -> usize {
    let pad = data.bytes().rev().take_while(|b| *b == b'=').count();
    (data.len() / 4 * 3).saturating_sub(pad)
}
