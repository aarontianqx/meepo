//! An image file prepared for the model: orientation applied, downscaled, re-encoded as JPEG.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage};

/// Files above this size are not read (the cap `media.read` applies to remote images).
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Decoding allocates the full bitmap, so the pixel count of the input is bounded first.
const MAX_PIXELS: u64 = 40_000_000;

/// The longest side an attached image keeps.
const MAX_SIDE: u32 = 2048;

const JPEG_QUALITY: u8 = 85;

/// The image as the model receives it.
#[derive(Debug)]
pub struct Attachment {
    pub mime: &'static str,
    /// Base64 of the JPEG.
    pub data: String,
    pub original: (u32, u32),
    pub shown: (u32, u32),
}

/// Decodes the image at `path` and prepares it; the error is what the model is told.
pub fn prepare(path: &Path) -> Result<Attachment, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(format!(
            "The image is {} MiB; the limit is {} MiB.",
            size.div_ceil(1024 * 1024),
            MAX_FILE_BYTES / (1024 * 1024)
        ));
    }
    let reader = ImageReader::open(path)
        .and_then(ImageReader::with_guessed_format)
        .map_err(|error| error.to_string())?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|error| format!("The image could not be decoded: {error}"))?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!(
            "The image is {width}x{height}; the limit is {} megapixels.",
            MAX_PIXELS / 1_000_000
        ));
    }
    // A photo's EXIF orientation is applied once here, so the model sees it upright.
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|error| format!("The image could not be decoded: {error}"))?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    let original = (image.width(), image.height());
    if original.0 > MAX_SIDE || original.1 > MAX_SIDE {
        image = image.resize(MAX_SIDE, MAX_SIDE, FilterType::Lanczos3);
    }
    let shown = (image.width(), image.height());
    Ok(Attachment {
        mime: "image/jpeg",
        data: STANDARD.encode(encode_jpeg(&image)?),
        original,
        shown,
    })
}

/// JPEG has no alpha: transparent pixels are composed over white.
fn encode_jpeg(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let rgba = image.to_rgba8();
    let mut flat = RgbImage::new(rgba.width(), rgba.height());
    for (pixel, source) in flat.pixels_mut().zip(rgba.pixels()) {
        let alpha = u16::from(source[3]);
        for channel in 0..3 {
            let over = u16::from(source[channel]) * alpha + 255 * (255 - alpha);
            pixel[channel] = (over / 255) as u8;
        }
    }
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY)
        .encode_image(&flat)
        .map_err(|error| format!("The image could not be encoded: {error}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgba, RgbaImage};

    use super::*;

    fn write(
        dir: &Path,
        name: &str,
        image: &DynamicImage,
        format: ImageFormat,
    ) -> std::path::PathBuf {
        let path = dir.join(name);
        image.save_with_format(&path, format).unwrap();
        path
    }

    fn decoded(attachment: &Attachment) -> DynamicImage {
        let bytes = STANDARD.decode(&attachment.data).unwrap();
        image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg).unwrap()
    }

    #[test]
    fn a_small_image_keeps_its_size_and_becomes_a_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let png = DynamicImage::ImageRgba8(RgbaImage::from_pixel(40, 20, Rgba([200, 10, 10, 255])));
        let attachment = prepare(&write(dir.path(), "a.png", &png, ImageFormat::Png)).unwrap();
        assert_eq!(
            (attachment.original, attachment.shown),
            ((40, 20), (40, 20))
        );
        assert_eq!(attachment.mime, "image/jpeg");
        assert_eq!(decoded(&attachment).width(), 40);
    }

    #[test]
    fn a_large_image_is_scaled_down_keeping_its_proportions() {
        let dir = tempfile::tempdir().unwrap();
        let wide =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(4096, 1024, Rgba([0, 0, 0, 255])));
        let attachment = prepare(&write(dir.path(), "wide.png", &wide, ImageFormat::Png)).unwrap();
        assert_eq!(attachment.original, (4096, 1024));
        assert_eq!(attachment.shown, (2048, 512));
    }

    #[test]
    fn transparent_pixels_become_white() {
        let dir = tempfile::tempdir().unwrap();
        let clear = DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 0])));
        let attachment = prepare(&write(dir.path(), "c.png", &clear, ImageFormat::Png)).unwrap();
        let pixel = decoded(&attachment).to_rgb8().get_pixel(4, 4).0;
        assert!(pixel.iter().all(|&c| c > 250), "{pixel:?}");
    }

    #[test]
    fn a_file_that_is_not_an_image_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nnot really").unwrap();
        assert!(prepare(&path).unwrap_err().contains("could not be decoded"));
    }
}
