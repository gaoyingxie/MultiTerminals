//! Embedded 0.9.9 bot mascot SVGs and upload image cache, re-exported from
//! [`mt_gpui_ui::avatar`].

pub use mt_gpui_ui::avatar::{decode_upload_avatar_image, mascot_image, mascot_svg};
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use gpui::ImageFormat;
    use crate::avatar::BOT_MASCOT_IDS;

    #[test]
    fn all_twenty_mascot_svgs_are_embedded_sanitized_and_rasterize() {
        assert_eq!(BOT_MASCOT_IDS.len(), 20);
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        for id in BOT_MASCOT_IDS {
            let svg = mascot_svg(id).unwrap_or_else(|| panic!("missing SVG for {id}"));
            assert!(svg.starts_with("<svg "), "{id} should start with <svg");
            assert!(
                !svg.contains("var(--"),
                "{id} still contains CSS var() unsupported by usvg"
            );
            let image = mascot_image(id).unwrap_or_else(|| panic!("missing image for {id}"));
            assert_eq!(image.format(), ImageFormat::Svg);
            let rendered = image
                .to_image_data(renderer.clone())
                .unwrap_or_else(|err| panic!("usvg/resvg failed to render {id}: {err}"));
            let size = rendered.size(0);
            assert!(
                i32::from(size.width) >= 128 && i32::from(size.height) >= 128,
                "{id} rendered at unexpected size {size:?}"
            );
        }
        assert!(mascot_svg("UNKNOWN").is_none());
        assert!(mascot_image("UNKNOWN").is_none());
    }

    #[test]
    fn mascot_image_reuses_same_cached_arc() {
        let first = mascot_image("A1").expect("A1 image");
        let second = mascot_image("A1").expect("A1 image cached");
        assert!(Arc::ptr_eq(&first, &second));
    }
}
