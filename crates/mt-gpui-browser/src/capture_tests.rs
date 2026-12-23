use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

use super::*;
use crate::design_mode::ElementRect;

fn make_test_png(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(width, height, Rgba(pixel));
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn make_quadrant_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let color = match (x < width / 2, y < height / 2) {
                (true, true) => Rgba([255, 0, 0, 255]),     // top-left: red
                (false, true) => Rgba([0, 255, 0, 255]),    // top-right: green
                (true, false) => Rgba([0, 0, 255, 255]),    // bottom-left: blue
                (false, false) => Rgba([255, 255, 0, 255]), // bottom-right: yellow
            };
            img.put_pixel(x, y, color);
        }
    }
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[test]
fn compute_cdp_clip_adds_padding_and_clamps_to_viewport() {
    let rect = ElementRect {
        x: 2.0,
        y: 3.0,
        width: 100.0,
        height: 40.0,
        dpr: 1.5,
        viewport_width: 1000.0,
        viewport_height: 600.0,
    };
    let clip = compute_cdp_clip(&rect).unwrap();
    assert_eq!(clip.x, 0.0);
    assert_eq!(clip.y, 0.0);
    assert_eq!(clip.width, 108.0);
    assert_eq!(clip.height, 49.0);
    assert_eq!(clip.scale, 1.5);

    let params: Value = serde_json::from_str(&build_cdp_capture_params(Some(&clip))).unwrap();
    assert_eq!(params["format"], "png");
    assert_eq!(params["fromSurface"], true);
    assert_eq!(params["clip"]["width"], 108.0);
}

#[test]
fn compute_cdp_clip_handles_zero_oob_and_oversized_elements() {
    // Zero-size element returns None (forces fallback).
    let zero = ElementRect {
        x: 50.0,
        y: 50.0,
        width: 0.0,
        height: 20.0,
        dpr: 1.0,
        viewport_width: 800.0,
        viewport_height: 600.0,
    };
    assert!(compute_cdp_clip(&zero).is_none());

    // Completely out-of-bounds element returns None.
    let oob = ElementRect {
        x: 2000.0,
        y: 2000.0,
        width: 100.0,
        height: 50.0,
        dpr: 1.0,
        viewport_width: 800.0,
        viewport_height: 600.0,
    };
    assert!(compute_cdp_clip(&oob).is_none());

    // Huge element on HiDPI scales down so clipped output stays <= MAX_CLIP_EDGE_PX.
    let huge = ElementRect {
        x: 0.0,
        y: 0.0,
        width: 3000.0,
        height: 2400.0,
        dpr: 2.0,
        viewport_width: 3000.0,
        viewport_height: 2400.0,
    };
    let clip = compute_cdp_clip(&huge).unwrap();
    assert!(clip.width * clip.scale <= MAX_CLIP_EDGE_PX + 1.0);
    assert!(clip.height * clip.scale <= MAX_CLIP_EDGE_PX + 1.0);
}

#[test]
fn decode_cdp_screenshot_validates_json_base64_and_png_magic() {
    let png = make_test_png(16, 12, [10, 20, 30, 255]);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let ok_json = serde_json::json!({ "data": b64 }).to_string();
    assert_eq!(decode_cdp_screenshot_png(&ok_json).unwrap(), png);

    let not_png_b64 = base64::engine::general_purpose::STANDARD.encode(b"hello world");
    let bad_magic = serde_json::json!({ "data": not_png_b64 }).to_string();
    assert!(decode_cdp_screenshot_png(&bad_magic).is_err());

    assert!(decode_cdp_screenshot_png("{}").is_err());
    assert!(decode_cdp_screenshot_png("not-json").is_err());
}

#[test]
fn proportional_fullpage_crop_handles_hidpi_and_boundary_clamping() {
    // Viewport is 200x100 CSS px, physical full-page screenshot is 400x200 (2x HiDPI).
    let full_png = make_quadrant_png(400, 200);
    let bottom_right = ElementRect {
        x: 120.0,
        y: 60.0,
        width: 60.0,
        height: 30.0,
        dpr: 2.0,
        viewport_width: 200.0,
        viewport_height: 100.0,
    };
    let cropped_bytes = crop_fullpage_png_proportional(&full_png, &bottom_right).unwrap();
    let decoded = ImageReader::with_format(Cursor::new(&cropped_bytes), ImageFormat::Png)
        .decode()
        .unwrap()
        .to_rgba8();
    // Sample center pixel: must be yellow (bottom-right quadrant).
    let center = decoded.get_pixel(decoded.width() / 2, decoded.height() / 2);
    assert_eq!(center.0, [255, 255, 0, 255]);
    // Width = (60 + 12) * 2 = 144, Height = (30 + 12) * 2 = 84.
    assert_eq!(decoded.width(), 144);
    assert_eq!(decoded.height(), 84);

    // Out-of-bounds / negative coordinates must clamp safely without panicking.
    let oob_neg = ElementRect {
        x: -500.0,
        y: -500.0,
        width: 10.0,
        height: 10.0,
        dpr: 2.0,
        viewport_width: 200.0,
        viewport_height: 100.0,
    };
    let clamped = crop_fullpage_png_proportional(&full_png, &oob_neg).unwrap();
    let decoded_clamped = ImageReader::with_format(Cursor::new(&clamped), ImageFormat::Png)
        .decode()
        .unwrap();
    assert!(decoded_clamped.width() >= 1);
    assert!(decoded_clamped.height() >= 1);

    // Corrupt PNG returns Err cleanly.
    assert!(crop_fullpage_png_proportional(b"not a png", &bottom_right).is_err());
}

#[test]
fn validate_and_cap_png_downscales_oversized_images() {
    let huge = make_test_png(2600, 1300, [59, 130, 246, 255]);
    let capped = validate_and_cap_png(huge).unwrap();
    let decoded = ImageReader::with_format(Cursor::new(&capped), ImageFormat::Png)
        .decode()
        .unwrap();
    assert!(decoded.width() <= MAX_OUTPUT_EDGE_PX);
    assert!(decoded.height() <= MAX_OUTPUT_EDGE_PX);
    assert_eq!(decoded.width(), MAX_OUTPUT_EDGE_PX);
}
