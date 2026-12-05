//! Downscale and re-encode images that exceed a byte or side limit.
//!
//! Used by image reads and user attachments so a Retina screenshot or phone
//! photo is resized instead of refused. Decoding is bounded (side and
//! allocation limits). Image reads pass in-limits images through byte-for-byte
//! without decoding; user attachments are always decoded once so a truncated
//! or corrupt file fails locally. A refusal remains only for undecodable or
//! unsupported data.

use std::io::Cursor;

use image::ImageDecoder;

use super::read_image::ImageFormat;

/// Longest edge, in pixels, of a downscaled image (provider-friendly size).
pub(crate) const FIT_LONG_EDGE: u32 = 2_000;
/// Largest encoded input accepted for downscaling.
pub(crate) const MAX_FIT_INPUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECODE_SIDE: u32 = 30_000;
const MAX_DECODE_ALLOC: u64 = 768 * 1024 * 1024;
const JPEG_QUALITY: u8 = 85;

/// Encoded size above which an image is re-encoded smaller even when its
/// pixels are within [`FIT_LONG_EDGE`]: providers downsample to roughly this
/// resolution anyway, while the bytes would be stored in history and re-sent
/// with every later request.
pub(crate) const SOFT_TARGET_BYTES: usize = 1024 * 1024;

/// Whether an in-limits image is still worth shrinking before it enters the
/// conversation.
pub(crate) fn exceeds_target(format: ImageFormat, width: u32, height: u32, len: usize) -> bool {
    if width.max(height) > FIT_LONG_EDGE {
        return true;
    }
    // Resizing flattens an animation, so a GIF is only shrunk for its pixels.
    format != ImageFormat::Gif && len > SOFT_TARGET_BYTES
}

/// Shrink an image that [`exceeds_target`]; `None` keeps the original (it is
/// not larger than the target, could not be decoded, or the result would not
/// be smaller).
pub(crate) fn fit_to_target(bytes: &[u8]) -> Option<Fitted> {
    let fitted = fit(bytes, SOFT_TARGET_BYTES, super::read_image::MAX_IMAGE_SIDE).ok()?;
    (fitted.data.len() < bytes.len()
        || fitted.width.max(fitted.height) < fitted.original_width.max(fitted.original_height))
    .then_some(fitted)
}

#[derive(Debug)]
pub(crate) struct Fitted {
    pub(crate) data: Vec<u8>,
    pub(crate) format: ImageFormat,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) original_width: u32,
    pub(crate) original_height: u32,
}

impl Fitted {
    /// Human-readable note for tool results and attachment labels.
    pub(crate) fn note(&self) -> String {
        format!(
            "resized from {} x {} to {} x {} ({}, {} bytes) to fit the image limits",
            self.original_width,
            self.original_height,
            self.width,
            self.height,
            self.format.mime(),
            self.data.len()
        )
    }
}

fn image_format(format: ImageFormat) -> image::ImageFormat {
    match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
    }
}

fn encode(image: &image::DynamicImage, png: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    if png {
        image
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .map_err(|error| format!("Image could not be re-encoded: {error}"))?;
    } else {
        let rgb = image.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
            .encode_image(&rgb)
            .map_err(|error| format!("Image could not be re-encoded: {error}"))?;
    }
    Ok(out)
}

/// Decode `bytes` fully (bounded by the side and allocation limits), baking
/// in the EXIF orientation. A GIF decodes its first frame only.
fn decode(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    let format = ImageFormat::from_magic(bytes)
        .ok_or("Unsupported image format; use PNG, JPEG, GIF or WebP")?;
    if bytes.len() > MAX_FIT_INPUT_BYTES {
        return Err(format!(
            "Image is larger than the {} MiB downscaling input limit",
            MAX_FIT_INPUT_BYTES / (1024 * 1024)
        ));
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image_format(format));
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(undecodable)?;
    // Re-encoding drops EXIF, so bake the stored orientation into the pixels
    // or a sideways phone photo would reach the model rotated.
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    // `from_decoder` allocates the whole pixel buffer without consulting the
    // limits, so enforce the allocation cap here before it happens.
    let decoded_bytes = decoder.total_bytes();
    if decoded_bytes > MAX_DECODE_ALLOC {
        return Err(format!(
            "Image is too large to decode for resizing ({} MiB decoded, limit {} MiB)",
            decoded_bytes / (1024 * 1024),
            MAX_DECODE_ALLOC / (1024 * 1024)
        ));
    }
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(undecodable)?;
    decoded.apply_orientation(orientation);
    Ok(decoded)
}

fn undecodable(error: image::ImageError) -> String {
    format!("image could not be decoded: {error} (the file looks truncated or corrupt)")
}

/// Validate and, when needed, shrink a user attachment (`-i`, `/add`, paste,
/// ACP). The image is always fully decoded once, so a truncated or corrupt
/// file fails locally instead of as a billed provider error. `Ok(None)` keeps
/// the original bytes: they are valid, at most `max_bytes`, and the long edge
/// is within [`FIT_LONG_EDGE`]; otherwise the image is downscaled to fit.
pub(crate) fn fit_attachment(bytes: &[u8], max_bytes: usize) -> Result<Option<Fitted>, String> {
    let decoded = decode(bytes)?;
    if bytes.len() <= max_bytes && decoded.width().max(decoded.height()) <= FIT_LONG_EDGE {
        return Ok(None);
    }
    fit_decoded(&decoded, max_bytes, super::read_image::MAX_IMAGE_SIDE).map(Some)
}

/// Decode `bytes` and downscale/re-encode it until it is at most `max_bytes`
/// and no side exceeds `max_side` (and [`FIT_LONG_EDGE`]). Images with
/// transparency stay PNG while that fits; others become JPEG.
pub(crate) fn fit(bytes: &[u8], max_bytes: usize, max_side: u32) -> Result<Fitted, String> {
    fit_decoded(&decode(bytes)?, max_bytes, max_side)
}

fn fit_decoded(
    decoded: &image::DynamicImage,
    max_bytes: usize,
    max_side: u32,
) -> Result<Fitted, String> {
    let (original_width, original_height) = (decoded.width(), decoded.height());
    let has_alpha = decoded.color().has_alpha();
    let mut long_edge = FIT_LONG_EDGE
        .min(max_side)
        .min(original_width.max(original_height))
        .max(1);
    for attempt in 0..6 {
        let scale = f64::from(long_edge) / f64::from(original_width.max(original_height));
        let width = ((f64::from(original_width) * scale).round() as u32).max(1);
        let height = ((f64::from(original_height) * scale).round() as u32).max(1);
        let resized = if (width, height) == (original_width, original_height) {
            decoded.clone()
        } else {
            decoded.resize_exact(width, height, image::imageops::FilterType::Triangle)
        };
        // Keep transparency as PNG while it fits; fall back to JPEG after.
        let png = has_alpha && attempt < 2;
        let data = encode(&resized, png)?;
        if data.len() <= max_bytes {
            return Ok(Fitted {
                data,
                format: if png {
                    ImageFormat::Png
                } else {
                    ImageFormat::Jpeg
                },
                width,
                height,
                original_width,
                original_height,
            });
        }
        long_edge = ((f64::from(long_edge) * 0.7) as u32).max(64);
    }
    Err(format!(
        "Image could not be reduced below {max_bytes} bytes"
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A noisy RGB PNG that compresses badly, so it is large on disk.
    pub(crate) fn noisy_png(width: u32, height: u32) -> Vec<u8> {
        let mut state = 0x2545_f491_u32;
        let image = image::RgbImage::from_fn(width, height, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            image::Rgb([state as u8, (state >> 8) as u8, (state >> 16) as u8])
        });
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// A wide JPEG whose EXIF Orientation tag says "rotate 90 degrees".
    fn exif_rotated_jpeg(width: u32, height: u32, orientation: u16) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([200, 30, 30]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode_image(&image)
            .unwrap();
        let mut tiff = b"II*\0\x08\0\0\0\x01\0".to_vec();
        tiff.extend_from_slice(&[0x12, 0x01, 0x03, 0x00, 1, 0, 0, 0]);
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut segment = b"Exif\0\0".to_vec();
        segment.extend_from_slice(&tiff);
        let mut out = jpeg[..2].to_vec();
        out.extend_from_slice(&[0xff, 0xe1]);
        out.extend_from_slice(&((segment.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&segment);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    /// A tiny PNG whose header declares huge dimensions (no pixel data).
    fn png_header_only(width: u32, height: u32) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = !0u32;
            for byte in data {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xedb8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        // One truncated IDAT so the decoder finishes reading the header.
        let idat = b"IDAT\x78\x9c\x01\x00".to_vec();
        out.extend_from_slice(&4u32.to_be_bytes());
        out.extend_from_slice(&idat);
        out.extend_from_slice(&crc32(&idat).to_be_bytes());
        out
    }

    /// mini-agent-y0bp5 (adversarial): an image inside the side limit but
    /// whose decoded size exceeds the allocation cap is refused up front.
    #[test]
    fn decoded_size_over_alloc_cap_is_refused_before_allocating() {
        // 20000 x 20000 RGB8 = 1.2 GB > 768 MiB, sides within 30000.
        let error = fit(&png_header_only(20_000, 20_000), 5 * 1024 * 1024, 8_000).unwrap_err();
        assert!(error.contains("too large to decode"), "{error}");
    }

    /// mini-agent-y0bp5: a downscaled photo keeps its displayed orientation.
    #[test]
    fn downscaled_jpeg_applies_exif_orientation() {
        let jpeg = exif_rotated_jpeg(3000, 1000, 6);
        let fitted = fit(&jpeg, 5 * 1024 * 1024, 8_000).unwrap();
        assert!(
            fitted.height > fitted.width,
            "{} x {}",
            fitted.width,
            fitted.height
        );
        let upright = fit(&exif_rotated_jpeg(3000, 1000, 1), 5 * 1024 * 1024, 8_000).unwrap();
        assert!(upright.width > upright.height);
    }

    #[test]
    fn target_resizes_large_screenshots_and_keeps_small_images_byte_identical() {
        let big = noisy_png(2400, 400);
        let info = super::super::read_image::inspect(&big).unwrap().unwrap();
        assert!(exceeds_target(
            info.format,
            info.width,
            info.height,
            big.len()
        ));
        let fitted = fit_to_target(&big).unwrap();
        assert!(fitted.width.max(fitted.height) <= FIT_LONG_EDGE);
        assert!(fitted.note().starts_with("resized from 2400 x 400 to "));
        let small = noisy_png(40, 30);
        let info = super::super::read_image::inspect(&small).unwrap().unwrap();
        assert!(!exceeds_target(
            info.format,
            info.width,
            info.height,
            small.len()
        ));
    }

    #[test]
    fn oversized_images_are_downscaled_and_garbage_is_refused() {
        let png = noisy_png(3000, 2000);
        let fitted = fit(&png, 2 * 1024 * 1024, 8_000).unwrap();
        assert_eq!(
            (fitted.original_width, fitted.original_height),
            (3000, 2000)
        );
        assert!(fitted.width <= FIT_LONG_EDGE && fitted.height <= FIT_LONG_EDGE);
        assert!(fitted.data.len() <= 2 * 1024 * 1024);
        assert_eq!(ImageFormat::from_magic(&fitted.data), Some(fitted.format));
        assert!(fitted.note().starts_with("resized from 3000 x 2000 to "));

        let mut broken = png[..64].to_vec();
        broken.extend_from_slice(&[0; 64]);
        assert!(
            fit(&broken, 1024, 8_000)
                .unwrap_err()
                .contains("could not be decoded")
        );
        assert!(
            fit(b"not an image", 1024, 8_000)
                .unwrap_err()
                .contains("Unsupported")
        );
    }

    /// mini-agent-quaxr: a flat image is tiny on disk but far past the long
    /// edge; it must be downscaled by pixels, not only by bytes.
    #[test]
    fn fit_attachment_downscales_wide_low_byte_png() {
        let flat = image::RgbImage::from_pixel(4000, 100, image::Rgb([9, 9, 9]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(flat)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert!(png.len() < 1024 * 1024);
        let fitted = fit_attachment(&png, 2 * 1024 * 1024).unwrap().unwrap();
        assert_eq!(fitted.width.max(fitted.height), FIT_LONG_EDGE);
        assert!(fitted.data.len() <= 2 * 1024 * 1024);
    }

    #[test]
    fn fit_attachment_passes_small_image_through() {
        assert!(
            fit_attachment(&noisy_png(32, 32), 2 * 1024 * 1024)
                .unwrap()
                .is_none()
        );
    }

    /// mini-agent-b32ii: valid signature and header, truncated pixel data.
    #[test]
    fn fit_attachment_rejects_truncated_png() {
        let full = noisy_png(64, 64);
        let error = fit_attachment(&full[..full.len() / 3], 2 * 1024 * 1024).unwrap_err();
        assert!(error.contains("could not be decoded"), "{error}");
    }
}
