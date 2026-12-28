use crate::types::{Attachment, AttachmentKind};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use std::path::{Path, PathBuf};
use thiserror::Error;

const MAX_ATTACHMENT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum AttachmentError {
    #[error("attachment path is empty")]
    EmptyPath,
    #[error("could not resolve attachment {path}: {source}")]
    Resolve {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("attachment {path} is larger than {} bytes", MAX_ATTACHMENT_BYTES)]
    TooLarge { path: PathBuf },
    #[error("could not read attachment {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("clipboard is unavailable: {0}")]
    Clipboard(#[from] arboard::Error),
    #[error("clipboard image could not be encoded: {0}")]
    Image(#[from] image::ImageError),
    #[error("clipboard image has invalid dimensions")]
    InvalidClipboardImage,
    #[error("clipboard is empty or contains unsupported content")]
    EmptyClipboard,
}

/// Load a user-selected photo or document. Images are base64 encoded; UTF-8
/// documents retain their text so providers can inspect them directly.
pub fn load(path: &str, workspace: Option<&Path>) -> Result<Attachment, AttachmentError> {
    if path.trim().is_empty() {
        return Err(AttachmentError::EmptyPath);
    }
    let expanded = expand_home(path.trim());
    let joined = if expanded.is_absolute() {
        expanded
    } else if let Some(workspace) = workspace {
        workspace.join(expanded)
    } else {
        std::env::current_dir()
            .map_err(|source| AttachmentError::Resolve {
                path: expanded.clone(),
                source,
            })?
            .join(expanded)
    };
    let resolved = joined
        .canonicalize()
        .map_err(|source| AttachmentError::Resolve {
            path: joined.clone(),
            source,
        })?;
    let metadata = std::fs::metadata(&resolved).map_err(|source| AttachmentError::Read {
        path: resolved.clone(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(AttachmentError::Read {
            path: resolved.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "attachment is not a regular file",
            ),
        });
    }
    if metadata.len() > MAX_ATTACHMENT_BYTES as u64 {
        return Err(AttachmentError::TooLarge { path: resolved });
    }
    let bytes = std::fs::read(&resolved).map_err(|source| AttachmentError::Read {
        path: resolved.clone(),
        source,
    })?;
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(AttachmentError::TooLarge { path: resolved });
    }
    let name = resolved
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "attachment".into());
    let extension = resolved
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let (kind, media_type) = media_type(&extension);
    let (text, data) = if kind == AttachmentKind::Image {
        (None, Some(BASE64.encode(bytes)))
    } else {
        match String::from_utf8(bytes) {
            Ok(text) => (Some(text), None),
            Err(error) => (None, Some(BASE64.encode(error.into_bytes()))),
        }
    };
    Ok(Attachment {
        path: resolved,
        name,
        kind,
        media_type,
        text,
        data,
    })
}

/// Read the system clipboard and turn its image, text, or file path into an attachment.
/// Images are converted to PNG; text is retained as a plain-text document unless
/// the clipboard contains a path to an existing file.
pub fn load_clipboard(workspace: Option<&Path>) -> Result<Attachment, AttachmentError> {
    let mut clipboard = arboard::Clipboard::new()?;
    match clipboard.get_image() {
        Ok(image) => clipboard_image(image),
        Err(_) => match clipboard.get_text() {
            Ok(text) => clipboard_document(text, workspace),
            Err(error) => {
                if matches!(error, arboard::Error::ContentNotAvailable) {
                    Err(AttachmentError::EmptyClipboard)
                } else {
                    Err(AttachmentError::Clipboard(error))
                }
            }
        },
    }
}

fn clipboard_document(
    text: String,
    workspace: Option<&Path>,
) -> Result<Attachment, AttachmentError> {
    if text.trim().is_empty() {
        return Err(AttachmentError::EmptyClipboard);
    }
    match load(&text, workspace) {
        Ok(attachment) => Ok(attachment),
        Err(AttachmentError::Resolve { .. }) => clipboard_text(text),
        Err(error) => Err(error),
    }
}

fn clipboard_text(text: String) -> Result<Attachment, AttachmentError> {
    if text.trim().is_empty() {
        return Err(AttachmentError::EmptyClipboard);
    }
    if text.len() > MAX_ATTACHMENT_BYTES {
        return Err(AttachmentError::TooLarge {
            path: PathBuf::from("clipboard"),
        });
    }
    Ok(Attachment {
        path: PathBuf::from("clipboard"),
        name: "clipboard.txt".into(),
        kind: AttachmentKind::Document,
        media_type: "text/plain".into(),
        text: Some(text),
        data: None,
    })
}

fn clipboard_image(image_data: arboard::ImageData<'_>) -> Result<Attachment, AttachmentError> {
    let width =
        u32::try_from(image_data.width).map_err(|_| AttachmentError::InvalidClipboardImage)?;
    let height =
        u32::try_from(image_data.height).map_err(|_| AttachmentError::InvalidClipboardImage)?;
    let raw = image_data.bytes.into_owned();
    if raw.len() > MAX_ATTACHMENT_BYTES {
        return Err(AttachmentError::TooLarge {
            path: PathBuf::from("clipboard"),
        });
    }
    let buffer = image::RgbaImage::from_raw(width, height, raw)
        .ok_or(AttachmentError::InvalidClipboardImage)?;
    let mut bytes = Vec::new();
    buffer.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )?;
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(AttachmentError::TooLarge {
            path: PathBuf::from("clipboard"),
        });
    }
    Ok(Attachment {
        path: PathBuf::from("clipboard"),
        name: "clipboard.png".into(),
        kind: AttachmentKind::Image,
        media_type: "image/png".into(),
        text: None,
        data: Some(BASE64.encode(bytes)),
    })
}

fn expand_home(path: &str) -> PathBuf {
    let Some(rest) = path.strip_prefix("~/") else {
        return PathBuf::from(path);
    };
    dirs::home_dir()
        .map(|home| home.join(rest))
        .unwrap_or_else(|| PathBuf::from(path))
}

fn media_type(extension: &str) -> (AttachmentKind, String) {
    let image = match extension {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "tif" | "tiff" => Some("image/tiff"),
        _ => None,
    };
    if let Some(media_type) = image {
        return (AttachmentKind::Image, media_type.into());
    }
    let document = match extension {
        "pdf" => "application/pdf",
        "json" => "application/json",
        "yaml" | "yml" => "application/yaml",
        "csv" => "text/csv",
        "html" => "text/html",
        "xml" => "application/xml",
        "md" | "markdown" => "text/markdown",
        "txt" | "text" => "text/plain",
        _ => "application/octet-stream",
    };
    (AttachmentKind::Document, document.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_text_and_images_are_provider_ready() {
        let text = clipboard_text("copied text".into()).unwrap();
        assert_eq!(text.kind, AttachmentKind::Document);
        assert_eq!(text.text.as_deref(), Some("copied text"));
        assert!(matches!(
            clipboard_text(String::new()),
            Err(AttachmentError::EmptyClipboard)
        ));

        let image = arboard::ImageData {
            width: 1,
            height: 1,
            bytes: std::borrow::Cow::Owned(vec![255, 0, 0, 255]),
        };
        let attachment = clipboard_image(image).unwrap();
        assert_eq!(attachment.kind, AttachmentKind::Image);
        assert_eq!(attachment.media_type, "image/png");
        let encoded = BASE64.decode(attachment.data.unwrap()).unwrap();
        let decoded = image::load_from_memory(&encoded).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1, 1));
    }

    #[test]
    fn loads_text_documents_and_images() {
        let temp = tempfile::tempdir().unwrap();
        let document = temp.path().join("notes.txt");
        std::fs::write(&document, "remember this").unwrap();
        let attachment = load(document.to_str().unwrap(), None).unwrap();
        assert_eq!(attachment.kind, AttachmentKind::Document);
        assert_eq!(attachment.text.as_deref(), Some("remember this"));
        let from_clipboard =
            clipboard_document(document.to_string_lossy().into_owned(), None).unwrap();
        assert_eq!(from_clipboard.path, document.canonicalize().unwrap());

        let image = temp.path().join("pixel.png");
        std::fs::write(&image, [137, 80, 78, 71]).unwrap();
        let attachment = load(image.to_str().unwrap(), None).unwrap();
        assert_eq!(attachment.kind, AttachmentKind::Image);
        assert_eq!(attachment.media_type, "image/png");
        assert!(attachment.data.is_some());
    }
}
