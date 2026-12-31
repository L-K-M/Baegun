use regex::Regex;
use std::sync::LazyLock;

static IMAGE_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)^\s*(<img\b[^>]*?/?>)\s*$").expect("valid image-only paragraph regex")
});

static CAPTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^\s*(Photograph|Illustration|Abbildung|Afbeelding|Diagram|Figure|Plate|Chart|Photo|Figuur|Figura|Tafel|Tableau|Tabelle|Tabella|Tabel|Table|Figur|Tabla|Abb\.|Fig\.|Bild|Map|Tab\.)(?:\s+(\d+(?:\.\d+)?[a-zA-Z]?|[IVXLCDM]+|[A-Z]\d+))?\s*(:|\.)",
    )
    .expect("valid caption regex")
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptionKind {
    Figure,
    Table,
}

#[derive(Clone, Debug)]
enum ChunkKind {
    Space,
    Other,
    Table,
    Image(String),
    Caption { kind: CaptionKind, inner: String },
}

#[derive(Debug)]
struct Chunk {
    text: String,
    kind: ChunkKind,
    consumed: bool,
}

/// Groups images and tables with adjacent caption paragraphs.
///
/// OCR emits captions as ordinary paragraphs (`Figure 1: ...`, `Table 1: ...`),
/// above or below the picture or table. Blocks are walked in order so a match can
/// never span prose or another table. Tables prefer an unconsumed caption directly
/// above them and fall back to the one directly below; pictures prefer the caption
/// below and fall back to the one above. Prose that merely mentions a table or
/// figure number is left alone.
pub(crate) fn group_captions(html: String) -> String {
    let mut chunks = split_chunks(&html);
    let length = chunks.len();

    for index in 0..length {
        if chunks[index].consumed {
            continue;
        }
        if matches!(chunks[index].kind, ChunkKind::Table) {
            let above = adjacent_block(&chunks, index, false)
                .filter(|&other| matching_caption(&chunks[other], CaptionKind::Table));
            let below = adjacent_block(&chunks, index, true)
                .filter(|&other| matching_caption(&chunks[other], CaptionKind::Table));
            if let Some(caption_index) = above.or(below) {
                let caption = caption_inner(&chunks[caption_index]);
                let table = chunks[index].text.trim().to_owned();
                chunks[caption_index].consumed = true;
                chunks[index].text = if Some(caption_index) == above {
                    format!(
                        "<figure class=\"table\"><figcaption>{caption}</figcaption>{table}</figure>"
                    )
                } else {
                    format!(
                        "<figure class=\"table\">{table}<figcaption>{caption}</figcaption></figure>"
                    )
                };
                chunks[index].kind = ChunkKind::Other;
            }
        } else if matches!(chunks[index].kind, ChunkKind::Image(_)) {
            let below = adjacent_block(&chunks, index, true)
                .filter(|&other| matching_caption(&chunks[other], CaptionKind::Figure));
            let above = adjacent_block(&chunks, index, false)
                .filter(|&other| matching_caption(&chunks[other], CaptionKind::Figure));
            if let Some(caption_index) = below.or(above) {
                let caption = caption_inner(&chunks[caption_index]);
                let image = match &chunks[index].kind {
                    ChunkKind::Image(image) => image.clone(),
                    _ => String::new(),
                };
                chunks[caption_index].consumed = true;
                chunks[index].text = format!(
                    "<figure class=\"figure\">{image}<figcaption>{caption}</figcaption></figure>"
                );
                chunks[index].kind = ChunkKind::Other;
            }
        }
    }

    chunks
        .into_iter()
        .filter(|chunk| !chunk.consumed)
        .map(|chunk| chunk.text)
        .collect()
}

fn matching_caption(chunk: &Chunk, kind: CaptionKind) -> bool {
    !chunk.consumed
        && matches!(
            chunk.kind,
            ChunkKind::Caption {
                kind: caption_kind,
                ..
            } if caption_kind == kind
        )
}

fn caption_inner(chunk: &Chunk) -> String {
    match &chunk.kind {
        ChunkKind::Caption { inner, .. } => inner.clone(),
        _ => String::new(),
    }
}

fn adjacent_block(chunks: &[Chunk], index: usize, forward: bool) -> Option<usize> {
    let mut current = index;
    loop {
        if forward {
            current += 1;
            if current >= chunks.len() {
                return None;
            }
        } else {
            if current == 0 {
                return None;
            }
            current -= 1;
        }
        if !matches!(chunks[current].kind, ChunkKind::Space) {
            return Some(current);
        }
    }
}

fn split_chunks(html: &str) -> Vec<Chunk> {
    let lower = html.to_ascii_lowercase();
    let mut chunks = Vec::new();
    let mut position = 0_usize;

    while position < html.len() {
        let Some(relative) = html[position..].find('<') else {
            push_text_chunk(&mut chunks, &html[position..]);
            break;
        };
        if relative > 0 {
            push_text_chunk(&mut chunks, &html[position..position + relative]);
            position += relative;
            continue;
        }

        let Some(tag_end) = find_tag_end(html, position) else {
            push_text_chunk(&mut chunks, &html[position..]);
            break;
        };
        let tag = &html[position + 1..tag_end];
        let trimmed_tag = tag.trim();
        if trimmed_tag.starts_with('!')
            || trimmed_tag.starts_with('?')
            || trimmed_tag.starts_with('/')
        {
            push_text_chunk(&mut chunks, &html[position..=tag_end]);
            position = tag_end + 1;
            continue;
        }

        let name_end = trimmed_tag
            .find(|ch: char| ch.is_ascii_whitespace() || ch == '/')
            .unwrap_or(trimmed_tag.len());
        let name = &trimmed_tag[..name_end];
        if name.is_empty() {
            push_text_chunk(&mut chunks, &html[position..=tag_end]);
            position = tag_end + 1;
            continue;
        }

        let self_closing = trimmed_tag.ends_with('/');
        if self_closing || is_void_tag(name) {
            push_text_chunk(&mut chunks, &html[position..=tag_end]);
            position = tag_end + 1;
            continue;
        }

        let lower_name = name.to_ascii_lowercase();
        if let Some(close_end) = find_matching_close(&lower, tag_end + 1, &lower_name) {
            let raw = html[position..close_end].to_owned();
            chunks.push(classify_block(raw));
            position = close_end;
        } else {
            push_text_chunk(&mut chunks, &html[position..=tag_end]);
            position = tag_end + 1;
        }
    }

    chunks
}

fn push_text_chunk(chunks: &mut Vec<Chunk>, raw: &str) {
    if raw.trim().is_empty() {
        chunks.push(Chunk {
            text: raw.to_owned(),
            kind: ChunkKind::Space,
            consumed: false,
        });
    } else {
        chunks.push(classify_block(raw.to_owned()));
    }
}

fn classify_block(raw: String) -> Chunk {
    let trimmed = raw.trim();
    let kind = if is_table_block(trimmed) {
        ChunkKind::Table
    } else if let Some(inner) = paragraph_inner(trimmed) {
        if let Some(captures) = IMAGE_ONLY_RE.captures(inner) {
            ChunkKind::Image(
                captures
                    .get(1)
                    .map(|capture| capture.as_str().to_owned())
                    .unwrap_or_default(),
            )
        } else if let Some(kind) = caption_kind(inner) {
            ChunkKind::Caption {
                kind,
                inner: inner.trim().to_owned(),
            }
        } else {
            ChunkKind::Other
        }
    } else {
        ChunkKind::Other
    };

    Chunk {
        text: raw,
        kind,
        consumed: false,
    }
}

fn caption_kind(inner: &str) -> Option<CaptionKind> {
    let captures = CAPTION_RE.captures(inner)?;
    let label = captures
        .get(1)
        .map(|capture| capture.as_str().to_ascii_lowercase())
        .unwrap_or_default();
    let separator = captures
        .get(3)
        .map(|capture| capture.as_str())
        .unwrap_or("");
    let match_end = captures.get(0).map(|capture| capture.end()).unwrap_or(0);
    if separator == "."
        && inner[match_end..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    Some(if is_table_label(&label) {
        CaptionKind::Table
    } else {
        CaptionKind::Figure
    })
}

fn is_table_label(label: &str) -> bool {
    matches!(
        label,
        "table" | "tab." | "tabelle" | "tableau" | "tabla" | "tabella" | "tabel"
    )
}

fn is_table_block(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("<table")
        && lower
            .as_bytes()
            .get(b"<table".len())
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'>')
        && lower.ends_with("</table>")
}

fn paragraph_inner(trimmed: &str) -> Option<&str> {
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("<p") {
        return None;
    }
    let boundary = lower.as_bytes().get(2).copied()?;
    if !(boundary == b'>' || boundary.is_ascii_whitespace()) {
        return None;
    }
    let tag_end = find_tag_end(trimmed, 0)?;
    if !lower.ends_with("</p>") {
        return None;
    }
    let inner_end = trimmed.len() - "</p>".len();
    if tag_end + 1 > inner_end {
        return None;
    }
    Some(&trimmed[tag_end + 1..inner_end])
}

fn is_void_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn find_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut index = start + 1;
    let mut quote = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(active) if byte == active => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(index),
            None => {}
        }
        index += 1;
    }
    None
}

fn find_matching_close(lower: &str, content_start: usize, name: &str) -> Option<usize> {
    let open_pattern = format!("<{name}");
    let close_pattern = format!("</{name}");
    let mut depth = 1_usize;
    let mut position = content_start;

    while position < lower.len() {
        let next_open = find_tag_pattern(lower, position, &open_pattern, false);
        let next_close = find_tag_pattern(lower, position, &close_pattern, true);
        let target = match (next_open, next_close) {
            (Some(open), Some(close)) if open < close => (open, false),
            (_, Some(close)) => (close, true),
            (Some(open), None) => (open, false),
            (None, None) => return None,
        };
        let tag_end = find_tag_end(lower, target.0)?;
        if target.1 {
            depth -= 1;
            if depth == 0 {
                return Some(tag_end + 1);
            }
        } else if !lower[target.0..=tag_end].trim_end().ends_with("/>") {
            depth += 1;
        }
        position = tag_end + 1;
    }
    None
}

fn find_tag_pattern(lower: &str, from: usize, pattern: &str, closing: bool) -> Option<usize> {
    let mut position = from;
    while position < lower.len() {
        let relative = lower[position..].find(pattern)?;
        let candidate = position + relative;
        let after = candidate + pattern.len();
        let boundary = lower.as_bytes().get(after).copied();
        let valid = match boundary {
            None => closing,
            Some(byte) if byte == b'>' || byte.is_ascii_whitespace() || byte == b'/' => true,
            _ => false,
        };
        if valid {
            return Some(candidate);
        }
        position = after;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::group_captions;

    #[test]
    fn groups_image_with_following_figure_caption() {
        let html = "<p><img src=\"../images/img-0.jpeg\" alt=\"img-0.jpeg\" /></p>\n<p>Figure 1: Vibration of three fences over one day.</p>";
        let grouped = group_captions(html.to_owned());
        assert!(grouped.starts_with("<figure class=\"figure\"><img "));
        assert!(grouped.contains(
            "<figcaption>Figure 1: Vibration of three fences over one day.</figcaption></figure>"
        ));
        assert!(!grouped.contains("<p><img"));
        assert!(!grouped.contains("<p>Figure 1"));
    }

    #[test]
    fn groups_table_with_following_table_caption() {
        let html = "<table><tr><td>1</td></tr></table>\n<p>Table 1: Vehicles per day.</p>";
        let grouped = group_captions(html.to_owned());
        assert!(grouped.starts_with("<figure class=\"table\"><table>"));
        assert!(grouped.contains("<figcaption>Table 1: Vehicles per day.</figcaption></figure>"));
        assert!(!grouped.contains("<p>Table 1"));
    }

    #[test]
    fn prose_between_two_tables_stays_outside_and_only_second_is_grouped() {
        let html = "<p>The first table has no caption.</p>\n<table><tr><td>first</td></tr></table>\n<p>This sentence stands between two tables and belongs to neither.</p>\n<table><tr><td>second</td></tr></table>\n<p>Table 1: Second table, caption below.</p>";
        let grouped = group_captions(html.to_owned());
        assert!(grouped.contains(
            "<p>The first table has no caption.</p>\n<table><tr><td>first</td></tr></table>\n<p>This sentence stands between two tables and belongs to neither.</p>"
        ));
        assert!(grouped.contains(
            "<figure class=\"table\"><table><tr><td>second</td></tr></table><figcaption>Table 1: Second table, caption below.</figcaption></figure>"
        ));
        assert_eq!(grouped.matches("<figure").count(), 1);
    }

    #[test]
    fn groups_captions_above_consecutive_tables() {
        let html = "<p>Table 2: Third table, caption above.</p>\n<table><tr><td>third</td></tr></table>\n<p>Table 3: Fourth table, caption above.</p>\n<table><tr><td>fourth</td></tr></table>";
        let grouped = group_captions(html.to_owned());
        assert!(grouped.contains(
            "<figure class=\"table\"><figcaption>Table 2: Third table, caption above.</figcaption><table><tr><td>third</td></tr></table></figure>"
        ));
        assert!(grouped.contains(
            "<figure class=\"table\"><figcaption>Table 3: Fourth table, caption above.</figcaption><table><tr><td>fourth</td></tr></table></figure>"
        ));
        assert_eq!(grouped.matches("<figure").count(), 2);
    }

    #[test]
    fn leaves_prose_that_mentions_a_table_or_figure_alone() {
        let html = "<p>Table 1 lists all towns.</p>\n<p>Figure 2 shows the same result.</p>";
        assert_eq!(group_captions(html.to_owned()), html);
    }

    #[test]
    fn recognizes_german_and_multilingual_picture_caption_labels() {
        let captions = [
            "Abbildung 3: Die Brücke am Fluss.",
            "Abb. 4. Kurz.",
            "Bild 5: Ein Bild.",
            "Tafel IV. Eine Tafel.",
            "Figura 2a: Una figura.",
            "Figur 3.4: Eine Figur.",
            "Figuur A1: Een figuur.",
            "Afbeelding 12: Een afbeelding.",
            "Plate IV. The old mill.",
            "Map 2: The county.",
            "Map: The county in 1850.",
            "Chart 1. Sales.",
            "Diagram 2: Steps.",
            "Illustration 3: Scene.",
            "Photo 4: Portrait.",
            "Photograph 5: Bridge.",
            "Figure 6: Chart.",
            "Fig. 7: Sketch.",
        ];
        for caption in captions {
            let html =
                format!("<p><img src=\"../images/x.png\" alt=\"x\" /></p>\n<p>{caption}</p>");
            let grouped = group_captions(html);
            assert!(
                grouped.contains(&format!("<figcaption>{caption}</figcaption>")),
                "{caption}: {grouped}"
            );
        }
    }

    #[test]
    fn recognizes_german_and_multilingual_table_caption_labels() {
        let captions = [
            "Table 1: Towns.",
            "Tab. 2: Numbers.",
            "Tabelle 2: Die Werte.",
            "Tableau 1: Valeurs.",
            "Tabla 2: Valores.",
            "Tabella 3: Valori.",
            "Tabel 4: Waarden.",
        ];
        for caption in captions {
            let html = format!("<table><tr><td>cell</td></tr></table>\n<p>{caption}</p>");
            let grouped = group_captions(html);
            assert!(
                grouped.contains(&format!("<figcaption>{caption}</figcaption>")),
                "{caption}: {grouped}"
            );
        }
    }

    #[test]
    fn leaves_words_that_only_start_like_labels_as_prose() {
        let html = "<p><img src=\"../images/x.png\" alt=\"x\" /></p>\n<p>Mapping the town took two years.</p>\n<p><img src=\"../images/y.png\" alt=\"y\" /></p>\n<p>Figures are given in the appendix.</p>";
        let grouped = group_captions(html.to_owned());
        assert!(!grouped.contains("<figure"));
    }

    #[test]
    fn keeps_inline_markup_inside_a_caption() {
        let html = "<p><img src=\"../images/x.png\" alt=\"x\" /></p>\n<p>Figure 2: <em>Error</em> over speed.</p>";
        let grouped = group_captions(html.to_owned());
        assert!(grouped.contains("<figcaption>Figure 2: <em>Error</em> over speed.</figcaption>"));
    }

    #[test]
    fn leaves_an_image_without_a_caption_in_a_paragraph() {
        let html =
            "<p><img src=\"../images/x.png\" alt=\"x\" /></p>\n<p>Ordinary following prose.</p>";
        assert_eq!(group_captions(html.to_owned()), html);
    }

    #[test]
    fn a_single_caption_is_not_reused() {
        let html = "<table><tr><td>first</td></tr></table>\n<p>Table 1: Below.</p>\n<table><tr><td>second</td></tr></table>";
        let grouped = group_captions(html.to_owned());
        assert!(grouped.contains(
            "<figure class=\"table\"><table><tr><td>first</td></tr></table><figcaption>Table 1: Below.</figcaption></figure>"
        ));
        assert!(grouped.contains("<table><tr><td>second</td></tr></table>"));
        assert_eq!(grouped.matches("<figure").count(), 1);
    }
}
