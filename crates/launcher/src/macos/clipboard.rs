//! Clipboard history support.
//!
//! [`snapshot_if_changed`] reads plain text or native PNG/TIFF bytes from the
//! general pasteboard. Sensitive markers and file types suppress the entire
//! change. Unmarked secrets can still be captured; this is not a password detector.
//!
//! [`paste_to_application`] writes history text back to the pasteboard and
//! synthesizes Command-V into a chosen application. It requires macOS
//! Accessibility permission, verifies the target is frontmost before sending
//! the keystroke, and never pastes into another application by mistake: if the
//! target cannot be confirmed, it leaves the text on the clipboard and returns
//! an error.
use anyhow::Result;
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod image;

/// Largest text accepted into history or written back for pasting.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Maximum encoded size and decoded pixel count of one clipboard image.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE_PIXELS: u64 = 24_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardImageFormat {
    Png,
    Tiff,
}

impl ClipboardImageFormat {
    pub fn pasteboard_type(self) -> &'static str {
        match self {
            Self::Png => "public.png",
            Self::Tiff => "public.tiff",
        }
    }
}

/// One validated original representation. Never log or serialize this payload.
#[derive(Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    format: ClipboardImageFormat,
    bytes: Arc<[u8]>,
    width: u32,
    height: u32,
}

impl ClipboardImage {
    /// Returns only complete, single-image data matching the advertised type,
    /// within the encoded byte and decoded pixel limits.
    #[cfg(target_os = "macos")]
    pub fn from_bytes(format: ClipboardImageFormat, bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return None;
        }
        let (width, height) = image::validate(format, bytes)?;
        Some(Self {
            format,
            bytes: Arc::from(bytes),
            width,
            height,
        })
    }

    pub fn format(&self) -> ClipboardImageFormat {
        self.format
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Source width in pixels before preview resampling.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Source height in pixels before preview resampling.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Shared original bytes, for zero-copy in-memory decoding.
    pub(crate) fn shared_bytes(&self) -> Arc<[u8]> {
        self.bytes.clone()
    }

    /// Decode a bounded, straight-alpha BGRA preview without re-encoding to PNG.
    /// The long edge is at most `max_edge`; orientation metadata is applied.
    #[cfg(target_os = "macos")]
    pub fn preview_pixels(
        &self,
        max_edge: u32,
        cancellation: &crate::core::CancellationToken,
    ) -> Result<(Vec<u8>, u32, u32)> {
        crate::macos::image_thumbnail::thumbnail_pixels_from_arc(
            self.shared_bytes(),
            Some(self.format.pasteboard_type()),
            max_edge,
            cancellation,
        )
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum ClipboardContent {
    Text(Arc<str>),
    Image(ClipboardImage),
}

/// A baseline or rejected/racing change still carries its change count, but
/// contains no data. An unchanged poll returns no snapshot at all.
pub struct ClipboardSnapshot {
    pub change_count: i64,
    pub content: Option<ClipboardContent>,
}

#[cfg(target_os = "macos")]
pub(super) fn copy_image(image: &ClipboardImage) -> Result<()> {
    native::write_image(&native::general_pasteboard(), image)
}

/// Poll the general pasteboard. `None` as the previous count establishes a
/// startup baseline without reading types or contents.
#[cfg(target_os = "macos")]
pub fn snapshot_if_changed(previous: Option<i64>) -> Result<Option<ClipboardSnapshot>> {
    Ok(objc2::rc::autoreleasepool(|_| {
        native::snapshot_from(&native::general_pasteboard(), previous)
    }))
}
#[cfg(not(target_os = "macos"))]
pub fn snapshot_if_changed(_previous: Option<i64>) -> Result<Option<ClipboardSnapshot>> {
    Ok(None)
}

/// Read plain text from the general pasteboard on an explicit user action.
/// Returns `None` when the pasteboard carries an image, a file URL, or a
/// sensitive/transient marker, matching the history capture rules.
#[cfg(target_os = "macos")]
pub fn read_text() -> Result<Option<String>> {
    Ok(objc2::rc::autoreleasepool(|_| {
        match native::read_content(&native::general_pasteboard()) {
            Some(ClipboardContent::Text(text)) => Some(text.to_string()),
            _ => None,
        }
    }))
}
#[cfg(not(target_os = "macos"))]
pub fn read_text() -> Result<Option<String>> {
    Ok(None)
}

/// Process identifier of the frontmost application, for saving the target
/// before the launcher takes focus.
#[cfg(target_os = "macos")]
pub fn frontmost_application_pid() -> Option<i32> {
    native::frontmost_pid()
}
#[cfg(not(target_os = "macos"))]
pub fn frontmost_application_pid() -> Option<i32> {
    None
}

/// Write `text` to the pasteboard, activate `pid`, then immediately synthesize
/// Command-V. Activation is asynchronous, so the keystroke often cannot be
/// confirmed in the same call; prefer [`prepare_paste`] plus a delayed
/// [`send_paste`] for interactive pasting. This call never pastes into the
/// wrong application: on any uncertainty it copies the text and returns an
/// error.
#[cfg(target_os = "macos")]
pub fn paste_to_application(text: &str, pid: i32) -> Result<()> {
    native::prepare_paste(text, pid)?;
    native::send_paste(pid)
}
#[cfg(not(target_os = "macos"))]
pub fn paste_to_application(_text: &str, _pid: i32) -> Result<()> {
    anyhow::bail!("pasting into another application requires macOS")
}

/// Validate the target, check Accessibility permission, write `text` to the
/// pasteboard, and ask `pid` to activate. Split from [`send_paste`] so the UI
/// can wait for activation without blocking on a sleep.
#[cfg(target_os = "macos")]
pub fn prepare_paste(text: &str, pid: i32) -> Result<()> {
    native::prepare_paste(text, pid)
}
#[cfg(not(target_os = "macos"))]
pub fn prepare_paste(_text: &str, _pid: i32) -> Result<()> {
    anyhow::bail!("pasting into another application requires macOS")
}

/// Synthesize Command-V after confirming `pid` is running and frontmost. Any
/// mismatch returns an error without sending a keystroke, so text is never
/// pasted into the wrong application.
#[cfg(target_os = "macos")]
pub fn send_paste(pid: i32) -> Result<()> {
    native::send_paste(pid)
}
#[cfg(not(target_os = "macos"))]
pub fn send_paste(_pid: i32) -> Result<()> {
    anyhow::bail!("pasting into another application requires macOS")
}

#[cfg(target_os = "macos")]
mod native {
    use super::{
        ClipboardContent, ClipboardImage, ClipboardImageFormat, ClipboardSnapshot, MAX_IMAGE_BYTES,
        MAX_TEXT_BYTES,
    };
    use anyhow::{Context, Result, bail};
    use core::ffi::c_void;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSApplicationActivationOptions, NSPasteboard, NSPasteboardTypeString, NSRunningApplication,
        NSWorkspace,
    };
    use objc2_foundation::{NSData, NSString};

    /// `public.utf8-plain-text`, the value behind `NSPasteboardTypeString`.
    const STRING_TYPE: &str = "public.utf8-plain-text";
    /// `public.file-url`, the pasteboard type Finder uses for copied files.
    const FILE_URL_TYPE: &str = "public.file-url";
    /// Legacy Finder file list type; still rejected for completeness.
    const LEGACY_FILENAMES_TYPE: &str = "NSFilenamesPboardType";
    /// UTF-16 length guard applied before converting to UTF-8, so a huge
    /// pasteboard string is not fully converted just to be discarded.
    const MAX_TEXT_UTF16_UNITS: usize = MAX_TEXT_BYTES;

    /// Non-standard pasteboard markers that mean "do not record this".
    const SENSITIVE_MARKERS: [&str; 5] = [
        "org.nspasteboard.ConcealedType",
        "org.nspasteboard.TransientType",
        "org.nspasteboard.AutoGeneratedType",
        "de.petermaurer.TransientPasteboardType",
        "com.typeit4me.clipping",
    ];

    // ApplicationServices exposes `AXIsProcessTrusted` for the Accessibility
    // permission check.
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> u8;
    }

    // CoreGraphics synthesizes the Command-V keystroke.
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(
            source: *mut c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventPostToPid(pid: i32, event: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    /// `kCGEventFlagMaskCommand`.
    const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;
    /// `kVK_ANSI_V`.
    const K_VK_ANSI_V: u16 = 0x09;

    pub fn general_pasteboard() -> Retained<NSPasteboard> {
        NSPasteboard::generalPasteboard()
    }

    pub fn frontmost_pid() -> Option<i32> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        Some(app.processIdentifier())
    }

    /// Read the pasteboard when its change count differs from `previous`.
    pub fn snapshot_from(
        pasteboard: &NSPasteboard,
        previous: Option<i64>,
    ) -> Option<ClipboardSnapshot> {
        snapshot_with(
            previous,
            || pasteboard.changeCount() as i64,
            || read_content(pasteboard),
        )
    }

    pub(super) fn snapshot_with(
        previous: Option<i64>,
        count: impl Fn() -> i64,
        read: impl FnOnce() -> Option<ClipboardContent>,
    ) -> Option<ClipboardSnapshot> {
        let change_count = count();
        if previous == Some(change_count) {
            return None;
        }
        if previous.is_none() {
            return Some(ClipboardSnapshot {
                change_count,
                content: None,
            });
        }
        let content = read();
        let final_count = count();
        // Another process may replace the pasteboard between checking markers
        // and fetching promised data. Discard that racing snapshot, fail closed.
        Some(ClipboardSnapshot {
            change_count: final_count,
            content: if final_count == change_count {
                content
            } else {
                None
            },
        })
    }

    pub(super) fn read_content(pasteboard: &NSPasteboard) -> Option<ClipboardContent> {
        // Board-level types cover all items, including legacy markers. Do not
        // request any payload until the entire board passes these filters.
        let types = pasteboard.types()?;
        let mut has_plain_text = false;
        for declared in types.iter() {
            let name = declared.to_string();
            if SENSITIVE_MARKERS.contains(&name.as_str())
                || name == FILE_URL_TYPE
                || name == LEGACY_FILENAMES_TYPE
            {
                return None;
            }
            has_plain_text |= name == STRING_TYPE;
        }
        let png = ClipboardImageFormat::Png;
        let tiff = ClipboardImageFormat::Tiff;
        let png_type = NSString::from_str(png.pasteboard_type());
        let tiff_type = NSString::from_str(tiff.pasteboard_type());
        let items = pasteboard.pasteboardItems()?;
        for item in items.iter() {
            // Inspect the actual item's declarations, not a board-wide type
            // conversion or a path/URL masquerading as image content.
            let types = item.types();
            let has_png = types.iter().any(|ty| *ty == *png_type);
            let has_tiff = types.iter().any(|ty| *ty == *tiff_type);
            if !has_png && !has_tiff {
                continue;
            }
            // One row per change: first image item, valid PNG before TIFF.
            // If neither works, don't capture that item's alternate text.
            for (offered, format, ty) in [(has_png, png, &png_type), (has_tiff, tiff, &tiff_type)] {
                if offered
                    && let Some(data) = item.dataForType(ty)
                    && data.len() <= MAX_IMAGE_BYTES
                {
                    // SAFETY: The pasteboard supplies immutable NSData for
                    // this item. We don't mutate it or borrow beyond this call.
                    let bytes = unsafe { data.as_bytes_unchecked() };
                    if let Some(image) = ClipboardImage::from_bytes(format, bytes) {
                        return Some(ClipboardContent::Image(image));
                    }
                }
            }
            return None;
        }
        if !has_plain_text {
            return None;
        }
        let text = pasteboard.stringForType(unsafe { NSPasteboardTypeString })?;
        if text.len() > MAX_TEXT_UTF16_UNITS {
            return None;
        }
        let text = text.to_string();
        if text.len() > MAX_TEXT_BYTES {
            return None;
        }
        Some(ClipboardContent::Text(text.into()))
    }

    pub(super) fn write_image(pasteboard: &NSPasteboard, image: &ClipboardImage) -> Result<()> {
        let data = NSData::with_bytes(image.bytes());
        let ty = NSString::from_str(image.format().pasteboard_type());
        pasteboard.clearContents();
        if !pasteboard.setData_forType(Some(&data), &ty) {
            bail!("could not write image to the macOS pasteboard");
        }
        Ok(())
    }

    pub fn prepare_paste(text: &str, pid: i32) -> Result<()> {
        if text.is_empty() {
            bail!("cannot paste empty clipboard text");
        }
        if text.len() > MAX_TEXT_BYTES {
            bail!("clipboard text exceeds the {MAX_TEXT_BYTES} byte limit");
        }
        // Validate the target before touching the clipboard or prompting for
        // permission, so a bad target can never copy over the user's clipboard.
        let target = target_application(pid)?;
        if !is_process_trusted() {
            bail!(
                "macOS Accessibility permission is required to paste into other applications; \
                 enable maccer in System Settings > Privacy & Security > Accessibility"
            );
        }
        write_text(text)?;
        if !target.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows) {
            bail!("macOS could not bring the target application to the front");
        }
        Ok(())
    }

    pub fn send_paste(pid: i32) -> Result<()> {
        let _ = target_application(pid)?;
        let frontmost = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|app| app.processIdentifier());
        if frontmost != Some(pid) {
            bail!("target application is not frontmost; the paste keystroke was not sent");
        }
        if !is_process_trusted() {
            bail!("macOS Accessibility permission is required to send the paste keystroke");
        }
        post_command_v(pid)
    }

    fn target_application(pid: i32) -> Result<Retained<NSRunningApplication>> {
        let own_pid = std::process::id() as i32;
        if pid <= 0 || pid == own_pid {
            bail!("refusing to paste into the launcher's own process or an invalid pid");
        }
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .context("target application is no longer running")?;
        if app.isTerminated() {
            bail!("target application has already terminated");
        }
        Ok(app)
    }

    fn write_text(text: &str) -> Result<()> {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        if !pasteboard
            .setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
        {
            bail!("could not write text to the macOS pasteboard");
        }
        Ok(())
    }

    fn is_process_trusted() -> bool {
        unsafe { AXIsProcessTrusted() != 0 }
    }

    fn post_command_v(pid: i32) -> Result<()> {
        unsafe {
            let down = CGEventCreateKeyboardEvent(std::ptr::null_mut(), K_VK_ANSI_V, true);
            let up = CGEventCreateKeyboardEvent(std::ptr::null_mut(), K_VK_ANSI_V, false);
            if down.is_null() || up.is_null() {
                if !down.is_null() {
                    CFRelease(down);
                }
                if !up.is_null() {
                    CFRelease(up);
                }
                bail!("could not create the paste keystroke");
            }
            for event in [down, up] {
                CGEventSetFlags(event, K_CG_EVENT_FLAG_MASK_COMMAND);
                // Deliver to the validated process, not whichever app happens
                // to gain focus between the frontmost check and event posting.
                CGEventPostToPid(pid, event);
                CFRelease(event);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    mod macos {
        use super::super::native;
        use super::super::{
            ClipboardContent, ClipboardImage, ClipboardImageFormat, ClipboardSnapshot,
            MAX_IMAGE_BYTES, MAX_TEXT_BYTES, prepare_paste,
        };
        use ClipboardImageFormat::{Png, Tiff};
        use objc2::runtime::ProtocolObject;
        use objc2_app_kit::{
            NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting,
        };
        use objc2_foundation::{NSArray, NSData, NSString};

        const PNG: &[u8] = include_bytes!("../../tests/fixtures/orientation-alpha.png");
        const TIFF: &[u8] = include_bytes!("../../tests/fixtures/rotated.tiff");

        const MARKERS: [&str; 5] = [
            "org.nspasteboard.ConcealedType",
            "org.nspasteboard.TransientType",
            "org.nspasteboard.AutoGeneratedType",
            "de.petermaurer.TransientPasteboardType",
            "com.typeit4me.clipping",
        ];

        fn write_string(pb: &NSPasteboard, text: &str) {
            pb.clearContents();
            assert!(
                pb.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
            );
        }

        fn add_type(pb: &NSPasteboard, ty: &str) {
            assert!(pb.setString_forType(&NSString::from_str("sentinel"), &NSString::from_str(ty)));
        }

        fn read_changed(pb: &NSPasteboard) -> ClipboardSnapshot {
            native::snapshot_from(pb, Some(-1)).expect("changed")
        }

        fn write_items(pb: &NSPasteboard, items: &[&NSPasteboardItem]) {
            let writers: Vec<&ProtocolObject<dyn NSPasteboardWriting>> = items
                .iter()
                .map(|item| ProtocolObject::from_ref(*item))
                .collect();
            pb.clearContents();
            assert!(pb.writeObjects(&NSArray::from_slice(&writers)));
        }

        fn offer(item: &NSPasteboardItem, ty: ClipboardImageFormat, bytes: &[u8]) {
            assert!(item.setData_forType(
                &NSData::with_bytes(bytes),
                &NSString::from_str(ty.pasteboard_type())
            ));
        }

        fn assert_image(
            snapshot: ClipboardSnapshot,
            ty: ClipboardImageFormat,
            bytes: &[u8],
        ) -> ClipboardImage {
            let Some(ClipboardContent::Image(image)) = snapshot.content else {
                panic!("expected an image");
            };
            assert_eq!(image.format(), ty);
            assert!(image.bytes() == bytes, "image bytes changed");
            image
        }

        fn assert_text(snapshot: ClipboardSnapshot, expected: &str) {
            let Some(ClipboardContent::Text(text)) = snapshot.content else {
                panic!("expected text");
            };
            assert_eq!(&*text, expected);
        }

        #[test]
        fn private_pasteboard_accepts_plain_text_and_tracks_change_count() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            write_string(&pb, "hello 🦀 world");
            let baseline =
                native::snapshot_from(&pb, None).expect("first poll establishes baseline");
            assert!(baseline.content.is_none());
            assert!(native::snapshot_from(&pb, Some(baseline.change_count)).is_none());
            write_string(&pb, "second");
            let second =
                native::snapshot_from(&pb, Some(baseline.change_count)).expect("content changed");
            assert_ne!(baseline.change_count, second.change_count);
            assert_text(second, "second");
        }

        #[test]
        fn startup_skips_reads_and_racing_changes_discard_content() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            let count = || pb.changeCount() as i64;
            let baseline = native::snapshot_with(None, count, || panic!("baseline must not read"))
                .unwrap()
                .change_count;
            assert!(
                native::snapshot_with(Some(baseline), count, || panic!("unchanged must not read"))
                    .is_none()
            );
            write_string(&pb, "copied first");
            let raced = native::snapshot_with(Some(baseline), count, || {
                write_string(&pb, "copied during read");
                Some(ClipboardContent::Text("discard me".into()))
            })
            .unwrap();
            assert_eq!(raced.change_count, count());
            assert!(raced.content.is_none());
        }

        #[test]
        fn concealed_markers_are_rejected() {
            for marker in MARKERS {
                let pb = NSPasteboard::pasteboardWithUniqueName();
                write_string(&pb, "hunter2");
                add_type(&pb, marker);
                assert!(
                    read_changed(&pb).content.is_none(),
                    "marker {marker} must hide text"
                );
            }
        }

        #[test]
        fn private_pasteboard_round_trips_original_png_and_tiff_after_text_copy() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            for (format, bytes) in [(Png, PNG), (Tiff, TIFF)] {
                let source = NSPasteboardItem::new();
                offer(&source, format, bytes);
                write_items(&pb, &[&source]);
                let baseline = native::snapshot_from(&pb, None).unwrap();
                assert!(baseline.content.is_none(), "startup does not read images");
                let image = assert_image(read_changed(&pb), format, bytes);
                write_string(&pb, "intervening text");
                assert_text(read_changed(&pb), "intervening text");
                native::write_image(&pb, &image).unwrap();
                let items = pb.pasteboardItems().unwrap();
                assert_eq!(items.len(), 1);
                let item = items.objectAtIndex(0);
                let ty = NSString::from_str(format.pasteboard_type());
                assert_eq!(item.types().to_vec(), vec![ty.clone()]);
                assert!(item.dataForType(&ty).unwrap().to_vec() == bytes);
                assert_image(read_changed(&pb), format, bytes);
            }
        }

        #[test]
        fn mixed_image_types_and_text_prefer_png_then_tiff_without_text_fallback() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            for (png, tiff, expected) in [
                (PNG, TIFF, Some((Png, PNG))),
                (b"bad PNG", TIFF, Some((Tiff, TIFF))),
                (TIFF, PNG, None), // real images with the wrong declared types
            ] {
                let item = NSPasteboardItem::new();
                assert!(
                    item.setString_forType(&NSString::from_str("alternate text"), unsafe {
                        NSPasteboardTypeString
                    })
                );
                offer(&item, Tiff, tiff); // TIFF declared before PNG
                offer(&item, Png, png);
                write_items(&pb, &[&item]);
                let captured = read_changed(&pb);
                if let Some((format, bytes)) = expected {
                    assert_image(captured, format, bytes);
                } else {
                    assert!(captured.content.is_none());
                }
            }
        }

        #[test]
        fn board_wide_markers_reject_images_even_when_declared_on_a_different_item() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            for marker in MARKERS.into_iter().chain(["public.file-url"]) {
                let image = NSPasteboardItem::new();
                offer(&image, Png, PNG);
                let restricted = NSPasteboardItem::new();
                assert!(
                    restricted.setString_forType(
                        &NSString::from_str("file:///tmp/owned-fixture.png"),
                        &NSString::from_str(marker),
                    ),
                    "cannot offer {marker} on private pasteboard"
                );
                write_items(&pb, &[&image, &restricted]);
                assert!(read_changed(&pb).content.is_none(), "must honor {marker}");
            }
        }

        #[test]
        fn corrupt_truncated_or_oversized_image_data_is_rejected() {
            use image::{ImageEncoder, codecs::png::PngEncoder};
            let pb = NSPasteboard::pasteboardWithUniqueName();
            let mut too_many_pixels = Vec::new();
            PngEncoder::new(&mut too_many_pixels)
                .write_image(
                    &vec![0; 6000 * 4001],
                    6000,
                    4001,
                    image::ExtendedColorType::L8,
                )
                .unwrap();
            for (format, bytes) in [
                (Png, &[][..]),
                (Png, &PNG[..PNG.len() - 20]),
                (Tiff, &TIFF[..TIFF.len() - 10]),
                (Png, &vec![0; MAX_IMAGE_BYTES + 1]),
                (Png, &too_many_pixels),
            ] {
                let item = NSPasteboardItem::new();
                offer(&item, format, bytes);
                write_items(&pb, &[&item]);
                assert!(
                    read_changed(&pb).content.is_none(),
                    "must reject invalid {format:?} ({} bytes)",
                    bytes.len()
                );
            }
        }

        #[test]
        fn file_urls_are_rejected_even_with_a_string_representation() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            write_string(&pb, "/Users/someone/secret.txt");
            add_type(&pb, "public.file-url");
            assert!(read_changed(&pb).content.is_none());
        }

        #[test]
        fn oversized_text_is_rejected() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            write_string(&pb, &"a".repeat(MAX_TEXT_BYTES + 1));
            assert!(read_changed(&pb).content.is_none());
        }

        #[test]
        fn exactly_64_kib_of_text_is_accepted() {
            let pb = NSPasteboard::pasteboardWithUniqueName();
            let text = "a".repeat(MAX_TEXT_BYTES);
            write_string(&pb, &text);
            assert_text(read_changed(&pb), &text);
        }

        #[test]
        fn prepare_paste_rejects_own_process_before_touching_the_clipboard() {
            let error = prepare_paste("secret", std::process::id() as i32).unwrap_err();
            assert!(error.to_string().contains("own process"), "{error}");
            let error = prepare_paste("secret", -1).unwrap_err();
            assert!(error.to_string().contains("own process"), "{error}");
        }

        #[test]
        fn prepare_paste_rejects_oversized_and_empty_text() {
            let error = prepare_paste(&"a".repeat(MAX_TEXT_BYTES + 1), 999_999).unwrap_err();
            assert!(error.to_string().contains("limit"), "{error}");
            let error = prepare_paste("", 999_999).unwrap_err();
            assert!(error.to_string().contains("empty"), "{error}");
        }

        /// Exercise the public API without reading or modifying the general
        /// pasteboard's contents or sending any keystrokes.
        #[test]
        fn public_api_establishes_baseline_and_rejects_bad_paste_targets() {
            let snapshot = super::super::snapshot_if_changed(None).unwrap().unwrap();
            assert!(snapshot.content.is_none());
            let _ = super::super::frontmost_application_pid();
            assert!(super::super::prepare_paste("secret", i32::MAX).is_err());
            assert!(super::super::send_paste(i32::MAX).is_err());
            assert!(super::super::prepare_paste("secret", std::process::id() as i32).is_err());
        }

        #[test]
        fn prepare_paste_rejects_a_missing_target_without_writing_the_clipboard() {
            let error = prepare_paste("secret", i32::MAX).unwrap_err();
            assert!(error.to_string().contains("no longer running"), "{error}");
        }
    }
}
