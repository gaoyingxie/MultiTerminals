use super::{fit_image_size, intrinsic_image_size};
use std::io::Cursor;

fn expected_available(view_w: f32, view_h: f32) -> (f32, f32) {
    let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    // 24px margins left/right/bottom; 64px reserved at top for the 32px close button.
    ((clean(view_w) - 48.0).max(0.0), (clean(view_h) - 64.0 - 24.0).max(0.0))
}

fn assert_fits_ratio(nat: (f32, f32), viewport: (f32, f32)) -> (f32, f32) {
    let avail = expected_available(viewport.0, viewport.1);
    let (w, h) = fit_image_size(nat.0, nat.1, viewport.0, viewport.1);
    assert!(w.is_finite() && h.is_finite(), "non-finite fit: {w}x{h}");
    assert!(w > 0.0 && h > 0.0, "expected positive fit, got {w}x{h}");
    assert!(w <= avail.0 && h <= avail.1, "{w}x{h} exceeds available {}x{}", avail.0, avail.1);
    let ratio_change = ((w / h) / (nat.0 / nat.1) - 1.0).abs();
    assert!(ratio_change < 1e-4, "ratio changed for {nat:?} in {viewport:?}: {w}x{h}");
    (w, h)
}

#[test]
fn wide_1920x1000_fits_full_window_and_narrow_chat_column() {
    // Full window with sidebars: image must exceed narrow-column width while staying in safe box.
    let (fw, fh) = assert_fits_ratio((1920.0, 1000.0), (1600.0, 1000.0));
    assert!((fw - 1552.0).abs() < 1e-3 && (fh - 1552.0 * 1000.0 / 1920.0).abs() < 1e-2, "{fw}x{fh}");

    // Narrow middle chat column between a project/Bot sidebar and Bot Activity panel.
    let (nw, nh) = assert_fits_ratio((1920.0, 1000.0), (520.0, 900.0));
    assert!((nw - 472.0).abs() < 1e-3 && (nh - 472.0 * 1000.0 / 1920.0).abs() < 1e-2, "{nw}x{nh}");
    assert_fits_ratio((1920.0, 1000.0), (320.0, 640.0));
    assert_fits_ratio((3840.0, 1200.0), (340.0, 1000.0));
}

#[test]
fn tall_600x2400_fits_landscape_and_narrow_windows() {
    for viewport in [(1600.0, 900.0), (1920.0, 1080.0), (480.0, 860.0), (800.0, 500.0)] {
        let avail = expected_available(viewport.0, viewport.1);
        let (w, h) = assert_fits_ratio((600.0, 2400.0), viewport);
        assert!((h - avail.1).abs() < 1e-3, "portrait image should fill safe height: {w}x{h} in {avail:?}");
    }
    assert_fits_ratio((600.0, 2400.0), (240.0, 1400.0));
}

#[test]
fn small_images_keep_native_size_without_upscaling() {
    for viewport in [(1920.0, 1080.0), (520.0, 900.0), (248.0, 238.0)] {
        assert_eq!(fit_image_size(200.0, 150.0, viewport.0, viewport.1), (200.0, 150.0));
    }
    // Exactly matching the safe box is left at 1:1.
    assert_eq!(fit_image_size(952.0, 712.0, 1000.0, 800.0), (952.0, 712.0));
}

#[test]
fn tiny_degenerate_and_non_finite_inputs_never_overflow_or_panic() {
    for viewport in [(0.0, 0.0), (-100.0, -20.0), (10.0, 10.0), (48.0, 88.0), (60.0, 90.0), (f32::NAN, 100.0), (f32::INFINITY, f32::NEG_INFINITY)] {
        let (aw, ah) = expected_available(viewport.0, viewport.1);
        for nat in [(1920.0, 1000.0), (600.0, 2400.0), (200.0, 150.0)] {
            let (w, h) = fit_image_size(nat.0, nat.1, viewport.0, viewport.1);
            assert!(w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0);
            assert!(w <= aw && h <= ah);
            if aw == 0.0 || ah == 0.0 { assert_eq!((w, h), (0.0, 0.0)); }
        }
    }
    for nat in [(0.0, 100.0), (100.0, 0.0), (-5.0, 100.0), (f32::NAN, 100.0), (f32::INFINITY, 100.0)] {
        assert_eq!(fit_image_size(nat.0, nat.1, 800.0, 600.0), (0.0, 0.0));
    }
    assert_fits_ratio((f32::MAX, 1.0), (800.0, 600.0));
    assert_fits_ratio((1.0, f32::MAX), (800.0, 600.0));
}

#[test]
fn intrinsic_size_reads_png_headers_and_rejects_invalid_bytes() {
    let rgba = image::RgbaImage::from_pixel(37, 19, image::Rgba([10, 20, 30, 255]));
    let mut encoded = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba).write_to(&mut encoded, image::ImageFormat::Png).unwrap();
    let gpui_image = gpui::Image::from_bytes(gpui::ImageFormat::Png, encoded.into_inner());
    assert_eq!(intrinsic_image_size(&gpui_image), Some((37.0, 19.0)));

    let garbage = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1, 2, 3, 4]);
    assert_eq!(intrinsic_image_size(&garbage), None);
}
