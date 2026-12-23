//! CDP `Page.captureScreenshot` CSS-pixel clip calculation, base64 PNG decoding,
//! and proportional full-page fallback cropping via the `image` crate.

use std::io::Cursor;

use base64::Engine as _;
use image::imageops::FilterType;
use image::{ImageFormat, ImageReader};
use serde_json::{json, Value};

use crate::design_mode::ElementRect;

/// CSS-pixel padding added around the picked element for visual context.
pub const CLIP_PADDING_PX: f64 = 6.0;
/// Maximum single edge (width or height) in output PNG pixels.
pub const MAX_OUTPUT_EDGE_PX: u32 = 2048;
/// Maximum CSS-pixel edge used before scaling down CDP clip requests.
pub const MAX_CLIP_EDGE_PX: f64 = 2048.0;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Validated CSS-pixel clip parameters for CDP `Page.captureScreenshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct CdpClip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

/// Compute a safe, viewport-clamped CSS-pixel clip rect for `Page.captureScreenshot`.
///
/// Returns `None` if the element has zero visible intersection with the viewport
/// or non-finite coordinates, signaling the caller to fall back to a full-page capture.
pub fn compute_cdp_clip(rect: &ElementRect) -> Option<CdpClip> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || !rect.viewport_width.is_finite()
        || !rect.viewport_height.is_finite()
        || rect.viewport_width <= 0.0
        || rect.viewport_height <= 0.0
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return None;
    }

    let left = (rect.x - CLIP_PADDING_PX).clamp(0.0, rect.viewport_width);
    let top = (rect.y - CLIP_PADDING_PX).clamp(0.0, rect.viewport_height);
    let right = (rect.x + rect.width + CLIP_PADDING_PX).clamp(0.0, rect.viewport_width);
    let bottom = (rect.y + rect.height + CLIP_PADDING_PX).clamp(0.0, rect.viewport_height);

    let width = right - left;
    let height = bottom - top;
    if width < 1.0 || height < 1.0 {
        return None;
    }

    let dpr = if rect.dpr.is_finite() {
        rect.dpr.clamp(0.5, 4.0)
    } else {
        1.0
    };
    let longest = width.max(height);
    let max_scale_for_cap = MAX_CLIP_EDGE_PX / longest;
    let scale = dpr.min(2.0).min(max_scale_for_cap).clamp(0.1, 2.0);

    Some(CdpClip {
        x: left,
        y: top,
        width,
        height,
        scale,
    })
}

/// Build the JSON parameters object for CDP `Page.captureScreenshot`.
pub fn build_cdp_capture_params(clip: Option<&CdpClip>) -> String {
    match clip {
        Some(c) => json!({
            "format": "png",
            "fromSurface": true,
            "clip": {
                "x": c.x,
                "y": c.y,
                "width": c.width,
                "height": c.height,
                "scale": c.scale,
            }
        })
        .to_string(),
        None => json!({
            "format": "png",
            "fromSurface": true,
        })
        .to_string(),
    }
}

/// Parse the JSON returned by CDP `Page.captureScreenshot` and decode its base64 PNG payload.
pub fn decode_cdp_screenshot_png(result_json: &str) -> Result<Vec<u8>, String> {
    let value: Value = serde_json::from_str(result_json)
        .map_err(|e| format!("invalid CDP screenshot response JSON: {e}"))?;
    let data = value
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "CDP screenshot response missing base64 data".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("invalid base64 in CDP screenshot: {e}"))?;
    if bytes.len() < PNG_SIGNATURE.len() || bytes[..8] != PNG_SIGNATURE {
        return Err("CDP screenshot payload is not a valid PNG".to_string());
    }
    Ok(bytes)
}

/// Verify a PNG returned directly by clipped CDP capture is decodable and within
/// [`MAX_OUTPUT_EDGE_PX`], downscaling proportionally when oversized.
pub fn validate_and_cap_png(png_bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if png_bytes.len() < PNG_SIGNATURE.len() || png_bytes[..8] != PNG_SIGNATURE {
        return Err("captured bytes are not a valid PNG".to_string());
    }
    let img = decode_png(&png_bytes)?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("captured PNG has zero dimensions".to_string());
    }
    if w <= MAX_OUTPUT_EDGE_PX && h <= MAX_OUTPUT_EDGE_PX {
        return Ok(png_bytes);
    }
    let resized = img.resize(MAX_OUTPUT_EDGE_PX, MAX_OUTPUT_EDGE_PX, FilterType::Triangle);
    encode_png(&resized)
}

/// Fallback: crop a full-page viewport PNG proportionally using CSS viewport ratios.
///
/// Using `(rect / viewport) * image_pixels` makes the crop immune to mixed-monitor
/// DPI scaling mismatches while clamping every edge strictly inside image bounds.
pub fn crop_fullpage_png_proportional(
    full_png: &[u8],
    rect: &ElementRect,
) -> Result<Vec<u8>, String> {
    let img = decode_png(full_png)?;
    let (img_w, img_h) = (img.width(), img.height());
    if img_w == 0 || img_h == 0 {
        return Err("full-page PNG has zero dimensions".to_string());
    }

    let (crop_x, crop_y, crop_w, crop_h) = compute_proportional_pixel_crop(img_w, img_h, rect);
    let cropped = img.crop_imm(crop_x, crop_y, crop_w, crop_h);
    let final_img = if cropped.width() > MAX_OUTPUT_EDGE_PX || cropped.height() > MAX_OUTPUT_EDGE_PX {
        cropped.resize(MAX_OUTPUT_EDGE_PX, MAX_OUTPUT_EDGE_PX, FilterType::Triangle)
    } else {
        cropped
    };
    encode_png(&final_img)
}

/// Pure pixel-box math for proportional full-page cropping. Always yields a valid
/// non-empty `(x, y, w, h)` box inside `(0..img_w, 0..img_h)`.
pub fn compute_proportional_pixel_crop(
    img_w: u32,
    img_h: u32,
    rect: &ElementRect,
) -> (u32, u32, u32, u32) {
    if img_w == 0 || img_h == 0 {
        return (0, 0, 0, 0);
    }
    if !rect.viewport_width.is_finite()
        || !rect.viewport_height.is_finite()
        || rect.viewport_width <= 0.0
        || rect.viewport_height <= 0.0
        || !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
    {
        return (0, 0, img_w, img_h);
    }

    let scale_x = f64::from(img_w) / rect.viewport_width;
    let scale_y = f64::from(img_h) / rect.viewport_height;

    let left_css = (rect.x - CLIP_PADDING_PX).clamp(0.0, rect.viewport_width);
    let top_css = (rect.y - CLIP_PADDING_PX).clamp(0.0, rect.viewport_height);
    let right_css = (rect.x + rect.width.max(0.0) + CLIP_PADDING_PX).clamp(0.0, rect.viewport_width);
    let bottom_css =
        (rect.y + rect.height.max(0.0) + CLIP_PADDING_PX).clamp(0.0, rect.viewport_height);

    let x0 = (left_css * scale_x).floor().clamp(0.0, f64::from(img_w - 1)) as u32;
    let y0 = (top_css * scale_y).floor().clamp(0.0, f64::from(img_h - 1)) as u32;
    let x1 = (right_css * scale_x).ceil().clamp(f64::from(x0 + 1), f64::from(img_w)) as u32;
    let y1 = (bottom_css * scale_y).ceil().clamp(f64::from(y0 + 1), f64::from(img_h)) as u32;

    let w = x1.saturating_sub(x0).max(1).min(img_w - x0);
    let h = y1.saturating_sub(y0).max(1).min(img_h - y0);
    (x0, y0, w, h)
}

fn decode_png(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png)
        .decode()
        .map_err(|e| format!("failed to decode PNG: {e}"))
}

fn encode_png(img: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("failed to encode PNG: {e}"))?;
    Ok(out.into_inner())
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
