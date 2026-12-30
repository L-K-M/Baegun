/// Public OCR price of December 2026 used only for the local preflight estimate.
/// Users should check current pricing; this never affects what is sent or billed.
pub const DECEMBER_2026_OCR_USD_PER_1000_PAGES: f64 = 4.0;
pub const OCR_PRICING_URL: &str = "https://docs.mistral.ai/models/ocr-4-1";

const MAX_OBJSTM_STREAMS: usize = 512;
const MAX_OBJSTM_COMPRESSED_BYTES: usize = 32 * 1024 * 1024;
const MAX_OBJSTM_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_OBJSTM_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

const MAX_SPEC_LEN: usize = 512;
const MAX_SPANS: usize = 256;
const MAX_PAGE_NUMBER: usize = 10_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageSpan {
    start: usize,
    end: usize,
}

/// A 1-based, normalized selection of PDF pages for OCR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSelection {
    spans: Vec<PageSpan>,
}

impl PageSelection {
    pub fn parse(input: &str) -> std::result::Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(
                "Page selection cannot be empty. Use 1-based pages such as 1-10 or 1,3,5-7."
                    .to_string(),
            );
        }
        if trimmed.len() > MAX_SPEC_LEN {
            return Err(format!(
                "Page selection is too long ({} characters; maximum {MAX_SPEC_LEN}).",
                trimmed.len()
            ));
        }

        let mut spans = Vec::new();
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(format!(
                    "Invalid page selection '{input}'. Use 1-based pages such as 1-10 or 1,3,5-7."
                ));
            }
            let (start, end) = match part.split_once('-') {
                Some((start, end)) => (
                    parse_page_number(start, input)?,
                    parse_page_number(end, input)?,
                ),
                None => {
                    let value = parse_page_number(part, input)?;
                    (value, value)
                }
            };
            if start > end {
                return Err(format!(
                    "Invalid page range '{part}': the first page must not be after the last page."
                ));
            }
            spans.push(PageSpan { start, end });
        }

        spans.sort_by_key(|span| (span.start, span.end));
        let mut merged: Vec<PageSpan> = Vec::new();
        for span in spans {
            if let Some(last) = merged.last_mut() {
                if span.start <= last.end.saturating_add(1) {
                    last.end = last.end.max(span.end);
                    continue;
                }
            }
            merged.push(span);
        }
        if merged.len() > MAX_SPANS {
            return Err(format!(
                "Page selection has too many separate ranges (maximum {MAX_SPANS})."
            ));
        }

        Ok(Self { spans: merged })
    }

    /// User-facing normalized 1-based selection, for example `1-10`.
    pub fn canonical(&self) -> String {
        self.spans
            .iter()
            .map(|span| {
                if span.start == span.end {
                    span.start.to_string()
                } else {
                    format!("{}-{}", span.start, span.end)
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Service-facing 0-based page ranges, for example `0-9`.
    pub fn service_request(&self) -> String {
        self.spans
            .iter()
            .map(|span| {
                let start = span.start - 1;
                let end = span.end - 1;
                if start == end {
                    start.to_string()
                } else {
                    format!("{start}-{end}")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn selected_page_count(&self) -> usize {
        self.spans
            .iter()
            .map(|span| span.end - span.start + 1)
            .fold(0_usize, usize::saturating_add)
    }

    /// Number of selected pages that fall inside a document with `page_count` pages.
    pub fn intersect_count(&self, page_count: usize) -> usize {
        self.spans
            .iter()
            .filter_map(|span| {
                if span.start > page_count {
                    return None;
                }
                let end = span.end.min(page_count);
                Some(end - span.start + 1)
            })
            .fold(0_usize, usize::saturating_add)
    }
}

fn parse_page_number(raw: &str, full_input: &str) -> std::result::Result<usize, String> {
    let trimmed = raw.trim();
    let invalid = || {
        format!("Invalid page selection '{full_input}'. Use 1-based pages such as 1-10 or 1,3,5-7.")
    };
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let value = trimmed.parse::<usize>().map_err(|_| invalid())?;
    if value == 0 {
        return Err("Pages are numbered from 1; 0 is not a valid page.".to_string());
    }
    if value > MAX_PAGE_NUMBER {
        return Err(format!(
            "Page {value} is above the supported maximum of {MAX_PAGE_NUMBER}."
        ));
    }
    Ok(value)
}

/// Approximate OCR price for a page count using the documented constant.
pub fn estimate_ocr_cost_usd(pages: usize) -> f64 {
    pages as f64 * DECEMBER_2026_OCR_USD_PER_1000_PAGES / 1000.0
}

/// Best-effort local page count from a PDF's uncompressed page objects, falling back
/// to the largest `/Count` in a page tree. Returns `None` when neither is present
/// (for example object streams or encrypted files); callers must not treat a missing
/// estimate as zero pages.
pub fn estimate_pdf_page_count(pdf_bytes: &[u8]) -> Option<usize> {
    let mut page_objects = count_page_objects(pdf_bytes);
    if page_objects == 0 {
        let mut budget = MAX_TOTAL_OBJSTM_DECOMPRESSED_BYTES;
        for content in object_stream_contents(pdf_bytes, &mut budget) {
            page_objects += count_page_objects(&content);
        }
    }
    if page_objects > 0 {
        return Some(page_objects);
    }
    largest_page_count(pdf_bytes)
}

/// Decompresses FlateDecode object streams (`/Type /ObjStm`) within bounded sizes.
fn object_stream_contents(pdf_bytes: &[u8], remaining_budget: &mut usize) -> Vec<Vec<u8>> {
    let mut results = Vec::new();
    let mut index = 0_usize;
    let mut streams_seen = 0_usize;
    while index + 7 <= pdf_bytes.len() && streams_seen < MAX_OBJSTM_STREAMS {
        if &pdf_bytes[index..index + 7] != b"/ObjStm" {
            index += 1;
            continue;
        }
        streams_seen += 1;
        let window_start = index.saturating_sub(2048);
        let dict_start = pdf_bytes[window_start..index]
            .windows(2)
            .rposition(|window| window == b"<<")
            .map(|offset| window_start + offset)
            .unwrap_or(window_start);
        let Some(stream_pos) = find_stream_keyword(pdf_bytes, index + 7) else {
            index += 7;
            continue;
        };
        let dict = &pdf_bytes[dict_start..stream_pos];
        let Some(data_start) = stream_data_start(pdf_bytes, stream_pos + 6) else {
            index += 7;
            continue;
        };
        let data_end = match parse_direct_length(dict) {
            Some(length)
                if length <= MAX_OBJSTM_COMPRESSED_BYTES
                    && data_start
                        .checked_add(length)
                        .is_some_and(|end| end <= pdf_bytes.len()) =>
            {
                data_start + length
            }
            _ => match find_endstream(pdf_bytes, data_start) {
                Some(end) => end,
                None => {
                    index = data_start;
                    continue;
                }
            },
        };
        let raw = &pdf_bytes[data_start..data_end];
        let filter_ok = !dict.windows(7).any(|window| window == b"/Filter");
        let flate = dict.windows(12).any(|window| window == b"/FlateDecode");
        let content = if filter_ok {
            Some(raw.to_vec())
        } else if flate {
            let limit = MAX_OBJSTM_DECOMPRESSED_BYTES.min(*remaining_budget);
            decompress_flate(raw, limit)
        } else {
            None
        };
        if let Some(content) = content {
            *remaining_budget = remaining_budget.saturating_sub(content.len());
            results.push(content);
        }
        index = data_end.max(index + 7);
    }
    results
}

fn find_stream_keyword(bytes: &[u8], start: usize) -> Option<usize> {
    let limit = bytes.len().min(start.saturating_add(8192));
    let mut cursor = start;
    while cursor + 6 <= limit {
        if &bytes[cursor..cursor + 6] == b"stream" {
            let previous = cursor
                .checked_sub(1)
                .and_then(|index| bytes.get(index))
                .copied();
            let next = bytes.get(cursor + 6).copied();
            if previous.is_some_and(|byte| byte.is_ascii_whitespace() || byte == b'>')
                && next.is_some_and(|byte| byte == b'\r' || byte == b'\n' || byte == b' ')
            {
                return Some(cursor);
            }
        }
        cursor += 1;
    }
    None
}

fn stream_data_start(bytes: &[u8], mut start: usize) -> Option<usize> {
    match bytes.get(start).copied()? {
        b'\r' => {
            start += 1;
            if bytes.get(start) == Some(&b'\n') {
                start += 1;
            }
            Some(start)
        }
        b'\n' => Some(start + 1),
        _ => None,
    }
}

fn parse_direct_length(dict: &[u8]) -> Option<usize> {
    let mut cursor = 0_usize;
    while cursor + 7 <= dict.len() {
        if &dict[cursor..cursor + 7] != b"/Length" {
            cursor += 1;
            continue;
        }
        let mut index = cursor + 7;
        if !dict
            .get(index)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor += 7;
            continue;
        }
        while dict
            .get(index)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            index += 1;
        }
        let start = index;
        while dict.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start {
            cursor += 7;
            continue;
        }
        let mut after = index;
        while dict
            .get(after)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            after += 1;
        }
        let is_indirect = dict.get(after).is_some_and(|byte| *byte == b'R');
        if is_indirect {
            cursor += 7;
            continue;
        }
        return std::str::from_utf8(&dict[start..index])
            .ok()
            .and_then(|value| value.parse::<usize>().ok());
    }
    None
}

fn find_endstream(bytes: &[u8], start: usize) -> Option<usize> {
    let limit = bytes
        .len()
        .min(start.saturating_add(MAX_OBJSTM_COMPRESSED_BYTES));
    let mut cursor = start;
    while cursor + 9 <= limit {
        if &bytes[cursor..cursor + 9] == b"endstream" {
            return Some(cursor);
        }
        cursor += 1;
    }
    None
}

fn decompress_flate(raw: &[u8], limit: usize) -> Option<Vec<u8>> {
    use std::io::Read;

    let decoder = flate2::read::ZlibDecoder::new(raw);
    let mut output = Vec::new();
    let mut limited = decoder.take(limit.saturating_add(1) as u64);
    limited.read_to_end(&mut output).ok()?;
    (output.len() <= limit).then_some(output)
}

fn count_page_objects(bytes: &[u8]) -> usize {
    let mut count = 0_usize;
    let mut index = 0_usize;
    while index + 5 <= bytes.len() {
        if &bytes[index..index + 5] == b"/Type" {
            if let Some(cursor) = skip_pdf_separator(bytes, index + 5) {
                if bytes.get(cursor..cursor + 5) == Some(b"/Page")
                    && bytes
                        .get(cursor + 5)
                        .is_none_or(|byte| !byte.is_ascii_alphanumeric())
                {
                    count += 1;
                }
            }
            index += 5;
        } else {
            index += 1;
        }
    }
    count
}

fn skip_pdf_separator(bytes: &[u8], mut index: usize) -> Option<usize> {
    let start = index;
    while index < bytes.len() && is_pdf_whitespace(bytes[index]) {
        index += 1;
    }
    (index > start || bytes.get(index) == Some(&b'/')).then_some(index)
}

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn largest_page_count(bytes: &[u8]) -> Option<usize> {
    let mut largest = None;
    let mut index = 0_usize;
    while index + 6 <= bytes.len() {
        if &bytes[index..index + 6] == b"/Count" {
            let mut cursor = index + 6;
            if cursor < bytes.len() && is_pdf_whitespace(bytes[cursor]) {
                while cursor < bytes.len() && is_pdf_whitespace(bytes[cursor]) {
                    cursor += 1;
                }
                let start = cursor;
                while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                    cursor += 1;
                }
                if cursor > start {
                    if let Ok(value) = std::str::from_utf8(&bytes[start..cursor])
                        .unwrap_or_default()
                        .parse::<usize>()
                    {
                        if value > 0 {
                            largest = Some(largest.map_or(value, |old: usize| old.max(value)));
                        }
                    }
                }
            }
            index += 6;
        } else {
            index += 1;
        }
    }
    largest
}

#[cfg(test)]
mod tests {
    use super::{
        estimate_ocr_cost_usd, estimate_pdf_page_count, PageSelection,
        DECEMBER_2026_OCR_USD_PER_1000_PAGES,
    };

    #[test]
    fn parses_and_canonicalizes_page_selections() {
        let selection = PageSelection::parse(" 3, 1-2, 5-7, 4 ").unwrap();
        assert_eq!(selection.canonical(), "1-7");
        assert_eq!(selection.service_request(), "0-6");
        assert_eq!(selection.selected_page_count(), 7);
    }

    #[test]
    fn keeps_separate_ranges_separate() {
        let selection = PageSelection::parse("1-10,20,22-24").unwrap();
        assert_eq!(selection.canonical(), "1-10,20,22-24");
        assert_eq!(selection.service_request(), "0-9,19,21-23");
        assert_eq!(selection.selected_page_count(), 14);
    }

    #[test]
    fn rejects_invalid_page_selections() {
        assert!(PageSelection::parse("").is_err());
        assert!(PageSelection::parse("0").is_err());
        assert!(PageSelection::parse("0-3").is_err());
        assert!(PageSelection::parse("5-2").is_err());
        assert!(PageSelection::parse("1--2").is_err());
        assert!(PageSelection::parse("one").is_err());
        assert!(PageSelection::parse("1,,2").is_err());
        assert!(PageSelection::parse("1-10000001").is_err());
        assert!(PageSelection::parse(&"1,".repeat(300)).is_err());
    }

    #[test]
    fn intersects_selection_with_document_page_count() {
        let selection = PageSelection::parse("1-10").unwrap();
        assert_eq!(selection.intersect_count(3), 3);
        assert_eq!(selection.intersect_count(35), 10);
        let beyond = PageSelection::parse("10-20").unwrap();
        assert_eq!(beyond.intersect_count(5), 0);
        assert_eq!(beyond.selected_page_count(), 11);
    }

    #[test]
    fn estimates_cost_from_page_count() {
        let cost = estimate_ocr_cost_usd(35);
        assert!((cost - 35.0 * DECEMBER_2026_OCR_USD_PER_1000_PAGES / 1000.0).abs() < f64::EPSILON);
        assert!((cost - 0.14).abs() < 1e-9);
        assert_eq!(estimate_ocr_cost_usd(0), 0.0);
    }

    #[test]
    fn counts_uncompressed_pdf_page_objects_and_falls_back_to_count() {
        let pdf = b"%PDF-1.4\n<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>\n<< /Type /Page /Parent 2 0 R >>\n<< /Type/Page /Parent 2 0 R >>\n";
        assert_eq!(estimate_pdf_page_count(pdf), Some(2));

        let compressed = b"%PDF-1.4\n<< /Type /Pages /Count 12 /Kids [] >>\n";
        assert_eq!(estimate_pdf_page_count(compressed), Some(12));

        assert_eq!(estimate_pdf_page_count(b"%PDF-1.4\nno page markers"), None);
    }

    #[test]
    fn counts_pages_inside_flate_compressed_object_streams() {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let content = b"<< /Type /Page /Parent 2 0 R >> << /Type /Page /Parent 2 0 R >> << /Type /Page /Parent 2 0 R >> << /Type /Pages /Count 3 >>";
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(content).unwrap();
        let compressed = encoder.finish().unwrap();

        let mut pdf = b"%PDF-1.5\n12 0 obj\n".to_vec();
        pdf.extend_from_slice(
            format!(
                "<< /Type /ObjStm /N 4 /First 0 /Filter /FlateDecode /Length {} >>\nstream\n",
                compressed.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&compressed);
        pdf.extend_from_slice(b"\nendstream\nendobj\n%%EOF\n");

        assert_eq!(estimate_pdf_page_count(&pdf), Some(3));

        let unsupported = b"%PDF-1.5\n12 0 obj\n<< /Type /ObjStm /N 1 /Filter /ASCII85Decode /Length 5 >>\nstream\nhello\nendstream\nendobj\n";
        assert_eq!(estimate_pdf_page_count(unsupported), None);
    }

    #[test]
    fn ignores_corrupt_object_streams() {
        let pdf = b"%PDF-1.5\n12 0 obj\n<< /Type /ObjStm /N 1 /Filter /FlateDecode /Length 5 >>\nstream\nnot-z\nendstream\nendobj\n";
        assert_eq!(estimate_pdf_page_count(pdf), None);
    }
}
