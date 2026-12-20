//! Validate one encoded raster image without changing the bytes we copy back.
use super::{ClipboardImageFormat, MAX_IMAGE_PIXELS};
use std::io::Cursor;

/// Validates one complete single-image encoding and returns its source dimensions.
pub(super) fn validate(format: ClipboardImageFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    match format {
        ClipboardImageFormat::Png => check_png(bytes),
        ClipboardImageFormat::Tiff => check_tiff(bytes),
    }
}

fn dimensions_allowed(width: u32, height: u32) -> bool {
    let pixels = u64::from(width) * u64::from(height);
    (1..=MAX_IMAGE_PIXELS).contains(&pixels)
}

fn check_png(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    // Preserve metadata bytes but don't decompress metadata we don't use.
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let header = decoder.read_header_info().ok()?;
    let (width, height) = (header.width, header.height);
    if !dimensions_allowed(width, height) {
        return None;
    }
    let mut reader = decoder.read_info().ok()?;
    if reader.info().animation_control.is_some() {
        return None;
    }
    // Decode one row at a time into a reusable buffer, then read through IEND.
    // Some native image readers accept a partial bitmap and silently fill in
    // missing pixels.
    let mut row = vec![0u8; reader.output_line_size(width)?];
    while reader.read_row(&mut row).ok()?.is_some() {}
    reader.finish().ok()?;
    Some((width, height))
}

fn check_tiff(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut decoder = tiff::decoder::Decoder::new(Cursor::new(bytes)).ok()?;
    let (width, height) = decoder.dimensions().ok()?;
    if !dimensions_allowed(width, height) || decoder.more_images() {
        return None;
    }
    // Also bound temporary allocations for unusually wide/many-channel data.
    let mut limits = tiff::decoder::Limits::default();
    limits.decoding_buffer_size = 192 * 1024 * 1024;
    decoder = decoder.with_limits(limits);
    decoder.read_image().ok().map(|_| ())?;
    Some((width, height))
}
