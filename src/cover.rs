//! The song's cover: a synced video's thumbnail, cut to a square JPEG.

use crate::domain::VideoId;
use crate::http::Transport;

/// The first of these videos' thumbnails that downloads, three tries at most, as a square JPEG. A song
/// without a cover is fine.
pub fn fetch<'a>(
    videos: impl IntoIterator<Item = &'a VideoId>,
    net: &dyn Transport,
) -> Option<Vec<u8>> {
    videos.into_iter().take(3).find_map(|id| {
        let raw = net
            .get(&format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))
            .ok()?;
        square_jpeg(&raw, 600)
    })
}

pub fn square_jpeg(raw: &[u8], side: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(raw).ok()?;
    let edge = img.width().min(img.height());
    let cut = img.crop_imm(
        (img.width() - edge) / 2,
        (img.height() - edge) / 2,
        edge,
        edge,
    );
    let sized = cut
        .resize_exact(side, side, image::imageops::FilterType::Lanczos3)
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88)
        .encode_image(&sized)
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_square_cover_from_a_wide_thumbnail() {
        let wide = image::RgbImage::from_pixel(48, 36, image::Rgb([200, 40, 40]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(wide)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let jpeg = square_jpeg(&png, 32).unwrap();
        let back = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((back.width(), back.height()), (32, 32));
    }
}
