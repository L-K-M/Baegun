use crate::metadata;
use crate::models::{
    ConvertConfig, ImageAsset, PageProgressionDirection, RenderedBook, RenderedChapter,
};
use lopdf::content::Content;
use lopdf::{Document, LoadOptions, Object, ObjectId};
use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

const MAX_PAGES: usize = 2_000;
const MAX_PAGE_CONTENT_BYTES: usize = 64 * 1024 * 1024;
const MAX_PDF_STREAM_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 100_000;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;
const MAX_DECODED_IMAGE_BYTES: usize = 512 * 1024 * 1024;
const MIN_PAGE_COVERAGE: f32 = 0.80;
const MAX_ASPECT_DIFFERENCE: f32 = 0.18;

struct PreparedPage {
    media_type: &'static str,
    extension: &'static str,
    width: u32,
    height: u32,
    bytes: Vec<u8>,
}

/// Reads a scanned PDF comic locally when every page is a single full-page
/// embedded image. Returns `None` when any page needs OCR or rendering, so the
/// caller can fall back to the existing OCR comic path.
pub(crate) fn try_extract_local_comic(
    pdf_bytes: &[u8],
    cfg: &ConvertConfig,
    source_hash: &str,
) -> Option<RenderedBook> {
    let options = LoadOptions::with_max_decompressed_size(MAX_PDF_STREAM_BYTES);
    let document = Document::load_mem_with_options(pdf_bytes, options).ok()?;
    if document.is_encrypted() {
        return None;
    }

    let page_map = document.get_pages();
    if page_map.is_empty() || page_map.len() > MAX_PAGES {
        return None;
    }

    let mut pages = Vec::with_capacity(page_map.len());
    for (page_number, page_id) in page_map {
        let prepared = extract_page(&document, page_id)?;
        pages.push((page_number, prepared));
    }

    let metadata = metadata::resolve_local_metadata(cfg, pdf_bytes);
    let language = metadata
        .language
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| cfg.language.clone());
    let title = cfg
        .title
        .clone()
        .or(metadata.title)
        .unwrap_or_else(|| source_title(&cfg.input_pdf));

    let mut chapters = Vec::with_capacity(pages.len());
    let mut images = Vec::with_capacity(pages.len());
    let mut cover_image = None;
    for (index, (_page_number, page)) in pages.into_iter().enumerate() {
        let number = index + 1;
        let file_name = format!("page-{number:04}.{}", page.extension);
        let chapter_name = format!("page-{number:04}.xhtml");
        let page_title = format!("Page {number}");
        if index == 0 {
            cover_image = Some(file_name.clone());
        }
        chapters.push(RenderedChapter {
            id: format!("page-{number:04}"),
            title: page_title.clone(),
            file_name: chapter_name,
            markdown: String::new(),
            xhtml: render_page_xhtml(&page_title, &language, &file_name, page.width, page.height),
        });
        images.push(ImageAsset {
            file_name,
            media_type: page.media_type.to_string(),
            bytes: page.bytes,
        });
    }

    Some(RenderedBook {
        title,
        author: cfg.author.clone().or(metadata.author),
        language,
        publisher: cfg.publisher.clone().or(metadata.publisher),
        description: metadata.description,
        subjects: metadata.subjects,
        source_hash: source_hash.to_owned(),
        chapters,
        images,
        cover_image,
        fixed_layout: true,
        page_progression_direction: PageProgressionDirection::LeftToRight,
    })
}

fn extract_page(document: &Document, page_id: ObjectId) -> Option<PreparedPage> {
    let page_dict = document.get_dictionary(page_id).ok()?;
    if page_rotation(document, page_dict) % 360 != 0 {
        return None;
    }
    let (page_width, page_height) = page_box(document, page_dict)?;
    let page_aspect = page_width / page_height;

    let xobjects = page_xobjects(document, page_id)?;
    let content_bytes = document
        .get_page_content_with_limit(page_id, MAX_PAGE_CONTENT_BYTES)
        .ok()?;
    let content = Content::decode(&content_bytes).ok()?;
    let image_id = full_page_image(&content, &xobjects, page_width, page_height)?;

    let image = extract_image(document, image_id)?;
    let image_aspect = image.width as f32 / image.height as f32;
    if (image_aspect - page_aspect).abs() > MAX_ASPECT_DIFFERENCE {
        return None;
    }
    Some(image)
}

fn page_xobjects(document: &Document, page_id: ObjectId) -> Option<HashMap<Vec<u8>, ObjectId>> {
    let (direct, resource_ids) = document.get_page_resources(page_id).ok()?;
    let mut dictionaries = Vec::new();
    if let Some(dictionary) = direct {
        dictionaries.push(dictionary);
    }
    for id in resource_ids {
        if let Ok(dictionary) = document.get_dictionary(id) {
            dictionaries.push(dictionary);
        }
    }

    for resources in dictionaries {
        let Ok(xobjects) = document.get_dict_in_dict(resources, b"XObject") else {
            continue;
        };
        let mut map = HashMap::new();
        for (name, value) in xobjects.iter() {
            if let Ok(id) = value.as_reference() {
                map.insert(name.clone(), id);
            }
        }
        if !map.is_empty() {
            return Some(map);
        }
    }
    None
}

fn full_page_image(
    content: &Content,
    xobjects: &HashMap<Vec<u8>, ObjectId>,
    page_width: f32,
    page_height: f32,
) -> Option<ObjectId> {
    let page_area = page_width * page_height;
    if page_area <= 0.0 {
        return None;
    }

    let mut ctm = [1.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut stack = Vec::new();
    let mut coverage = HashMap::<ObjectId, f32>::new();

    for operation in &content.operations {
        match operation.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => {
                if let Some(previous) = stack.pop() {
                    ctm = previous;
                }
            }
            "cm" => {
                if operation.operands.len() == 6 {
                    if let Some(matrix) = operands_matrix(&operation.operands) {
                        ctm = multiply_matrix(&matrix, &ctm);
                    }
                }
            }
            "Do" => {
                let Some(Object::Name(name)) = operation.operands.first() else {
                    continue;
                };
                let Some(image_id) = xobjects.get(name) else {
                    continue;
                };
                let ratio = transformed_unit_square_area(&ctm) / page_area;
                let entry = coverage.entry(*image_id).or_insert(0.0);
                if ratio > *entry {
                    *entry = ratio;
                }
            }
            _ => {}
        }
    }

    let mut candidates = coverage
        .into_iter()
        .filter(|(_, ratio)| *ratio >= MIN_PAGE_COVERAGE);
    let first = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    Some(first.0)
}

fn operands_matrix(operands: &[Object]) -> Option<[f32; 6]> {
    let mut values = [0.0_f32; 6];
    for (value, operand) in values.iter_mut().zip(operands) {
        *value = operand.as_float().ok()?;
    }
    Some(values)
}

fn multiply_matrix(left: &[f32; 6], right: &[f32; 6]) -> [f32; 6] {
    [
        left[0] * right[0] + left[1] * right[2],
        left[0] * right[1] + left[1] * right[3],
        left[2] * right[0] + left[3] * right[2],
        left[2] * right[1] + left[3] * right[3],
        left[4] * right[0] + left[5] * right[2] + right[4],
        left[4] * right[1] + left[5] * right[3] + right[5],
    ]
}

fn transformed_unit_square_area(ctm: &[f32; 6]) -> f32 {
    let corners = [(0.0_f32, 0.0_f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in corners {
        let tx = ctm[0] * x + ctm[2] * y + ctm[4];
        let ty = ctm[1] * x + ctm[3] * y + ctm[5];
        min_x = min_x.min(tx);
        max_x = max_x.max(tx);
        min_y = min_y.min(ty);
        max_y = max_y.max(ty);
    }
    ((max_x - min_x) * (max_y - min_y)).max(0.0)
}

fn page_rotation(document: &Document, page_dict: &lopdf::Dictionary) -> i64 {
    let mut current = page_dict;
    let mut seen = 0;
    loop {
        if let Ok(rotate) = current.get_deref(b"Rotate", document) {
            if let Ok(value) = rotate.as_i64() {
                return value;
            }
        }
        let Ok(parent) = current.get(b"Parent") else {
            return 0;
        };
        let Ok(parent_id) = parent.as_reference() else {
            return 0;
        };
        seen += 1;
        if seen > 64 {
            return 0;
        }
        let Ok(next) = document.get_dictionary(parent_id) else {
            return 0;
        };
        current = next;
    }
}

fn page_box(document: &Document, page_dict: &lopdf::Dictionary) -> Option<(f32, f32)> {
    let mut current = page_dict;
    let mut seen = 0;
    loop {
        for key in [b"CropBox".as_slice(), b"MediaBox".as_slice()] {
            if let Ok(object) = current.get_deref(key, document) {
                if let Ok(array) = object.as_array() {
                    if array.len() == 4 {
                        let mut values = [0.0_f32; 4];
                        let mut valid = true;
                        for (value, operand) in values.iter_mut().zip(array) {
                            match operand.as_float() {
                                Ok(number) => *value = number,
                                Err(_) => {
                                    valid = false;
                                    break;
                                }
                            }
                        }
                        if valid {
                            let width = (values[2] - values[0]).abs();
                            let height = (values[3] - values[1]).abs();
                            if width > 0.0 && height > 0.0 {
                                return Some((width, height));
                            }
                        }
                    }
                }
            }
        }
        let Ok(parent) = current.get(b"Parent") else {
            return None;
        };
        let Ok(parent_id) = parent.as_reference() else {
            return None;
        };
        seen += 1;
        if seen > 64 {
            return None;
        }
        current = document.get_dictionary(parent_id).ok()?;
    }
}

fn extract_image(document: &Document, image_id: ObjectId) -> Option<PreparedPage> {
    let object = document.get_object(image_id).ok()?;
    let stream = object.as_stream().ok()?;
    let dictionary = &stream.dict;
    if dictionary
        .get(b"Subtype")
        .ok()
        .and_then(|value| value.as_name().ok())
        != Some(b"Image".as_slice())
    {
        return None;
    }
    if dictionary.has(b"ImageMask") || dictionary.has(b"SMask") || dictionary.has(b"Mask") {
        return None;
    }

    let filter = single_filter(document, dictionary)?;
    match filter.as_str() {
        "DCTDecode" => extract_dct_image(&stream.content),
        "FlateDecode" => extract_flate_image(document, dictionary, stream),
        _ => None,
    }
}

fn single_filter(document: &Document, dictionary: &lopdf::Dictionary) -> Option<String> {
    let object = dictionary.get_deref(b"Filter", document).ok()?;
    match object {
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        Object::Array(array) if array.len() == 1 => array
            .first()
            .and_then(|item| item.as_name().ok())
            .map(|name| String::from_utf8_lossy(name).into_owned()),
        _ => None,
    }
}

fn extract_dct_image(bytes: &[u8]) -> Option<PreparedPage> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.set_max_decoding_buffer_size(MAX_DECODED_IMAGE_BYTES);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    if info.pixel_format == jpeg_decoder::PixelFormat::CMYK32 {
        return None;
    }
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    let upper_bound = validate_image_dimensions(width, height, 4)?;
    if upper_bound > MAX_DECODED_IMAGE_BYTES {
        return None;
    }
    decoder.decode().ok()?;
    if jpeg_orientation(bytes) != 1 {
        return None;
    }
    Some(PreparedPage {
        media_type: "image/jpeg",
        extension: "jpg",
        width,
        height,
        bytes: bytes.to_vec(),
    })
}

fn extract_flate_image(
    document: &Document,
    dictionary: &lopdf::Dictionary,
    stream: &lopdf::Stream,
) -> Option<PreparedPage> {
    let width = dictionary.get(b"Width").ok()?.as_i64().ok()?;
    let height = dictionary.get(b"Height").ok()?.as_i64().ok()?;
    let bits = dictionary.get(b"BitsPerComponent").ok()?.as_i64().ok()?;
    if bits != 8 || width <= 0 || height <= 0 {
        return None;
    }
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    let color_space = dictionary.get_deref(b"ColorSpace", document).ok()?;
    let channels = color_space_channels(document, color_space)?;
    validate_image_dimensions(width, height, channels)?;

    let decoded = stream
        .decompressed_content_with_limit(MAX_DECODED_IMAGE_BYTES)
        .ok()?;
    let expected = usize::try_from(u64::from(width) * u64::from(height))
        .ok()?
        .checked_mul(usize::from(channels))?;
    if expected != decoded.len() {
        return None;
    }

    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, width, height);
        encoder.set_color(if channels == 1 {
            png::ColorType::Grayscale
        } else {
            png::ColorType::Rgb
        });
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&decoded).ok()?;
        writer.finish().ok()?;
    }
    Some(PreparedPage {
        media_type: "image/png",
        extension: "png",
        width,
        height,
        bytes: output,
    })
}

fn color_space_channels(document: &Document, object: &Object) -> Option<u8> {
    match object {
        Object::Name(name) => match name.as_slice() {
            b"DeviceGray" | b"CalGray" | b"G" => Some(1),
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Some(3),
            _ => None,
        },
        Object::Array(array) => {
            let first = array.first()?.as_name().ok()?;
            match first {
                b"ICCBased" => {
                    let reference = array.get(1)?.as_reference().ok()?;
                    let profile = document.get_object(reference).ok()?.as_stream().ok()?;
                    match profile.dict.get(b"N").ok()?.as_i64().ok()? {
                        1 => Some(1),
                        3 => Some(3),
                        _ => None,
                    }
                }
                b"CalGray" | b"DeviceGray" => Some(1),
                b"CalRGB" | b"DeviceRGB" => Some(3),
                _ => None,
            }
        }
        _ => None,
    }
}

fn validate_image_dimensions(width: u32, height: u32, channels: u8) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return None;
    }
    let pixels = u64::from(width).checked_mul(u64::from(height))?;
    if pixels > MAX_IMAGE_PIXELS {
        return None;
    }
    let bytes = pixels.checked_mul(u64::from(channels))?.try_into().ok()?;
    Some(bytes)
}

fn jpeg_orientation(bytes: &[u8]) -> u8 {
    let Some(tiff) = jpeg_exif_tiff(bytes) else {
        return 1;
    };
    let endian_big = tiff.starts_with(b"MM");
    if !endian_big && !tiff.starts_with(b"II") {
        return 1;
    }
    let read_u16 = |offset: usize| -> Option<u16> {
        let bytes = tiff.get(offset..offset + 2)?;
        Some(if endian_big {
            u16::from_be_bytes([bytes[0], bytes[1]])
        } else {
            u16::from_le_bytes([bytes[0], bytes[1]])
        })
    };
    let read_u32 = |offset: usize| -> Option<u32> {
        let bytes = tiff.get(offset..offset + 4)?;
        Some(if endian_big {
            u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        } else {
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        })
    };
    if read_u16(2) != Some(42) {
        return 1;
    }
    let Some(ifd) = read_u32(4).map(|value| value as usize) else {
        return 1;
    };
    let Some(entries) = read_u16(ifd) else {
        return 1;
    };
    for index in 0..usize::from(entries).min(512) {
        let entry = ifd + 2 + index * 12;
        if read_u16(entry) == Some(0x0112) && read_u16(entry + 2) == Some(3) {
            return read_u16(entry + 8)
                .and_then(|value| u8::try_from(value).ok())
                .filter(|value| (1..=8).contains(value))
                .unwrap_or(1);
        }
    }
    1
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

fn render_page_xhtml(
    title: &str,
    language: &str,
    image_name: &str,
    width: u32,
    height: u32,
) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html class=\"fixed-layout\" xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <meta name=\"viewport\" content=\"width={width}, height={height}\" />\n    <title>{}</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\" />\n  </head>\n  <body class=\"comic-page\">\n    <div class=\"comic-frame\">\n      <img src=\"../images/{}\" alt=\"{}\" />\n    </div>\n  </body>\n</html>\n",
        xml_escape(language),
        xml_escape(title),
        xml_escape(image_name),
        xml_escape(title),
    )
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn source_title(path: &Path) -> String {
    path.file_stem()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Comic")
        .to_owned()
}
