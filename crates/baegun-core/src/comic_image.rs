use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits};
use std::io::Cursor;

const MAX_IMAGE_DIMENSION: u32 = 100_000;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;
const MAX_DECODED_IMAGE_BYTES: usize = 512 * 1024 * 1024;
const MAX_DECODER_WORK_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECODER_ALLOC_BYTES: u64 = 512 * 1024 * 1024;
const JPEG_OUTPUT_QUALITY: u8 = 90;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG_SIGNATURE: &[u8] = &[0xff, 0xd8];

/// A page image in a form every EPUB reader can display: PNG or JPEG with
/// orientation already applied and CMYK converted to RGB.
pub(crate) struct PreparedImage {
    pub media_type: &'static str,
    pub extension: &'static str,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub warning: Option<String>,
}

pub(crate) fn prepare_page(mut bytes: Vec<u8>) -> std::result::Result<PreparedImage, String> {
    if bytes.starts_with(PNG_SIGNATURE) {
        return prepare_png(bytes);
    }
    if bytes.starts_with(JPEG_SIGNATURE) {
        return prepare_jpeg(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return transcode_with_image(bytes, ImageFormat::Gif, "GIF");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return transcode_with_image(bytes, ImageFormat::WebP, "WebP");
    }
    if bytes.starts_with(b"BM") {
        return transcode_with_image(bytes, ImageFormat::Bmp, "BMP");
    }
    bytes.clear();
    Err("content is not a supported image (PNG, JPEG, GIF, WebP or BMP)".to_string())
}

pub(crate) fn has_known_image_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(PNG_SIGNATURE)
        || bytes.starts_with(JPEG_SIGNATURE)
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"BM")
}

fn prepare_png(bytes: Vec<u8>) -> std::result::Result<PreparedImage, String> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes.as_slice()),
        png::Limits {
            bytes: MAX_DECODER_WORK_BYTES,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let mut reader = decoder
        .read_info()
        .map_err(|error| format!("PNG decoder rejected header: {error}"))?;
    if reader.info().animation_control.is_some() {
        return Err("animated PNG pages are not supported".to_string());
    }
    let width = reader.info().width;
    let height = reader.info().height;
    let decoded_bytes = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG decoded size overflows allocation limits".to_string())?;
    validate_image_limits(width, height, decoded_bytes)?;
    let mut decoded = vec![0_u8; decoded_bytes];
    reader
        .next_frame(&mut decoded)
        .map_err(|error| format!("PNG decoder rejected image data: {error}"))?;
    Ok(PreparedImage {
        media_type: "image/png",
        extension: "png",
        width,
        height,
        bytes,
        warning: None,
    })
}

fn prepare_jpeg(bytes: Vec<u8>) -> std::result::Result<PreparedImage, String> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes.as_slice()));
    decoder.set_max_decoding_buffer_size(MAX_DECODED_IMAGE_BYTES);
    decoder
        .read_info()
        .map_err(|error| format!("JPEG decoder rejected header: {error}"))?;
    let info = decoder
        .info()
        .ok_or_else(|| "JPEG decoder returned no image information".to_string())?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    let decoded_upper_bound = pixel_count(width, height)?
        .checked_mul(4)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| "JPEG decoded size overflows allocation limits".to_string())?;
    validate_image_limits(width, height, decoded_upper_bound)?;

    let orientation = jpeg_orientation(bytes.as_slice());
    let is_cmyk = info.pixel_format == jpeg_decoder::PixelFormat::CMYK32;
    if !is_cmyk && orientation == Orientation::NoTransforms {
        decoder
            .decode()
            .map_err(|error| format!("JPEG decoder rejected image data: {error}"))?;
        return Ok(PreparedImage {
            media_type: "image/jpeg",
            extension: "jpg",
            width,
            height,
            bytes,
            warning: None,
        });
    }

    // CMYK JPEGs and rotated pages are decoded to RGB pixels and rewritten so
    // readers do not need to understand Adobe CMYK or EXIF orientation.
    let mut reader = ImageReader::with_format(Cursor::new(bytes.as_slice()), ImageFormat::Jpeg);
    reader.limits(decoder_limits());
    let mut image_decoder = reader
        .into_decoder()
        .map_err(|error| format!("JPEG decoder rejected image: {error}"))?;
    let icc_profile = image_decoder.icc_profile().ok().flatten();
    let decoded_orientation = image_decoder
        .orientation()
        .unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(image_decoder)
        .map_err(|error| format!("JPEG decoder rejected image data: {error}"))?;
    image.apply_orientation(decoded_orientation);
    validate_decoded_image(&image)?;
    // A CMYK input profile no longer describes the RGB output; keep RGB profiles.
    let icc_profile = if is_cmyk { None } else { icc_profile };
    let output = encode_jpeg(&image, icc_profile.as_deref())?;

    let mut notes = Vec::new();
    if orientation != Orientation::NoTransforms {
        notes.push("rotated upright from its EXIF orientation");
    }
    if is_cmyk {
        notes.push("converted from CMYK to RGB");
    }
    Ok(PreparedImage {
        warning: Some(notes.join(" and ")),
        ..output
    })
}

fn transcode_with_image(
    mut bytes: Vec<u8>,
    format: ImageFormat,
    label: &str,
) -> std::result::Result<PreparedImage, String> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes.as_slice()), format);
    reader.limits(decoder_limits());
    let mut decoder = reader
        .into_decoder()
        .map_err(|error| format!("{label} decoder rejected header: {error}"))?;
    let (width, height) = decoder.dimensions();
    let total_bytes = usize::try_from(decoder.total_bytes())
        .map_err(|_| format!("{label} decoded size overflows allocation limits"))?;
    validate_image_limits(width, height, total_bytes)?;
    let icc_profile = decoder.icc_profile().ok().flatten();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|error| format!("{label} decoder rejected image data: {error}"))?;
    bytes.clear();
    image.apply_orientation(orientation);
    validate_decoded_image(&image)?;

    let has_transparency = has_transparency(&image);
    let png_bytes = encode_png(&image)?;
    let (mut prepared, output_label) = if !has_transparency {
        let jpeg_prepared = encode_jpeg(&image, icc_profile.as_deref())?;
        if png_bytes.len() * 100 > jpeg_prepared.bytes.len() * 115 {
            (jpeg_prepared, "JPEG")
        } else {
            (
                PreparedImage {
                    media_type: "image/png",
                    extension: "png",
                    width: image.width(),
                    height: image.height(),
                    bytes: png_bytes,
                    warning: None,
                },
                "PNG",
            )
        }
    } else {
        (
            PreparedImage {
                media_type: "image/png",
                extension: "png",
                width: image.width(),
                height: image.height(),
                bytes: png_bytes,
                warning: None,
            },
            "PNG",
        )
    };
    prepared.warning = Some(format!("converted from {label} to {output_label}"));
    Ok(prepared)
}

fn has_transparency(image: &DynamicImage) -> bool {
    if !image.has_alpha() {
        return false;
    }
    image.to_rgba8().pixels().any(|pixel| pixel[3] < 255)
}

fn encode_png(image: &DynamicImage) -> std::result::Result<Vec<u8>, String> {
    let mut cursor = Cursor::new(Vec::new());
    image
        .write_to(&mut cursor, ImageFormat::Png)
        .map_err(|error| format!("PNG encoder failed while converting page: {error}"))?;
    Ok(cursor.into_inner())
}

fn encode_jpeg(
    image: &DynamicImage,
    icc_profile: Option<&[u8]>,
) -> std::result::Result<PreparedImage, String> {
    let rgb = image.to_rgb8();
    let width = rgb.width();
    let height = rgb.height();
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, JPEG_OUTPUT_QUALITY);
    if let Some(profile) = icc_profile {
        encoder
            .set_icc_profile(profile.to_vec())
            .map_err(|error| format!("JPEG encoder rejected ICC profile: {error}"))?;
    }
    encoder
        .encode_image(&rgb)
        .map_err(|error| format!("JPEG encoder failed while converting page: {error}"))?;
    Ok(PreparedImage {
        media_type: "image/jpeg",
        extension: "jpg",
        width,
        height,
        bytes,
        warning: None,
    })
}

fn decoder_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODER_ALLOC_BYTES);
    limits
}

fn validate_decoded_image(image: &DynamicImage) -> std::result::Result<(), String> {
    let bytes = (u64::from(image.width()) * u64::from(image.height()))
        .checked_mul(4)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| "decoded image size overflows allocation limits".to_string())?;
    validate_image_limits(image.width(), image.height(), bytes)
}

fn validate_image_limits(
    width: u32,
    height: u32,
    decoded_bytes: usize,
) -> std::result::Result<(), String> {
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(format!(
            "image dimensions {width}x{height} exceed the {MAX_IMAGE_DIMENSION}-pixel per-axis limit"
        ));
    }
    let pixels = pixel_count(width, height)?;
    if pixels > MAX_IMAGE_PIXELS {
        return Err(format!(
            "image has {pixels} pixels; limit is {MAX_IMAGE_PIXELS}"
        ));
    }
    if decoded_bytes > MAX_DECODED_IMAGE_BYTES {
        return Err(format!(
            "decoded image requires {decoded_bytes} bytes; limit is {MAX_DECODED_IMAGE_BYTES} bytes"
        ));
    }
    Ok(())
}

fn pixel_count(width: u32, height: u32) -> std::result::Result<u64, String> {
    if width == 0 || height == 0 {
        return Err("image dimensions must be non-zero".to_string());
    }
    u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "image pixel count overflowed".to_string())
}

fn jpeg_orientation(bytes: &[u8]) -> Orientation {
    jpeg_exif_tiff(bytes)
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms)
}

fn jpeg_exif_tiff(bytes: &[u8]) -> Option<&[u8]> {
    let mut index = 2;
    while index + 4 <= bytes.len() {
        if bytes[index] != 0xff {
            return None;
        }
        while index < bytes.len() && bytes[index] == 0xff {
            index += 1;
        }
        let marker = *bytes.get(index)?;
        index += 1;
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes([
            *bytes.get(index)?,
            *bytes.get(index + 1)?,
        ]));
        if length < 2 || index + length > bytes.len() {
            return None;
        }
        let payload = &bytes[index + 2..index + length];
        if marker == 0xe1 {
            if let Some(tiff) = payload.strip_prefix(b"Exif\0\0") {
                return Some(tiff);
            }
        }
        index += length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        has_known_image_signature, prepare_page, validate_image_limits, MAX_DECODED_IMAGE_BYTES,
        MAX_IMAGE_DIMENSION,
    };
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    #[test]
    fn signature_sniffing_does_not_trust_extension() {
        assert!(prepare_page(b"not really a png".to_vec()).is_err());
        assert!(!has_known_image_signature(b"not really a png"));
    }

    #[test]
    fn signature_bearing_malformed_images_fail_decoder_validation() {
        let fake_jpeg = [
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11,
            0x00, 0xff, 0xd9,
        ];
        assert!(prepare_page(fake_jpeg.to_vec()).is_err());

        let mut invalid_png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1_u32.to_be_bytes());
        ihdr.extend_from_slice(&1_u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
        append_png_chunk(&mut invalid_png, b"IHDR", &ihdr);
        append_png_chunk(&mut invalid_png, b"IDAT", b"not zlib data");
        append_png_chunk(&mut invalid_png, b"IEND", &[]);
        assert!(prepare_page(invalid_png).is_err());
    }

    #[test]
    fn exif_orientation_rotates_jpeg_and_swaps_viewport() {
        let mut image = RgbImage::from_pixel(16, 8, Rgb([0, 0, 255]));
        for x in 0..8 {
            for y in 0..8 {
                image.put_pixel(x, y, Rgb([255, 0, 0]));
            }
        }
        let mut plain = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut plain), ImageFormat::Jpeg)
            .expect("test JPEG should encode");
        inject_orientation(&mut plain, 6);

        let prepared = prepare_page(plain).expect("oriented JPEG should prepare");
        assert_eq!(prepared.extension, "jpg");
        assert_eq!((prepared.width, prepared.height), (8, 16));
        let decoded = image::load_from_memory(&prepared.bytes)
            .expect("prepared JPEG should decode")
            .to_rgb8();
        assert_eq!((decoded.width(), decoded.height()), (8, 16));
        let top = decoded.get_pixel(4, 2);
        let bottom = decoded.get_pixel(4, 13);
        assert!(top[0] > 150, "rotated top pixel should be red, got {top:?}");
        assert!(
            bottom[2] > 150 && bottom[0] < 100,
            "rotated bottom pixel should be blue, got {bottom:?}"
        );
    }

    #[test]
    fn bmp_gif_and_webp_pages_are_converted_to_png() {
        use image::codecs::gif::GifEncoder;
        use image::codecs::webp::WebPEncoder;
        use image::{DynamicImage, ExtendedColorType};

        let rgb = RgbImage::from_pixel(3, 2, Rgb([10, 20, 30]));
        let mut bmp = Vec::new();
        DynamicImage::ImageRgb8(rgb.clone())
            .write_to(&mut Cursor::new(&mut bmp), ImageFormat::Bmp)
            .expect("test BMP should encode");

        let mut gif = Vec::new();
        GifEncoder::new(&mut gif)
            .encode(rgb.as_raw(), 3, 2, ExtendedColorType::Rgb8)
            .expect("test GIF should encode");

        let mut webp = Vec::new();
        WebPEncoder::new_lossless(&mut webp)
            .encode(rgb.as_raw(), 3, 2, ExtendedColorType::Rgb8)
            .expect("test WebP should encode");

        for bytes in [&bmp, &gif, &webp] {
            let prepared = prepare_page(bytes.to_vec()).expect("page should prepare");
            assert_eq!(prepared.media_type, "image/png");
            assert_eq!(prepared.extension, "png");
            assert!(prepared.bytes.starts_with(b"\x89PNG"));
            assert_eq!((prepared.width, prepared.height), (3, 2));
        }
    }

    #[test]
    fn photographic_page_becomes_jpeg_and_drawn_page_stays_png() {
        use image::codecs::webp::WebPEncoder;
        use image::ImageEncoder;

        let photo = RgbImage::from_fn(96, 64, |x, y| {
            Rgb([
                ((x * 7 + y * 3) % 251) as u8,
                ((x * 11 + y * 5) % 241) as u8,
                ((x * 13 + y * 17) % 239) as u8,
            ])
        });
        let mut webp = Vec::new();
        WebPEncoder::new_lossless(&mut webp)
            .write_image(photo.as_raw(), 96, 64, image::ExtendedColorType::Rgb8)
            .expect("test WebP should encode");
        let prepared = prepare_page(webp).expect("photo WebP should prepare");
        assert_eq!(prepared.media_type, "image/jpeg");
        assert_eq!(prepared.extension, "jpg");
        assert_eq!(
            prepared.warning.as_deref(),
            Some("converted from WebP to JPEG")
        );

        let mut drawn = RgbImage::from_pixel(96, 64, Rgb([255, 255, 255]));
        for x in 0..96 {
            drawn.put_pixel(x, 32, Rgb([0, 0, 0]));
        }
        let mut bmp = Vec::new();
        image::DynamicImage::ImageRgb8(drawn)
            .write_to(&mut Cursor::new(&mut bmp), ImageFormat::Bmp)
            .expect("test BMP should encode");
        let prepared = prepare_page(bmp).expect("drawn BMP should prepare");
        assert_eq!(prepared.media_type, "image/png");
        assert_eq!(prepared.extension, "png");
        assert_eq!(
            prepared.warning.as_deref(),
            Some("converted from BMP to PNG")
        );
    }

    #[test]
    fn rotated_jpeg_keeps_its_icc_profile() {
        use image::codecs::jpeg::JpegEncoder;
        use image::{ImageDecoder, ImageEncoder};

        let profile = b"test RGB ICC profile payload";
        let image = RgbImage::from_pixel(16, 8, Rgb([128, 128, 128]));
        let mut plain = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut plain, 90);
        encoder
            .set_icc_profile(profile.to_vec())
            .expect("test ICC profile should be set");
        encoder
            .encode_image(&image)
            .expect("test JPEG should encode");
        inject_orientation(&mut plain, 6);

        let prepared = prepare_page(plain).expect("oriented JPEG should prepare");
        let mut decoder =
            image::codecs::jpeg::JpegDecoder::new(Cursor::new(prepared.bytes.as_slice()))
                .expect("prepared JPEG should decode header");
        let kept = decoder
            .icc_profile()
            .expect("profile should be readable")
            .expect("profile should be present");
        assert_eq!(kept, profile);
        assert_eq!(
            prepared.warning.as_deref(),
            Some("rotated upright from its EXIF orientation")
        );
    }

    #[test]
    fn image_limits_reject_oversized_pages() {
        assert!(validate_image_limits(1, 1, 4).is_ok());
        assert!(validate_image_limits(MAX_IMAGE_DIMENSION + 1, 1, 4).is_err());
        assert!(validate_image_limits(2, 2, MAX_DECODED_IMAGE_BYTES + 1).is_err());
    }

    fn inject_orientation(jpeg: &mut Vec<u8>, orientation: u16) {
        // Minimal big-endian TIFF/Exif APP1 segment with one IFD0 entry.
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(b"MM\0\x2a\0\0\0\x08");
        payload.extend_from_slice(&1_u16.to_be_bytes());
        payload.extend_from_slice(&0x0112_u16.to_be_bytes());
        payload.extend_from_slice(&3_u16.to_be_bytes());
        payload.extend_from_slice(&1_u32.to_be_bytes());
        payload.extend_from_slice(&orientation.to_be_bytes());
        payload.extend_from_slice(&[0, 0]);
        payload.extend_from_slice(&0_u32.to_be_bytes());
        let mut segment = vec![0xff, 0xe1];
        segment.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        segment.extend_from_slice(&payload);
        jpeg.splice(2..2, segment);
    }

    fn append_png_chunk(output: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        output.extend_from_slice(&(data.len() as u32).to_be_bytes());
        output.extend_from_slice(kind);
        output.extend_from_slice(data);
        let mut crc = crc32fast::Hasher::new();
        crc.update(kind);
        crc.update(data);
        output.extend_from_slice(&crc.finalize().to_be_bytes());
    }
}
