//! Native Steam grid artwork. No browser, account, title matching or Steam writes.
use crate::{images, steam_install::Artwork};
use image::{
    imageops::{self, FilterType},
    ColorType, ImageEncoder, Rgba, RgbaImage,
};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};

const PORTRAIT: (u32, u32) = (600, 900);
const WIDE: (u32, u32) = (1280, 720);
const BUNDLED: &[u8] = include_bytes!("../../assets/icon.png");
const FILE_CAP: usize = 4 * 1024 * 1024;

fn rgba((w, h, pixels): (u32, u32, Vec<u8>)) -> Option<RgbaImage> {
    RgbaImage::from_raw(w, h, pixels)
}

fn render(source: &RgbaImage, (width, height): (u32, u32), branded: bool) -> RgbaImage {
    let mut canvas = RgbaImage::from_fn(width, height, |x, y| {
        let distance = ((x as f32 / width as f32 - 0.5).powi(2)
            + (y as f32 / height as f32 - 0.3).powi(2))
        .sqrt();
        let light = (1.0 - 1.45 * distance).clamp(0.0, 1.0);
        Rgba([
            20 + (6.0 * light) as u8,
            28 + (34.0 * light) as u8,
            36 + (13.0 * light) as u8,
            255,
        ])
    });
    if !branded {
        let mut background = image::DynamicImage::ImageRgba8(source.clone())
            .resize_to_fill(width / 6, height / 6, FilterType::Triangle)
            .blur(5.0)
            .to_rgba8();
        for pixel in background.pixels_mut() {
            pixel.0[3] = pixel.0[3] / 3;
        }
        imageops::overlay(
            &mut canvas,
            &imageops::resize(&background, width, height, FilterType::Triangle),
            0,
            0,
        );
    }
    let bounds = if branded {
        let edge = if width < height { 280 } else { 220 };
        (edge, edge)
    } else {
        (width, height)
    };
    let art = image::DynamicImage::ImageRgba8(source.clone())
        .resize(bounds.0, bounds.1, FilterType::Triangle)
        .to_rgba8();
    imageops::overlay(
        &mut canvas,
        &art,
        ((width - art.width()) / 2).into(),
        ((height - art.height()) / 2).into(),
    );
    canvas
}

fn png(image: &RgbaImage) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ColorType::Rgba8.into(),
        )
        .ok()?;
    (bytes.len() <= FILE_CAP).then_some(bytes)
}

pub(super) fn prepare(game: Option<&Value>, fallback: &[u8], cancelled: &AtomicBool) -> Artwork {
    let read = |url: &str| {
        if cancelled.load(Ordering::Acquire) {
            None
        } else {
            images::shortcut_pixels(url).and_then(rgba)
        }
    };
    let fallback_image = || {
        images::decode_bytes(fallback)
            .ok()
            .and_then(rgba)
            .or_else(|| images::decode_bytes(BUNDLED).ok().and_then(rgba))
    };
    let cover = game
        .and_then(|game| {
            game["coverUrl"]
                .as_str()
                .and_then(read)
                .or_else(|| game["coverDataUrl"].as_str().and_then(read))
        })
        .or_else(fallback_image);
    let branded = game.is_none();
    // A missing hero still gets the proper wide canvas, never a stretched portrait.
    let hero = game.and_then(|game| game["heroUrl"].as_str().and_then(read));
    let portrait = cover
        .as_ref()
        .and_then(|cover| png(&render(cover, PORTRAIT, branded)));
    let wide = hero
        .as_ref()
        .or(cover.as_ref())
        .and_then(|source| png(&render(source, WIDE, branded)));
    Artwork {
        cover: portrait,
        wide,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use serde_json::json;

    fn solid(width: u32, height: u32, color: [u8; 4]) -> String {
        let art = png(&RgbaImage::from_pixel(width, height, Rgba(color))).unwrap();
        format!("data:image/png;base64,{}", STANDARD.encode(art))
    }
    fn decoded(bytes: Option<Vec<u8>>) -> RgbaImage {
        image::load_from_memory(&bytes.unwrap()).unwrap().to_rgba8()
    }
    #[test]
    fn steam_artwork_uses_saved_cover_and_separate_hero_without_stretching() {
        let game = json!({"coverUrl":"file:///not-an-artwork-source","coverDataUrl":solid(800,400,[222,30,40,255]),"heroUrl":solid(800,450,[12,55,222,255])});
        let art = prepare(Some(&game), BUNDLED, &AtomicBool::new(false));
        let cover = decoded(art.cover);
        let wide = decoded(art.wide);
        assert_eq!(cover.dimensions(), PORTRAIT);
        assert_eq!(wide.dimensions(), WIDE);
        assert_eq!(cover.get_pixel(300, 450).0, [222, 30, 40, 255]);
        assert_ne!(
            cover.get_pixel(300, 120).0,
            [222, 30, 40, 255],
            "Landscape cover fits inside the portrait without stretching"
        );
        assert_eq!(wide.get_pixel(640, 360).0, [12, 55, 222, 255]);
        assert_eq!(wide.get_pixel(1, 1).0, [12, 55, 222, 255]);
    }
    #[test]
    fn steam_artwork_missing_sources_and_bad_fallback_use_bundled_nexus() {
        let game = json!({"coverUrl":"http://127.0.0.1/rejected","heroUrl":"file:///rejected"});
        for game in [Some(&game), None] {
            let art = prepare(game, b"not a png", &AtomicBool::new(false));
            assert_eq!(decoded(art.cover).dimensions(), PORTRAIT);
            assert_eq!(decoded(art.wide).dimensions(), WIDE);
        }
    }
}
