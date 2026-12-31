use crate::cancel::{check_cancel, CancelToken};
use crate::comic_image::{
    has_known_image_signature, prepare_page, MAX_DECODED_IMAGE_BYTES, MAX_DECODER_WORK_BYTES,
    MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS,
};
use crate::errors::{BaegunError, Result};
use crate::language;
use crate::models::{
    BookContributor, BookExtras, BookMetadata, BookSeries, ConvertConfig, ImageAsset, ImageBytes,
    PageProgressionDirection, RenderedBook, RenderedChapter,
};
use quick_xml::encoding::Decoder;
use quick_xml::events::BytesStart;
use quick_xml::events::Event;
use quick_xml::Reader;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path};
use std::sync::Arc;
use zip::result::ZipError;
use zip::ZipArchive;

const MAX_ARCHIVE_ENTRIES: usize = 10_000;
const MAX_PAGES: usize = 2_000;
const MAX_ENTRY_BYTES: u64 = 100 * 1024 * 1024;
const MAX_TOTAL_EXPANDED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_COMPRESSION_RATIO: u64 = 1_000;
const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const SPOOL_THRESHOLD_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug)]
struct EntryDescriptor {
    index: usize,
    path: String,
    kind: EntryKind,
    declared_size: u64,
    compressed_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    ImageCandidate,
    ComicInfo,
    Ignored,
}

#[derive(Debug)]
struct ComicPage {
    source_index: usize,
    source_path: String,
    media_type: &'static str,
    extension: &'static str,
    width: u32,
    height: u32,
    bytes: ImageBytes,
}

#[derive(Debug, Default)]
struct ComicInfo {
    metadata: BookMetadata,
    extras: BookExtras,
    right_to_left: bool,
    pages: Vec<ComicInfoPage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ComicInfoPage {
    image_index: usize,
    deleted: bool,
    front_cover: bool,
}

pub(crate) fn load_cbz(
    cfg: &ConvertConfig,
    cancel: &CancelToken,
) -> Result<(RenderedBook, usize, Vec<String>)> {
    check_cancel(cancel)?;
    if cfg.comic_mode {
        return Err(BaegunError::bad_args(
            "--comic is PDF-only; CBZ files are always rendered as fixed-layout image pages.",
        ));
    }

    let mut file = File::open(&cfg.input_pdf).map_err(|error| {
        BaegunError::bad_args(format!(
            "Failed opening CBZ '{}': {error}",
            cfg.input_pdf.display()
        ))
    })?;
    let source_hash = hash_source(&mut file)?;
    file.seek(SeekFrom::Start(0)).map_err(|error| {
        BaegunError::internal(format!(
            "Failed rewinding CBZ source after hashing: {error}"
        ))
    })?;
    let mut archive = ZipArchive::new(file).map_err(|error| {
        BaegunError::bad_args(format!(
            "Invalid CBZ ZIP archive '{}': {error}. The file may be incomplete or not a ZIP archive.",
            cfg.input_pdf.display()
        ))
    })?;

    let descriptors = inspect_archive(&mut archive, cancel)?;
    let candidate_bytes = descriptors
        .iter()
        .filter(|descriptor| descriptor.kind == EntryKind::ImageCandidate)
        .try_fold(0_u64, |total, descriptor| {
            total.checked_add(descriptor.declared_size)
        })
        .unwrap_or(u64::MAX);
    let use_spool = candidate_bytes > SPOOL_THRESHOLD_BYTES;
    let spool = if use_spool {
        Some(Arc::new(tempfile::NamedTempFile::new().map_err(
            |error| {
                BaegunError::internal(format!("Failed creating temporary CBZ page spool: {error}"))
            },
        )?))
    } else {
        None
    };
    let mut spool_writer = match spool.as_ref() {
        Some(file) => Some(file.reopen().map_err(|error| {
            BaegunError::internal(format!("Failed opening temporary CBZ page spool: {error}"))
        })?),
        None => None,
    };
    let mut spool_offset = 0_u64;
    let mut comic_info = ComicInfo::default();
    let mut pages = Vec::new();
    let mut conversions = Vec::<((&'static str, &'static str), usize)>::new();
    let mut rotated_pages = Vec::new();
    let mut damaged_pages = Vec::<(String, String)>::new();
    let mut unsupported_pages = Vec::<String>::new();
    let mut damaged_comic_info = None;
    let mut left_out = Vec::<(String, usize)>::new();
    let mut total_expanded = 0_u64;

    for descriptor in descriptors {
        check_cancel(cancel)?;
        let bytes = match read_entry(&mut archive, &descriptor, &mut total_expanded) {
            Ok(bytes) => bytes,
            Err(ReadEntryError::Fatal(error)) => return Err(error),
            Err(ReadEntryError::Damaged(reason)) => {
                if descriptor.kind == EntryKind::ComicInfo {
                    damaged_comic_info = Some(reason);
                } else if descriptor.kind == EntryKind::ImageCandidate
                    && (has_image_extension(&descriptor.path)
                        || has_other_image_extension(&descriptor.path))
                {
                    left_out.push((descriptor.path.clone(), descriptor.index));
                    damaged_pages.push((descriptor.path, reason));
                }
                continue;
            }
        };
        match descriptor.kind {
            EntryKind::ComicInfo => comic_info = parse_comic_info(&bytes)?,
            EntryKind::Ignored => {}
            EntryKind::ImageCandidate => {
                let known_signature = has_known_image_signature(&bytes);
                match prepare_page(bytes) {
                    Ok(image) => {
                        if pages.len() >= MAX_PAGES {
                            return Err(BaegunError::bad_args(format!(
                                "CBZ archive has more than {MAX_PAGES} image pages."
                            )));
                        }
                        if let Some(conversion) = image.conversion {
                            if let Some((_, count)) =
                                conversions.iter_mut().find(|(kind, _)| *kind == conversion)
                            {
                                *count += 1;
                            } else {
                                conversions.push((conversion, 1));
                            }
                        }
                        if image.rotated {
                            rotated_pages.push(descriptor.path.clone());
                        }
                        let stored = match (spool.as_ref(), spool_writer.as_mut()) {
                            (Some(spool), Some(writer)) => {
                                writer.write_all(&image.bytes).map_err(|error| {
                                    BaegunError::internal(format!(
                                        "Failed spooling CBZ page '{}': {error}",
                                        descriptor.path
                                    ))
                                })?;
                                let offset = spool_offset;
                                let length = image.bytes.len() as u64;
                                spool_offset = spool_offset.checked_add(length).ok_or_else(|| {
                                    BaegunError::internal("CBZ page spool size overflowed.")
                                })?;
                                ImageBytes::Spooled {
                                    file: Arc::clone(spool),
                                    offset,
                                    length,
                                }
                            }
                            _ => ImageBytes::Memory(image.bytes),
                        };
                        pages.push(ComicPage {
                            source_index: descriptor.index,
                            source_path: descriptor.path,
                            media_type: image.media_type,
                            extension: image.extension,
                            width: image.width,
                            height: image.height,
                            bytes: stored,
                        });
                    }
                    Err(reason) if has_image_extension(&descriptor.path) || known_signature => {
                        left_out.push((descriptor.path.clone(), descriptor.index));
                        damaged_pages.push((descriptor.path, reason));
                    }
                    Err(_reason) if has_other_image_extension(&descriptor.path) => {
                        left_out.push((descriptor.path.clone(), descriptor.index));
                        unsupported_pages.push(descriptor.path);
                    }
                    Err(_) => {}
                }
            }
        }
    }
    drop(spool_writer);

    let mut warnings = Vec::new();
    for ((from, to), count) in conversions {
        let (subject, verb) = if count == 1 {
            (format!("1 {from} page"), "was")
        } else {
            (format!("{count} {from} pages"), "were")
        };
        warnings.push(format!("{subject} {verb} converted to {to}."));
    }
    if !rotated_pages.is_empty() {
        let (subject, verb) = if rotated_pages.len() == 1 {
            ("CBZ page", "was")
        } else {
            ("CBZ pages", "were")
        };
        warnings.push(format!(
            "{subject} {verb} rotated upright from EXIF orientation: {}.",
            limited_name_list(&rotated_pages)
        ));
    }
    if damaged_pages.len() == 1 {
        let (path, reason) = &damaged_pages[0];
        warnings.push(format!(
            "Page '{path}' was left out because it is damaged: {}.",
            damage_reason(reason)
        ));
    } else if damaged_pages.len() > 1 {
        let names = damaged_pages
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        warnings.push(format!(
            "{} pages were left out because they are damaged: {}.",
            damaged_pages.len(),
            limited_name_list(&names)
        ));
    }
    if unsupported_pages.len() == 1 {
        warnings.push(format!(
            "Page '{}' was left out because its format is not supported.",
            unsupported_pages[0]
        ));
    } else if unsupported_pages.len() > 1 {
        warnings.push(format!(
            "{} pages were left out because their format is not supported: {}.",
            unsupported_pages.len(),
            limited_name_list(&unsupported_pages)
        ));
    }
    if let Some(reason) = damaged_comic_info {
        warnings.push(format!(
            "ComicInfo.xml was not used because it is damaged: {}.",
            damage_reason(&reason)
        ));
    }

    if pages.is_empty() {
        if warnings.is_empty() {
            return Err(BaegunError::bad_args(
                "No page of this comic could be read. The archive contains no JPEG, PNG, GIF, WebP, or BMP pages.",
            ));
        }
        return Err(BaegunError::bad_args(format!(
            "No page of this comic could be read. {}",
            warnings.join(" ")
        )));
    }

    pages.sort_by(|left, right| {
        natural_path_cmp(&left.source_path, &right.source_path)
            .then_with(|| left.source_index.cmp(&right.source_index))
    });

    let (pages, cover_page) = apply_comic_info_pages(pages, &left_out, &comic_info.pages);
    if pages.is_empty() {
        return Err(BaegunError::bad_args(
            "ComicInfo.xml marks every CBZ image page as deleted.",
        ));
    }
    check_cancel(cancel)?;
    let page_count = pages.len();
    let mut rendered = render_book(cfg, comic_info, pages, cover_page, source_hash);
    rendered.warnings = warnings.clone();
    Ok((rendered, page_count, warnings))
}

fn inspect_archive(
    archive: &mut ZipArchive<File>,
    cancel: &CancelToken,
) -> Result<Vec<EntryDescriptor>> {
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(BaegunError::bad_args(format!(
            "CBZ archive has {} entries; limit is {MAX_ARCHIVE_ENTRIES}.",
            archive.len()
        )));
    }

    let mut descriptors = Vec::new();
    let mut root_comic_info_seen = false;
    let mut declared_total_expanded = 0_u64;

    for index in 0..archive.len() {
        check_cancel(cancel)?;
        let entry = archive
            .by_index(index)
            .map_err(|error| map_entry_error(index, error))?;
        let raw_name = entry.name().to_owned();
        if unsafe_raw_name(&raw_name) {
            return Err(BaegunError::bad_args(format!(
                "Unsafe CBZ entry path '{raw_name}'."
            )));
        }
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| BaegunError::bad_args(format!("Unsafe CBZ entry path '{raw_name}'.")))?;

        validate_entry_type(&entry, &raw_name)?;
        if entry.is_dir() {
            continue;
        }

        if entry.size() > MAX_ENTRY_BYTES {
            return Err(BaegunError::bad_args(format!(
                "CBZ entry '{raw_name}' expands to {} bytes; per-entry limit is {MAX_ENTRY_BYTES} bytes.",
                entry.size()
            )));
        }
        declared_total_expanded = declared_total_expanded
            .checked_add(entry.size())
            .ok_or_else(|| BaegunError::bad_args("CBZ declared expanded size overflowed."))?;
        if declared_total_expanded > MAX_TOTAL_EXPANDED_BYTES {
            return Err(BaegunError::bad_args(format!(
                "CBZ metadata declares more than {MAX_TOTAL_EXPANDED_BYTES} expanded bytes."
            )));
        }
        if exceeds_compression_ratio(entry.size(), entry.compressed_size()) {
            return Err(BaegunError::bad_args(format!(
                "CBZ entry '{raw_name}' exceeds the {MAX_COMPRESSION_RATIO}:1 compression-ratio limit."
            )));
        }

        let path = normalized_relative_path(enclosed)?;
        let kind = if should_ignore(&path) {
            EntryKind::Ignored
        } else if path.eq_ignore_ascii_case("ComicInfo.xml") {
            if root_comic_info_seen {
                return Err(BaegunError::bad_args(
                    "CBZ archive contains duplicate root ComicInfo.xml entries.",
                ));
            }
            root_comic_info_seen = true;
            if entry.size() > MAX_COMIC_INFO_BYTES {
                return Err(BaegunError::bad_args(format!(
                    "ComicInfo.xml exceeds the {MAX_COMIC_INFO_BYTES}-byte limit."
                )));
            }
            EntryKind::ComicInfo
        } else {
            EntryKind::ImageCandidate
        };

        descriptors.push(EntryDescriptor {
            index,
            path,
            kind,
            declared_size: entry.size(),
            compressed_size: entry.compressed_size(),
        });
    }

    Ok(descriptors)
}

fn unsafe_raw_name(name: &str) -> bool {
    let normalized = name.replace('\\', "/");
    normalized.starts_with('/')
        || normalized
            .as_bytes()
            .get(1)
            .is_some_and(|value| *value == b':')
        || normalized
            .split('/')
            .any(|component| component == ".." || component.contains('\0'))
}

fn validate_entry_type(entry: &zip::read::ZipFile<'_>, name: &str) -> Result<()> {
    let Some(mode) = entry.unix_mode() else {
        return Ok(());
    };
    let file_type = mode & 0o170000;
    if file_type == 0 || file_type == 0o100000 || (file_type == 0o040000 && entry.is_dir()) {
        return Ok(());
    }
    let description = if file_type == 0o120000 {
        "symbolic link"
    } else {
        "non-regular file"
    };
    Err(BaegunError::bad_args(format!(
        "CBZ entry '{name}' is a {description}; only regular files and directories are allowed."
    )))
}

fn normalized_relative_path(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => parts.push(value.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => {
                return Err(BaegunError::bad_args(format!(
                    "Unsafe CBZ entry path '{}'.",
                    path.display()
                )))
            }
        }
    }
    if parts.is_empty() {
        return Err(BaegunError::bad_args("CBZ entry has an empty path."));
    }
    Ok(parts.join("/"))
}

fn should_ignore(path: &str) -> bool {
    let components = path.split('/').collect::<Vec<_>>();
    components.iter().any(|component| {
        component.eq_ignore_ascii_case("__MACOSX")
            || component.eq_ignore_ascii_case(".DS_Store")
            || component.eq_ignore_ascii_case("Thumbs.db")
            || component.starts_with("._")
    })
}

fn has_image_extension(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("jpg")
                || extension.eq_ignore_ascii_case("jpeg")
                || extension.eq_ignore_ascii_case("png")
                || extension.eq_ignore_ascii_case("gif")
                || extension.eq_ignore_ascii_case("webp")
                || extension.eq_ignore_ascii_case("bmp")
        })
}

fn limited_name_list(names: &[String]) -> String {
    let shown = names
        .iter()
        .take(5)
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>();
    let mut text = shown.join(", ");
    if names.len() > shown.len() {
        text.push_str(&format!(" and {} more", names.len() - shown.len()));
    }
    text
}

fn has_other_image_extension(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| {
            [
                "tif", "tiff", "avif", "heic", "heif", "jxl", "jp2", "j2k", "tga", "dds", "psd",
                "ico", "svg",
            ]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

fn damage_reason(reason: &str) -> &str {
    let reason = reason.trim().trim_end_matches('.').trim();
    if reason.is_empty() {
        "the data is unreadable"
    } else {
        reason
    }
}

enum ReadEntryError {
    Fatal(BaegunError),
    Damaged(String),
}

impl From<BaegunError> for ReadEntryError {
    fn from(error: BaegunError) -> Self {
        Self::Fatal(error)
    }
}

fn read_entry(
    archive: &mut ZipArchive<File>,
    descriptor: &EntryDescriptor,
    total_expanded: &mut u64,
) -> std::result::Result<Vec<u8>, ReadEntryError> {
    let entry = archive
        .by_index(descriptor.index)
        .map_err(|error| map_named_entry_error(&descriptor.path, error))?;
    let mut entry = entry.take(observed_read_limit(descriptor, *total_expanded));
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; READ_BUFFER_BYTES];
    let mut entry_expanded = 0_u64;
    loop {
        let read = match entry.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if descriptor.kind == EntryKind::ImageCandidate => {
                return Err(ReadEntryError::Damaged(error.to_string()));
            }
            Err(error) => {
                return Err(ReadEntryError::Fatal(BaegunError::bad_args(format!(
                    "Failed reading CBZ entry '{}': {error}",
                    descriptor.path
                ))));
            }
        };
        if read == 0 {
            break;
        }
        entry_expanded = entry_expanded.checked_add(read as u64).ok_or_else(|| {
            BaegunError::bad_args(format!(
                "CBZ entry '{}' expanded size overflowed.",
                descriptor.path
            ))
        })?;
        *total_expanded = total_expanded
            .checked_add(read as u64)
            .ok_or_else(|| BaegunError::bad_args("CBZ total expanded size overflowed."))?;
        validate_observed_limits(
            &descriptor.path,
            entry_expanded,
            *total_expanded,
            descriptor.compressed_size,
        )?;
        if descriptor.kind == EntryKind::ComicInfo && entry_expanded > MAX_COMIC_INFO_BYTES {
            return Err(BaegunError::bad_args(format!(
                "ComicInfo.xml exceeds the {MAX_COMIC_INFO_BYTES}-byte limit while reading."
            ))
            .into());
        }
        if descriptor.kind != EntryKind::Ignored {
            bytes.extend_from_slice(&buffer[..read]);
        }
    }
    if entry_expanded != descriptor.declared_size {
        let reason = format!(
            "compressed data ended after {entry_expanded} bytes, but ZIP metadata declares {} bytes",
            descriptor.declared_size
        );
        return if descriptor.kind == EntryKind::ImageCandidate {
            Err(ReadEntryError::Damaged(reason))
        } else {
            Err(ReadEntryError::Fatal(BaegunError::bad_args(format!(
                "CBZ entry '{}' {reason}.",
                descriptor.path
            ))))
        };
    }
    Ok(bytes)
}

fn observed_read_limit(descriptor: &EntryDescriptor, total_expanded: u64) -> u64 {
    let ratio_limit = descriptor
        .compressed_size
        .saturating_mul(MAX_COMPRESSION_RATIO);
    let total_remaining = MAX_TOTAL_EXPANDED_BYTES.saturating_sub(total_expanded);
    let kind_limit = if descriptor.kind == EntryKind::ComicInfo {
        MAX_COMIC_INFO_BYTES
    } else {
        MAX_ENTRY_BYTES
    };
    kind_limit
        .min(MAX_ENTRY_BYTES)
        .min(total_remaining)
        .min(ratio_limit)
        .saturating_add(1)
}

fn validate_observed_limits(
    path: &str,
    entry_expanded: u64,
    total_expanded: u64,
    compressed_size: u64,
) -> Result<()> {
    if entry_expanded > MAX_ENTRY_BYTES {
        return Err(BaegunError::bad_args(format!(
            "CBZ entry '{path}' exceeds the {MAX_ENTRY_BYTES}-byte expanded limit while reading."
        )));
    }
    if total_expanded > MAX_TOTAL_EXPANDED_BYTES {
        return Err(BaegunError::bad_args(format!(
            "CBZ entries exceed the {MAX_TOTAL_EXPANDED_BYTES}-byte total expanded limit while reading."
        )));
    }
    if exceeds_compression_ratio(entry_expanded, compressed_size) {
        return Err(BaegunError::bad_args(format!(
            "CBZ entry '{path}' exceeds the {MAX_COMPRESSION_RATIO}:1 compression-ratio limit while reading."
        )));
    }
    Ok(())
}

fn exceeds_compression_ratio(expanded_size: u64, compressed_size: u64) -> bool {
    expanded_size > 0
        && (compressed_size == 0
            || u128::from(expanded_size)
                > u128::from(compressed_size) * u128::from(MAX_COMPRESSION_RATIO))
}

fn hash_source(file: &mut File) -> Result<String> {
    let mut reader = BufReader::with_capacity(READ_BUFFER_BYTES, file);
    let mut buffer = [0_u8; READ_BUFFER_BYTES];
    let mut hasher = Sha256::new();
    loop {
        let read = reader.read(&mut buffer).map_err(|error| {
            BaegunError::internal(format!("Failed hashing CBZ source bytes: {error}"))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn map_entry_error(index: usize, error: ZipError) -> BaegunError {
    let message = error.to_string();
    if message.contains("Password required") || message.contains("password") {
        BaegunError::bad_args(format!(
            "CBZ entry #{index} is encrypted; encrypted archives are not supported."
        ))
    } else {
        BaegunError::bad_args(format!("Failed inspecting CBZ entry #{index}: {error}"))
    }
}

fn map_named_entry_error(name: &str, error: ZipError) -> BaegunError {
    let message = error.to_string();
    if message.contains("Password required") || message.contains("password") {
        BaegunError::bad_args(format!(
            "CBZ entry '{name}' is encrypted; encrypted archives are not supported."
        ))
    } else {
        BaegunError::bad_args(format!("Failed opening CBZ entry '{name}': {error}"))
    }
}

pub(crate) fn inspect_image(
    bytes: &[u8],
) -> std::result::Result<(&'static str, &'static str, u32, u32), String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (width, height) = inspect_png(bytes)?;
        return Ok(("image/png", "png", width, height));
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let (width, height) = inspect_jpeg(bytes)?;
        return Ok(("image/jpeg", "jpg", width, height));
    }
    Err("content is not JPEG or PNG".to_string())
}

fn inspect_png(bytes: &[u8]) -> std::result::Result<(u32, u32), String> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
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
    Ok((width, height))
}

fn inspect_jpeg(bytes: &[u8]) -> std::result::Result<(u32, u32), String> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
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
    decoder
        .decode()
        .map_err(|error| format!("JPEG decoder rejected image data: {error}"))?;
    Ok((width, height))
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

fn parse_comic_info(bytes: &[u8]) -> Result<ComicInfo> {
    if bytes.len() as u64 > MAX_COMIC_INFO_BYTES {
        return Err(BaegunError::bad_args(format!(
            "ComicInfo.xml exceeds the {MAX_COMIC_INFO_BYTES}-byte limit."
        )));
    }

    let mut reader = Reader::from_reader(bytes);
    let mut element_stack = Vec::<String>::new();
    let mut values = std::collections::HashMap::<String, String>::new();
    let mut page_index = 0_usize;
    let mut pages = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                let name = String::from_utf8_lossy(start.name().as_ref()).into_owned();
                if name.eq_ignore_ascii_case("Page") {
                    pages.push(parse_page_attributes(&start, reader.decoder(), page_index)?);
                    page_index += 1;
                }
                element_stack.push(name);
            }
            Ok(Event::Empty(start)) => {
                if start.name().as_ref().eq_ignore_ascii_case(b"Page") {
                    pages.push(parse_page_attributes(&start, reader.decoder(), page_index)?);
                    page_index += 1;
                }
            }
            Ok(Event::Text(text)) => {
                if let Some(element) = element_stack.last() {
                    let value = text.decode().map_err(|error| {
                        BaegunError::bad_args(format!("Invalid ComicInfo.xml text: {error}"))
                    })?;
                    values.entry(element.clone()).or_default().push_str(&value);
                }
            }
            Ok(Event::CData(text)) => {
                if let Some(element) = element_stack.last() {
                    let value = text.decode().map_err(|error| {
                        BaegunError::bad_args(format!("Invalid ComicInfo.xml CDATA: {error}"))
                    })?;
                    values.entry(element.clone()).or_default().push_str(&value);
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                if let Some(element) = element_stack.last() {
                    let value = resolve_xml_reference(&reference)?;
                    values.entry(element.clone()).or_default().push_str(&value);
                }
            }
            Ok(Event::End(_)) => {
                element_stack.pop();
            }
            Ok(Event::DocType(_)) => {
                return Err(BaegunError::bad_args(
                    "ComicInfo.xml DTDs and external entities are not allowed.",
                ))
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => {
                return Err(BaegunError::bad_args(format!(
                    "Invalid ComicInfo.xml: {error}"
                )))
            }
        }
    }

    let get = |name: &str| {
        values
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let right_to_left =
        get("Manga").is_some_and(|value| value.trim().eq_ignore_ascii_case("YesAndRightToLeft"));

    let mut subjects = Vec::new();
    for key in ["Genre", "Tags"] {
        if let Some(value) = get(key) {
            for subject in value
                .split([',', ';'])
                .map(str::trim)
                .filter(|subject| !subject.is_empty())
            {
                if !subjects
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(subject))
                {
                    subjects.push(subject.to_owned());
                }
            }
        }
    }

    let series = get("Series").map(|name| BookSeries {
        name,
        position: get("Number").filter(|value| value.parse::<f64>().is_ok()),
        volume: get("Volume").filter(|value| value.parse::<f64>().is_ok()),
    });

    let mut contributors = Vec::new();
    for (field, role) in [
        ("Penciller", "ill"),
        ("Inker", "ill"),
        ("Colorist", "clr"),
        ("Letterer", "ill"),
        ("CoverArtist", "ill"),
        ("Editor", "edt"),
        ("Translator", "trl"),
    ] {
        let Some(value) = get(field) else {
            continue;
        };
        for name in value
            .split([',', ';'])
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if !contributors
                .iter()
                .any(|existing: &BookContributor| existing.name == name && existing.role == role)
            {
                contributors.push(BookContributor {
                    name: name.to_owned(),
                    role,
                });
            }
        }
    }

    let mut identifiers = Vec::new();
    if let Some(gtin) = get("GTIN") {
        let cleaned = gtin
            .chars()
            .filter(|character| !character.is_whitespace() && *character != '-')
            .collect::<String>();
        if (8..=14).contains(&cleaned.len())
            && cleaned.chars().all(|character| character.is_ascii_digit())
        {
            identifiers.push(format!("urn:gtin:{cleaned}"));
        }
    }
    if let Some(isbn) = get("ISBN") {
        let cleaned = isbn
            .chars()
            .filter(|character| !character.is_whitespace() && *character != '-')
            .collect::<String>();
        if (cleaned.len() == 10 || cleaned.len() == 13)
            && cleaned
                .chars()
                .all(|character| character.is_ascii_digit() || character == 'X' || character == 'x')
        {
            identifiers.push(format!("urn:isbn:{}", cleaned.to_ascii_uppercase()));
        }
    }

    let source_url = get("Web").filter(|url| {
        (url.starts_with("http://") || url.starts_with("https://"))
            && url.len() <= 2048
            && !url
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
    });

    Ok(ComicInfo {
        metadata: BookMetadata {
            title: get("Title"),
            author: get("Writer"),
            language: get("LanguageISO"),
            publisher: get("Publisher").or_else(|| get("Imprint")),
            description: get("Summary"),
            subjects,
            year: None,
            isbn: None,
        },
        extras: BookExtras {
            series,
            contributors,
            date: comic_info_date(
                get("Year").as_deref(),
                get("Month").as_deref(),
                get("Day").as_deref(),
            ),
            source_url,
            identifiers,
            page_groups: Vec::new(),
        },
        right_to_left,
        pages,
    })
}

fn comic_info_date(year: Option<&str>, month: Option<&str>, day: Option<&str>) -> Option<String> {
    let year = year?.trim().parse::<i32>().ok()?;
    if !(1000..=9999).contains(&year) {
        return None;
    }
    let month = month
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| (1..=12).contains(value));
    let Some(month) = month else {
        return Some(format!("{year:04}"));
    };
    let day = day
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| (1..=31).contains(value));
    if let Some(day) = day {
        if let Some(date) = chrono::NaiveDate::from_ymd_opt(year, month, day) {
            return Some(date.format("%Y-%m-%d").to_string());
        }
    }
    Some(format!("{year:04}-{month:02}"))
}

fn resolve_xml_reference(reference: &quick_xml::events::BytesRef<'_>) -> Result<String> {
    if let Some(value) = reference.resolve_char_ref().map_err(|error| {
        BaegunError::bad_args(format!(
            "Invalid ComicInfo.xml character reference: {error}"
        ))
    })? {
        return Ok(value.to_string());
    }
    let name = reference.decode().map_err(|error| {
        BaegunError::bad_args(format!("Invalid ComicInfo.xml entity reference: {error}"))
    })?;
    match name.as_ref() {
        "amp" => Ok("&".to_string()),
        "lt" => Ok("<".to_string()),
        "gt" => Ok(">".to_string()),
        "apos" => Ok("'".to_string()),
        "quot" => Ok("\"".to_string()),
        _ => Err(BaegunError::bad_args(format!(
            "ComicInfo.xml entity '&{name};' is not allowed."
        ))),
    }
}

fn parse_page_attributes(
    start: &BytesStart<'_>,
    decoder: Decoder,
    fallback_index: usize,
) -> Result<ComicInfoPage> {
    let mut page_type = None;
    let mut image = None;
    for attribute in start.attributes().with_checks(true) {
        let attribute = attribute.map_err(|error| {
            BaegunError::bad_args(format!("Invalid ComicInfo.xml attribute: {error}"))
        })?;
        let key = String::from_utf8_lossy(attribute.key.as_ref());
        let value = attribute
            .decode_and_unescape_value(decoder)
            .map_err(|error| {
                BaegunError::bad_args(format!("Invalid ComicInfo.xml attribute value: {error}"))
            })?
            .into_owned();
        if key.eq_ignore_ascii_case("Type") {
            page_type = Some(value);
        } else if key.eq_ignore_ascii_case("Image") {
            image = value.parse::<usize>().ok();
        }
    }
    let mut deleted = false;
    let mut front_cover = false;
    if let Some(page_type) = page_type {
        for token in page_type.split(|character: char| {
            character.is_ascii_whitespace() || matches!(character, ',' | ';' | '|')
        }) {
            if token.eq_ignore_ascii_case("Deleted") {
                deleted = true;
            } else if token.eq_ignore_ascii_case("FrontCover") {
                front_cover = true;
            }
        }
    }
    Ok(ComicInfoPage {
        image_index: image.unwrap_or(fallback_index),
        deleted,
        front_cover,
    })
}

/// Drops the pages that ComicInfo.xml marks as deleted and finds the front
/// cover. ComicInfo.xml counts every picture of the archive in reading order,
/// so the pictures that were left out are counted as well.
fn apply_comic_info_pages(
    pages: Vec<ComicPage>,
    left_out: &[(String, usize)],
    metadata_pages: &[ComicInfoPage],
) -> (Vec<ComicPage>, usize) {
    let mut pictures = pages
        .iter()
        .map(|page| (page.source_path.as_str(), page.source_index))
        .chain(left_out.iter().map(|(path, index)| (path.as_str(), *index)))
        .collect::<Vec<_>>();
    pictures.sort_by(|left, right| {
        natural_path_cmp(left.0, right.0).then_with(|| left.1.cmp(&right.1))
    });
    let numbers = pictures
        .iter()
        .enumerate()
        .map(|(number, (_, source_index))| (*source_index, number))
        .collect::<std::collections::HashMap<_, _>>();
    let deleted = metadata_pages
        .iter()
        .filter(|page| page.deleted)
        .map(|page| page.image_index)
        .collect::<std::collections::HashSet<_>>();
    let cover_index = metadata_pages
        .iter()
        .find(|page| page.front_cover && !deleted.contains(&page.image_index))
        .map(|page| page.image_index);
    let mut retained = Vec::with_capacity(pages.len().saturating_sub(deleted.len()));
    let mut remapped_cover = None;
    for page in pages {
        let number = numbers[&page.source_index];
        if deleted.contains(&number) {
            continue;
        }
        if cover_index == Some(number) {
            remapped_cover = Some(retained.len());
        }
        retained.push(page);
    }
    (retained, remapped_cover.unwrap_or(0))
}

fn render_book(
    cfg: &ConvertConfig,
    comic_info: ComicInfo,
    pages: Vec<ComicPage>,
    cover_page: usize,
    source_hash: String,
) -> RenderedBook {
    let ComicInfo {
        metadata,
        mut extras,
        right_to_left,
        ..
    } = comic_info;
    extras.page_groups = pages
        .iter()
        .map(|page| page_group(&page.source_path))
        .collect();
    let language = language::resolve(&cfg.language, metadata.language.as_deref());
    let title = cfg
        .title
        .clone()
        .or(metadata.title)
        .unwrap_or_else(|| source_title(&cfg.input_pdf));
    let author = cfg.author.clone().or(metadata.author);
    let publisher = cfg.publisher.clone().or(metadata.publisher);
    let description = metadata.description;
    let mut chapters = Vec::with_capacity(pages.len());
    let mut images = Vec::with_capacity(pages.len());
    let mut cover_image = None;

    for (index, page) in pages.into_iter().enumerate() {
        let number = index + 1;
        let image_name = format!("page-{number:04}.{}", page.extension);
        let chapter_name = format!("page-{number:04}.xhtml");
        let page_title = format!("Page {number}");
        if index == cover_page {
            cover_image = Some(image_name.clone());
        }
        chapters.push(RenderedChapter {
            id: format!("page-{number:04}"),
            title: page_title.clone(),
            file_name: chapter_name,
            markdown: String::new(),
            xhtml: render_page_xhtml(&page_title, &language, &image_name, page.width, page.height),
        });
        images.push(ImageAsset {
            file_name: image_name,
            media_type: page.media_type.to_string(),
            bytes: page.bytes,
        });
    }

    RenderedBook {
        title,
        author,
        language,
        publisher,
        description,
        subjects: metadata.subjects,
        year: None,
        isbn: None,
        source_hash,
        chapters,
        images,
        cover_image,
        fixed_layout: true,
        page_progression_direction: if right_to_left {
            PageProgressionDirection::RightToLeft
        } else {
            PageProgressionDirection::LeftToRight
        },
        warnings: Vec::new(),
        extras,
    }
}

fn page_group(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(directory, _)| directory.to_owned())
        .unwrap_or_default()
}

fn render_page_xhtml(
    title: &str,
    language: &str,
    image_name: &str,
    width: u32,
    height: u32,
) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html class=\"fixed-layout\" xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{}\" lang=\"{}\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <meta name=\"viewport\" content=\"width={width}, height={height}\" />\n    <title>{}</title>\n    <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\" />\n  </head>\n  <body class=\"comic-page\">\n    <div class=\"comic-frame\">\n      <img src=\"../images/{}\" alt=\"{}\" />\n    </div>\n  </body>\n</html>\n",
        xml_escape(language),
        xml_escape(language),
        xml_escape(title),
        xml_escape(image_name),
        xml_escape(title),
    )
}

fn source_title(path: &Path) -> String {
    path.file_stem()
        .and_then(|value| value.to_str())
        .map(|value| {
            value
                .replace('_', " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Comic".to_string())
}

fn natural_path_cmp(left: &str, right: &str) -> Ordering {
    let left_components = left.split('/').collect::<Vec<_>>();
    let right_components = right.split('/').collect::<Vec<_>>();
    for (left_component, right_component) in left_components.iter().zip(&right_components) {
        let ordering = natural_component_cmp(left_component, right_component);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left_components.len().cmp(&right_components.len())
}

fn natural_component_cmp(left: &str, right: &str) -> Ordering {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    let mut left_index = 0;
    let mut right_index = 0;

    while left_index < left_bytes.len() && right_index < right_bytes.len() {
        if left_bytes[left_index].is_ascii_digit() && right_bytes[right_index].is_ascii_digit() {
            let left_end = digit_end(left_bytes, left_index);
            let right_end = digit_end(right_bytes, right_index);
            let left_digits = &left[left_index..left_end];
            let right_digits = &right[right_index..right_end];
            let left_trimmed = left_digits.trim_start_matches('0');
            let right_trimmed = right_digits.trim_start_matches('0');
            let left_number = if left_trimmed.is_empty() {
                "0"
            } else {
                left_trimmed
            };
            let right_number = if right_trimmed.is_empty() {
                "0"
            } else {
                right_trimmed
            };
            let ordering = left_number
                .len()
                .cmp(&right_number.len())
                .then_with(|| left_number.cmp(right_number))
                .then_with(|| left_digits.len().cmp(&right_digits.len()));
            if ordering != Ordering::Equal {
                return ordering;
            }
            left_index = left_end;
            right_index = right_end;
            continue;
        }

        let ordering = left_bytes[left_index]
            .to_ascii_lowercase()
            .cmp(&right_bytes[right_index].to_ascii_lowercase());
        if ordering != Ordering::Equal {
            return ordering;
        }
        left_index += 1;
        right_index += 1;
    }

    left_bytes
        .len()
        .cmp(&right_bytes.len())
        .then_with(|| left.cmp(right))
}

fn digit_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    end
}

fn xml_escape(input: &str) -> String {
    crate::sanitize::escape_xml_attribute(input)
}

#[cfg(test)]
mod tests {
    use super::{
        apply_comic_info_pages, limited_name_list, natural_path_cmp, parse_comic_info,
        validate_observed_limits, ComicPage, MAX_COMPRESSION_RATIO,
    };
    use crate::models::ImageBytes;
    use std::cmp::Ordering;

    #[test]
    fn natural_sort_orders_numbers_and_nested_components() {
        let mut paths = vec![
            "chapter10/1.png",
            "chapter2/10.png",
            "chapter2/2.png",
            "chapter2/1.png",
        ];
        paths.sort_by(|left, right| natural_path_cmp(left, right));
        assert_eq!(
            paths,
            vec![
                "chapter2/1.png",
                "chapter2/2.png",
                "chapter2/10.png",
                "chapter10/1.png"
            ]
        );
    }

    #[test]
    fn natural_sort_has_deterministic_case_ties() {
        assert_eq!(natural_path_cmp("Page1.png", "page1.png"), Ordering::Less);
        assert_eq!(natural_path_cmp("page1.png", "page01.png"), Ordering::Less);
    }

    #[test]
    fn comic_info_parses_metadata_direction_and_cover() {
        let xml = br#"<ComicInfo><Title>A &amp; B</Title><Writer>A Writer</Writer><Publisher>A Press</Publisher><Summary><![CDATA[One < two]]></Summary><LanguageISO>ja</LanguageISO><Manga>YesAndRightToLeft</Manga><Pages><Page Image="0" Type="Story"/><Page Image="1" Type="FrontCover"/></Pages></ComicInfo>"#;
        let parsed = parse_comic_info(xml).expect("ComicInfo should parse");
        assert_eq!(parsed.metadata.title.as_deref(), Some("A & B"));
        assert_eq!(parsed.metadata.author.as_deref(), Some("A Writer"));
        assert_eq!(parsed.metadata.description.as_deref(), Some("One < two"));
        assert_eq!(parsed.metadata.language.as_deref(), Some("ja"));
        assert!(parsed.right_to_left);
        assert!(parsed.pages[1].front_cover);
    }

    #[test]
    fn comic_info_plain_manga_is_ltr_and_deleted_cover_is_remapped() {
        let xml = br#"<ComicInfo><Manga>Yes</Manga><Pages><Page Image="0" Type="Story, Deleted"/><Page Image="1" Type="Story"/><Page Image="2" Type="Story; FrontCover"/></Pages></ComicInfo>"#;
        let parsed = parse_comic_info(xml).expect("ComicInfo should parse");
        assert!(!parsed.right_to_left);
        assert!(parsed.pages[0].deleted);
        assert!(parsed.pages[2].front_cover);

        let pages = (0..3).map(dummy_page).collect();
        let (pages, cover) = apply_comic_info_pages(pages, &[], &parsed.pages);
        assert_eq!(pages.len(), 2);
        assert!(matches!(&pages[0].bytes, ImageBytes::Memory(bytes) if bytes == &[1]));
        assert!(matches!(&pages[1].bytes, ImageBytes::Memory(bytes) if bytes == &[2]));
        assert_eq!(cover, 1);
    }

    #[test]
    fn comic_info_numbers_count_pictures_that_were_left_out() {
        let xml = br#"<ComicInfo><Pages><Page Image="0"/><Page Image="1"/><Page Image="2" Type="Deleted"/><Page Image="3" Type="FrontCover"/></Pages></ComicInfo>"#;
        let parsed = parse_comic_info(xml).expect("ComicInfo should parse");
        let mut pages = (0..4).map(dummy_page).collect::<Vec<_>>();
        let damaged = pages.remove(1);

        let left_out = [(damaged.source_path, damaged.source_index)];
        let (pages, cover) = apply_comic_info_pages(pages, &left_out, &parsed.pages);

        assert_eq!(pages.len(), 2);
        assert!(matches!(&pages[0].bytes, ImageBytes::Memory(bytes) if bytes == &[0]));
        assert!(matches!(&pages[1].bytes, ImageBytes::Memory(bytes) if bytes == &[3]));
        assert_eq!(cover, 1);
    }

    #[test]
    fn comic_info_decodes_declared_windows_1252() {
        let mut xml =
            br#"<?xml version="1.0" encoding="windows-1252"?><ComicInfo><Title>Caf"#.to_vec();
        xml.push(0xe9);
        xml.extend_from_slice(b"</Title></ComicInfo>");
        let parsed = parse_comic_info(&xml).expect("declared legacy encoding should parse");
        assert_eq!(parsed.metadata.title.as_deref(), Some("Caf\u{e9}"));
    }

    #[test]
    fn comic_info_rejects_doctype() {
        let xml = br#"<!DOCTYPE ComicInfo SYSTEM "https://example.com/comic.dtd"><ComicInfo/>"#;
        let error = parse_comic_info(xml).expect_err("DTD must be rejected");
        assert!(error.message.contains("DTD"));
    }

    #[test]
    fn warning_name_list_is_capped_at_five() {
        let names = (1..=7)
            .map(|index| format!("page-{index}.jpg"))
            .collect::<Vec<_>>();
        assert_eq!(
            limited_name_list(&names),
            "'page-1.jpg', 'page-2.jpg', 'page-3.jpg', 'page-4.jpg', 'page-5.jpg' and 2 more"
        );
    }

    #[test]
    fn observed_compression_ratio_uses_exact_boundary() {
        validate_observed_limits("page", MAX_COMPRESSION_RATIO, MAX_COMPRESSION_RATIO, 1)
            .expect("exact ratio limit should be accepted");
        let error = validate_observed_limits(
            "page",
            MAX_COMPRESSION_RATIO + 1,
            MAX_COMPRESSION_RATIO + 1,
            1,
        )
        .expect_err("one byte over ratio limit should fail");
        assert!(error.message.contains("compression-ratio"));

        let error = validate_observed_limits("page", super::MAX_ENTRY_BYTES + 1, 1, u64::MAX)
            .expect_err("actual per-entry bytes must be bounded");
        assert!(error.message.contains("expanded limit"));
        let error =
            validate_observed_limits("page", 1, super::MAX_TOTAL_EXPANDED_BYTES + 1, u64::MAX)
                .expect_err("actual cumulative bytes must be bounded");
        assert!(error.message.contains("total expanded limit"));
    }

    fn dummy_page(index: u8) -> ComicPage {
        ComicPage {
            source_index: usize::from(index),
            source_path: format!("{index}.png"),
            media_type: "image/png",
            extension: "png",
            width: 1,
            height: 1,
            bytes: ImageBytes::Memory(vec![index]),
        }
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

    #[test]
    fn fixed_layout_page_declares_language_attribute() {
        let page = super::render_page_xhtml("Page 1", "ja", "page-0001.png", 100, 200);
        assert!(page.contains("xml:lang=\"ja\" lang=\"ja\""));
    }
}
