//! Native OS clipboard inspection for composer paste (`Cmd+V` / `Ctrl+V`).
//!
//! GPUI's built-in macOS `read_from_clipboard()` checks `public.utf8-plain-text`
//! before image types and never reads `public.file-url`, which causes Finder
//! `Cmd+C` copies of images or files to paste bare filenames (e.g. `foo.png`)
//! instead of attaching the actual file/image. This module inspects the native
//! clipboard first for copied file URLs and explicit image payloads, and falls
//! back to GPUI's `ClipboardItem` (keeping headless unit tests working verbatim).

use gpui::{App, ClipboardEntry, Image, ImageFormat};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub(crate) enum ClipboardMaterial {
    Files(Vec<PathBuf>),
    Images(Vec<Image>),
}

pub(crate) fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            ["png", "jpg", "jpeg", "webp"]
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

/// Splits a list of filesystem paths into `(image_files, non_image_references)`.
pub(crate) fn split_mixed_paths(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut images = Vec::new();
    let mut refs = Vec::new();
    for path in paths {
        if is_supported_image_path(path) && !path.is_dir() {
            images.push(path.clone());
        } else {
            refs.push(path.clone());
        }
    }
    (images, refs)
}

/// Reads copied files or images from the OS clipboard, falling back to GPUI's
/// in-memory test clipboard when running under headless tests.
pub(crate) fn read_os_clipboard_materials(cx: &App) -> Option<ClipboardMaterial> {
    #[cfg(all(target_os = "macos", not(test)))]
    if let Some(material) = read_macos_pasteboard() {
        return Some(material);
    }

    #[cfg(all(target_os = "windows", not(test)))]
    if let Some(material) = read_windows_clipboard_files() {
        return Some(material);
    }

    // Fallback to GPUI's clipboard item (used both by headless unit tests via
    // `TestAppContext::write_to_clipboard` and by platforms without custom FFI).
    if let Some(item) = cx.read_from_clipboard() {
        use matou_native_runtime::protocol::DesktopImage;
        let mut images = Vec::new();
        for entry in item.entries() {
            let ClipboardEntry::Image(img) = entry else {
                continue;
            };
            if images.len() == DesktopImage::MAX_COUNT
                || img.bytes.len() > DesktopImage::MAX_SOURCE_BYTES
            {
                return Some(ClipboardMaterial::Images(Vec::new()));
            }
            images.push(img.clone());
        }
        if !images.is_empty() {
            return Some(ClipboardMaterial::Images(images));
        }
    }

    None
}

#[cfg(all(target_os = "macos", not(test)))]
fn read_macos_pasteboard() -> Option<ClipboardMaterial> {
    use cocoa::{
        appkit::NSPasteboard,
        base::{id, nil},
        foundation::{NSArray, NSAutoreleasePool, NSData, NSDictionary, NSString, NSUInteger},
    };
    use objc::{class, msg_send, sel, sel_impl};
    use std::ffi::CStr;

    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        let result = (|| -> Option<ClipboardMaterial> {
            let pasteboard: id = NSPasteboard::generalPasteboard(nil);
            if pasteboard == nil {
                return None;
            }

            // 1. Check copied Finder files / folders (`NSURL` file URLs).
            // Checking file URLs before image types guarantees Finder copies of
            // `.md` / `.pdf` / `.png` files always resolve to the real file path
            // instead of macOS's document-icon TIFF preview or bare filename text.
            let nsurl_class: id = class!(NSURL) as *const _ as id;
            let classes: id = NSArray::arrayWithObject(nil, nsurl_class);
            let key: id = NSString::alloc(nil)
                .init_str("NSPasteboardURLReadingFileURLsOnlyKey");
            let _: id = msg_send![key, autorelease];
            let yes: id = msg_send![class!(NSNumber), numberWithBool: true];
            let options: id = NSDictionary::dictionaryWithObject_forKey_(nil, yes, key);
            let objects: id =
                msg_send![pasteboard, readObjectsForClasses: classes options: options];
            if objects != nil {
                let count: NSUInteger = msg_send![objects, count];
                if count > 0 {
                    let mut paths = Vec::with_capacity(count as usize);
                    for i in 0..count {
                        let url: id = msg_send![objects, objectAtIndex: i];
                        if url == nil {
                            continue;
                        }
                        let is_file: bool = msg_send![url, isFileURL];
                        if !is_file {
                            continue;
                        }
                        let path_ns: id = msg_send![url, path];
                        if path_ns == nil {
                            continue;
                        }
                        let c_ptr: *const std::os::raw::c_char = msg_send![path_ns, UTF8String];
                        if c_ptr.is_null() {
                            continue;
                        }
                        if let Ok(path_str) = CStr::from_ptr(c_ptr).to_str() {
                            let pb = PathBuf::from(path_str);
                            if pb.exists() {
                                paths.push(pb);
                            }
                        }
                    }
                    if !paths.is_empty() {
                        return Some(ClipboardMaterial::Files(paths));
                    }
                }
            }

            // 2. Check explicit image payloads (screenshots, Preview, browser "Copy Image").
            let types: id = pasteboard.types();
            if types == nil {
                return None;
            }
            for (uti, format) in [
                ("public.png", Some(ImageFormat::Png)),
                ("public.jpeg", Some(ImageFormat::Jpeg)),
                ("org.webmproject.webp", Some(ImageFormat::Webp)),
                ("public.tiff", None),
            ] {
                let uti_ns = NSString::alloc(nil).init_str(uti);
                let _: id = msg_send![uti_ns, autorelease];
                let has_type: bool = msg_send![types, containsObject: uti_ns];
                if !has_type {
                    continue;
                }
                let data: id = pasteboard.dataForType(uti_ns);
                if data == nil {
                    continue;
                }
                let len = data.length() as usize;
                let ptr = data.bytes() as *const u8;
                if ptr.is_null() || len == 0 {
                    continue;
                }
                if len > matou_native_runtime::protocol::DesktopImage::MAX_SOURCE_BYTES {
                    return Some(ClipboardMaterial::Images(Vec::new()));
                }
                if let Some(fmt) = format {
                    let raw = std::slice::from_raw_parts(ptr, len);
                    return Some(ClipboardMaterial::Images(vec![Image::from_bytes(
                        fmt,
                        raw.to_vec(),
                    )]));
                }
                // Convert TIFF (macOS Preview / Safari) into PNG via AppKit's
                // NSBitmapImageRep (NSBitmapImageFileTypePNG = 4).
                let rep: id = msg_send![class!(NSBitmapImageRep), imageRepWithData: data];
                if rep != nil {
                    let empty_props: id = msg_send![class!(NSDictionary), dictionary];
                    let png_data: id = msg_send![
                        rep,
                        representationUsingType: 4u64
                        properties: empty_props
                    ];
                    if png_data != nil {
                        let png_len = png_data.length() as usize;
                        let png_ptr = png_data.bytes() as *const u8;
                        if !png_ptr.is_null() && png_len > 0 {
                            let png_bytes = std::slice::from_raw_parts(png_ptr, png_len).to_vec();
                            return Some(ClipboardMaterial::Images(vec![Image::from_bytes(
                                ImageFormat::Png,
                                png_bytes,
                            )]));
                        }
                    }
                }
            }
            None
        })();
        let _: () = msg_send![pool, drain];
        result
    }
}

#[cfg(all(target_os = "windows", not(test)))]
fn read_windows_clipboard_files() -> Option<ClipboardMaterial> {
    use std::ffi::c_void;

    const CF_HDROP: u32 = 15;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn DragQueryFileW(hdrop: *mut c_void, ifile: u32, lpsz_file: *mut u16, cch: u32) -> u32;
    }

    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) == 0 {
            return None;
        }
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut paths = Vec::new();
        let handle = GetClipboardData(CF_HDROP);
        if !handle.is_null() {
            let hdrop = GlobalLock(handle);
            if !hdrop.is_null() {
                let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
                for index in 0..count {
                    let len = DragQueryFileW(hdrop, index, std::ptr::null_mut(), 0) as usize;
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; len + 1];
                    let written =
                        DragQueryFileW(hdrop, index, buf.as_mut_ptr(), buf.len() as u32) as usize;
                    if written > 0 {
                        let s = String::from_utf16_lossy(&buf[..written]);
                        let pb = PathBuf::from(s);
                        if pb.exists() {
                            paths.push(pb);
                        }
                    }
                }
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        (!paths.is_empty()).then_some(ClipboardMaterial::Files(paths))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_mixed_images_and_code_files_cleanly() {
        let paths = vec![
            PathBuf::from("/tmp/a.png"),
            PathBuf::from("/tmp/notes.md"),
            PathBuf::from("/tmp/b.WEBP"),
            PathBuf::from("/tmp/main.rs"),
        ];
        let (imgs, refs) = split_mixed_paths(&paths);
        assert_eq!(
            imgs,
            vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.WEBP")]
        );
        assert_eq!(
            refs,
            vec![PathBuf::from("/tmp/notes.md"), PathBuf::from("/tmp/main.rs")]
        );
    }
}
