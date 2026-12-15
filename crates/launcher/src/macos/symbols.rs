//! Native SF Symbol rasterizer and bounded cache.
//!
//! Symbols are tinted with the active theme's `symbol` colour and returned as
//! straight-alpha BGRA ready for GPUI's `RenderImage`. The cache is keyed by
//! `(name, pixel size, rgb)` and cleared whenever the backing scale or theme
//! changes so stale colour/size variants cannot accumulate.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// Straight-alpha BGRA pixels for one rasterized symbol.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SymbolPixels {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

const MAX_SYMBOL_CACHE: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct CacheKey {
    name: String,
    size: u32,
    rgb: [u8; 3],
}

static CACHE: LazyLock<Mutex<HashMap<CacheKey, SymbolPixels>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Rasterize a symbol at `pixel_size` in `rgb`. Results are cached by
/// `(name, size, rgb)`; a failed lookup returns `None` so the frontend can
/// fall back to its text glyph.
pub(crate) fn symbol_pixels(name: &str, pixel_size: u32, rgb: [u8; 3]) -> Option<SymbolPixels> {
    if name.is_empty() || pixel_size == 0 || pixel_size > 256 {
        return None;
    }
    let key = CacheKey {
        name: name.to_owned(),
        size: pixel_size,
        rgb,
    };
    if let Some(cached) = lock_cache().get(&key) {
        return Some(cached.clone());
    }
    // Unit tests run without a running AppKit event loop; rasterizing a
    // system symbol there can block on first-use SF Symbols initialization
    // for tens of seconds. The frontend already falls back to its text glyph,
    // so tests exercise that path while the real app warms the symbol cache.
    #[cfg(test)]
    let pixels: Option<SymbolPixels> = {
        let _ = (name, pixel_size, rgb);
        None
    };
    #[cfg(not(test))]
    let pixels = native::rasterize(name, pixel_size, rgb);
    let pixels = pixels?;
    let mut cache = lock_cache();
    if cache.len() >= MAX_SYMBOL_CACHE {
        // Clear rather than evict one entry: symbols are cheap to re-rasterize
        // and theme/scale changes clear the whole cache anyway.
        cache.clear();
    }
    cache.insert(key, pixels.clone());
    Some(pixels)
}

/// Drop every cached symbol. Call on backing-scale or theme changes.
pub(crate) fn clear_cache() {
    lock_cache().clear();
}

fn lock_cache() -> std::sync::MutexGuard<'static, HashMap<CacheKey, SymbolPixels>> {
    CACHE.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(all(target_os = "macos", not(test)))]
mod native {
    use super::SymbolPixels;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Size,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGImageGetWidth(image: *const c_void) -> usize;
        fn CGImageGetHeight(image: *const c_void) -> usize;
        fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
        fn CGColorSpaceRelease(space: *const c_void);
        fn CGBitmapContextCreate(
            data: *mut u8,
            width: usize,
            height: usize,
            bits: usize,
            row_bytes: usize,
            space: *const c_void,
            info: u32,
        ) -> *const c_void;
        #[allow(clashing_extern_declarations)]
        fn CGContextDrawImage(context: *const c_void, rect: Rect, image: *const c_void);
        fn CGContextRelease(context: *const c_void);
    }

    pub(super) fn rasterize(name: &str, pixel_size: u32, rgb: [u8; 3]) -> Option<SymbolPixels> {
        objc2::rc::autoreleasepool(|_| {
            objc2::exception::catch(|| rasterize_inner(name, pixel_size, rgb))
                .ok()
                .flatten()
        })
    }

    fn rasterize_inner(name: &str, pixel_size: u32, rgb: [u8; 3]) -> Option<SymbolPixels> {
        use objc2_app_kit::NSImage;
        use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

        let side = pixel_size as usize;
        let cg_image = {
            let symbol_name = NSString::from_str(name);
            let image =
                NSImage::imageWithSystemSymbolName_accessibilityDescription(&symbol_name, None)?;
            image.setSize(NSSize::new(side as f64, side as f64));
            let mut proposed =
                NSRect::new(NSPoint::new(0., 0.), NSSize::new(side as f64, side as f64));
            // SAFETY: proposed is valid and context/hints are nil.
            unsafe { image.CGImageForProposedRect_context_hints(&mut proposed, None, None) }
        }?;
        let image_ptr = std::ptr::from_ref(&*cg_image).cast::<c_void>();

        let source_width = unsafe { CGImageGetWidth(image_ptr) };
        let source_height = unsafe { CGImageGetHeight(image_ptr) };
        if source_width == 0 || source_height == 0 {
            return None;
        }
        let scale = (side as f64 / source_width as f64).min(side as f64 / source_height as f64);
        let width = ((source_width as f64 * scale).round() as usize).clamp(1, side);
        let height = ((source_height as f64 * scale).round() as usize).clamp(1, side);

        let mut bgra = vec![0u8; side * side * 4];
        let space = unsafe { CGColorSpaceCreateDeviceRGB() };
        if space.is_null() {
            return None;
        }
        let context = unsafe {
            CGBitmapContextCreate(bgra.as_mut_ptr(), side, side, 8, side * 4, space, 0x2002)
        };
        unsafe { CGColorSpaceRelease(space) };
        if context.is_null() {
            return None;
        }
        let rect = Rect {
            origin: Point {
                x: ((side - width) / 2) as f64,
                y: ((side - height) / 2) as f64,
            },
            size: Size {
                width: width as f64,
                height: height as f64,
            },
        };
        unsafe {
            CGContextDrawImage(context, rect, image_ptr);
            CGContextRelease(context);
        }
        // The drawn symbol is an alpha mask; replace its colour with the
        // requested tint while preserving straight alpha. The bitmap context
        // is premultiplied, so recover alpha from the green channel relative
        // to the original luminance and then write straight BGRA.
        for pixel in bgra.chunks_exact_mut(4) {
            let premult_alpha = pixel[3];
            if premult_alpha == 0 {
                pixel.fill(0);
                continue;
            }
            let alpha = premult_alpha;
            if alpha < 255 {
                // Unpremultiply the source channels before discarding hue.
                for channel in &mut pixel[..3] {
                    *channel = ((u16::from(*channel) * 255 + u16::from(alpha) / 2)
                        / u16::from(alpha))
                    .min(255) as u8;
                }
            }
            pixel[0] = rgb[2];
            pixel[1] = rgb[1];
            pixel[2] = rgb[0];
            pixel[3] = alpha;
        }
        Some(SymbolPixels {
            bgra,
            width: pixel_size,
            height: pixel_size,
        })
    }
}

#[cfg(all(not(target_os = "macos"), not(test)))]
mod native {
    use super::SymbolPixels;

    pub(super) fn rasterize(_name: &str, _pixel_size: u32, _rgb: [u8; 3]) -> Option<SymbolPixels> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_requests_without_touching_the_cache() {
        assert!(symbol_pixels("", 18, [0, 0, 0]).is_none());
        assert!(symbol_pixels("folder", 0, [0, 0, 0]).is_none());
        assert!(symbol_pixels("folder", 4096, [0, 0, 0]).is_none());
    }

    #[test]
    fn clear_cache_is_safe_when_empty() {
        clear_cache();
        assert!(lock_cache().is_empty());
    }
}
