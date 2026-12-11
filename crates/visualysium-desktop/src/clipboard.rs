//! Pinned-baseline native clipboard API seam. No paste-layer/undo workflow yet.
use gtk::{gdk, glib, prelude::*};

pub fn png_provider(bytes: Vec<u8>) -> Result<gdk::ContentProvider, String> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.len() > 64 * 1024 * 1024 {
        return Err("expected bounded PNG payload".into());
    }
    Ok(gdk::ContentProvider::for_bytes(
        "image/png",
        &glib::Bytes::from_owned(bytes),
    ))
}
pub fn write_png(clipboard: &gdk::Clipboard, bytes: Vec<u8>) -> Result<(), String> {
    clipboard
        .set_content(Some(&png_provider(bytes)?))
        .map_err(|e| e.to_string())
}
pub async fn read_png(clipboard: &gdk::Clipboard) -> Result<Vec<u8>, String> {
    let (stream, mime) = clipboard
        .read_future(&["image/png"], glib::Priority::DEFAULT)
        .await
        .map_err(|e| e.to_string())?;
    if mime != "image/png" {
        return Err("unexpected clipboard MIME".into());
    }
    let mut bytes = Vec::new();
    loop {
        let block = stream
            .read_bytes_future(8192, glib::Priority::DEFAULT)
            .await
            .map_err(|e| e.to_string())?;
        if block.is_empty() {
            break;
        }
        if bytes.len() + block.len() > 64 * 1024 * 1024 {
            return Err("clipboard PNG budget exceeded".into());
        }
        bytes.extend_from_slice(&block);
    }
    stream
        .close_future(glib::Priority::DEFAULT)
        .await
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}
pub async fn read_texture_fallback(clipboard: &gdk::Clipboard) -> Result<gdk::Texture, String> {
    clipboard
        .read_texture_future()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "no clipboard texture".into())
}
