use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const REF_PREFIX: &str = "BAEGUNFNREF";
const ORPHAN_PREFIX: &str = "BAEGUNFNORPHAN";
const TOKEN_SUFFIX: &str = "K";

static SUP_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\^\{([0-9]+)\}\$").expect("valid superscript footnote regex"));
static MD_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[\^([^\]]+)\]").expect("valid markdown footnote regex"));
static MD_DEF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s{0,3}\[\^([^\]]+)\]:\s*(.*)$").expect("valid definition regex")
});
static SUP_DEF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\$\^\{([0-9]+)\}\$\s+(.+)$").expect("valid superscript definition regex")
});
static TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?s)<p>\s*({ORPHAN_PREFIX}([0-9]+){TOKEN_SUFFIX})\s*</p>|({REF_PREFIX}|{ORPHAN_PREFIX})([0-9]+){TOKEN_SUFFIX}"
    ))
    .expect("valid footnote token regex")
});

#[derive(Debug, Clone)]
struct Note {
    display: String,
    markdown: String,
    origin_page: usize,
}

/// Holds footnotes extracted from OCR pages until the chapters are rendered.
///
/// Both Markdown footnotes (`[^id]` with `[^id]: ...`) and bottom-of-page notes
/// written as `$^{1}$ ...` are supported. Definitions are removed before pages are
/// joined so they cannot interrupt a sentence that runs across a page boundary, and
/// references are replaced with opaque tokens that are resolved to EPUB note links
/// after Markdown rendering.
#[derive(Debug, Default)]
pub(crate) struct FootnoteStore {
    notes: Vec<Note>,
    by_key: HashMap<String, Vec<(usize, usize)>>,
    referenced: Vec<bool>,
    markdown_counter: usize,
}

impl FootnoteStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn extract_from_pages(&mut self, pages: &mut [String]) {
        for (page_index, page) in pages.iter_mut().enumerate() {
            let without_markdown_definitions = self.extract_markdown_definitions(page, page_index);
            *page = self.extract_trailing_superscript_definitions(
                &without_markdown_definitions,
                page_index,
            );
        }
        self.referenced = vec![false; self.notes.len()];
    }

    pub(crate) fn tokenize_references(&mut self, pages: &mut [String]) {
        for (page_index, page) in pages.iter_mut().enumerate() {
            let mut used_sup_on_page: HashSet<usize> = HashSet::new();
            let mut updated = String::with_capacity(page.len());
            let mut last = 0_usize;
            for capture in SUP_REF_RE.captures_iter(page) {
                let whole = capture.get(0).expect("full superscript match");
                let label = capture.get(1).expect("label").as_str();
                updated.push_str(&page[last..whole.start()]);
                let exponent = is_exponent_position(&page[..whole.start()]);
                let note_id = if exponent {
                    None
                } else {
                    self.lookup_sup_note(label, page_index)
                        .filter(|note_id| !used_sup_on_page.contains(note_id))
                };
                if let Some(note_id) = note_id {
                    used_sup_on_page.insert(note_id);
                    self.referenced[note_id] = true;
                    updated.push_str(&format!("{REF_PREFIX}{note_id}{TOKEN_SUFFIX}"));
                } else {
                    updated.push_str(whole.as_str());
                }
                last = whole.end();
            }
            updated.push_str(&page[last..]);
            *page = updated;

            let mut updated = String::with_capacity(page.len());
            let mut last = 0_usize;
            for capture in MD_REF_RE.captures_iter(page) {
                let whole = capture.get(0).expect("full markdown footnote match");
                let label = capture.get(1).expect("label").as_str();
                let key = format!("md:{label}");
                updated.push_str(&page[last..whole.start()]);
                if let Some(note_id) = self.lookup_note(&key, page_index) {
                    self.referenced[note_id] = true;
                    updated.push_str(&format!("{REF_PREFIX}{note_id}{TOKEN_SUFFIX}"));
                } else {
                    updated.push_str(whole.as_str());
                }
                last = whole.end();
            }
            updated.push_str(&page[last..]);
            *page = updated;
        }

        // Keep definitions that had no reference visible in the chapter where they
        // were found instead of silently dropping their text.
        for note_id in 0..self.notes.len() {
            if self.referenced.get(note_id).copied().unwrap_or(false) {
                continue;
            }
            let origin_page = self.notes[note_id].origin_page;
            if let Some(page) = pages.get_mut(origin_page) {
                if !page.trim().is_empty() {
                    page.push_str("\n\n");
                }
                page.push_str(&format!("{ORPHAN_PREFIX}{note_id}{TOKEN_SUFFIX}"));
            }
        }
    }

    pub(crate) fn resolve_chapter_html<F>(
        &self,
        html: String,
        chapter_number: usize,
        mut render_markdown: F,
    ) -> String
    where
        F: FnMut(&str) -> String,
    {
        let token_re = &*TOKEN_RE;

        let mut chapter_notes: Vec<(usize, Option<String>)> = Vec::new();
        let mut first_ref_ids: HashMap<usize, String> = HashMap::new();
        let mut ref_counts: HashMap<usize, usize> = HashMap::new();

        let mut output = String::with_capacity(html.len());
        let mut last = 0_usize;
        for captures in token_re.captures_iter(&html) {
            let whole = captures.get(0).expect("full token match");
            output.push_str(&html[last..whole.start()]);
            last = whole.end();

            let (kind, note_id_text) = if let Some(id) = captures.get(2) {
                (ORPHAN_PREFIX, id.as_str())
            } else {
                (
                    captures.get(3).expect("token kind").as_str(),
                    captures.get(4).expect("note id").as_str(),
                )
            };
            let Ok(note_id) = note_id_text.parse::<usize>() else {
                output.push_str(whole.as_str());
                continue;
            };
            let Some(note) = self.notes.get(note_id) else {
                output.push_str(whole.as_str());
                continue;
            };

            if kind == ORPHAN_PREFIX {
                if !chapter_notes.iter().any(|(id, _)| *id == note_id) {
                    chapter_notes.push((note_id, None));
                }
                continue;
            }

            let occurrence = ref_counts.entry(note_id).or_insert(0);
            *occurrence += 1;
            let base_ref_id = format!("chapter-{chapter_number:03}-ref-{note_id}");
            let ref_id = if *occurrence == 1 {
                first_ref_ids.insert(note_id, base_ref_id.clone());
                base_ref_id.clone()
            } else {
                format!("{base_ref_id}-{}", *occurrence)
            };
            if !chapter_notes.iter().any(|(id, _)| *id == note_id) {
                chapter_notes.push((note_id, Some(base_ref_id)));
            }
            let note_anchor = format!("chapter-{chapter_number:03}-note-{note_id}");
            output.push_str(&format!(
                "<sup class=\"footnote-ref\"><a id=\"{}\" href=\"#{}\" epub:type=\"noteref\" role=\"doc-noteref\">{}</a></sup>",
                escape_xml(&ref_id),
                escape_xml(&note_anchor),
                escape_xml(&note.display)
            ));
        }
        output.push_str(&html[last..]);

        for (note_id, backlink) in chapter_notes {
            let Some(note) = self.notes.get(note_id) else {
                continue;
            };
            let note_anchor = format!("chapter-{chapter_number:03}-note-{note_id}");
            let body = render_markdown(note.markdown.trim());
            let backlink_html = backlink
                .map(|ref_id| {
                    format!(
                        "\n<p class=\"footnote-back\"><a href=\"#{}\" role=\"doc-backlink\" aria-label=\"Back to text\">&#8617;</a></p>",
                        escape_xml(&ref_id)
                    )
                })
                .unwrap_or_default();
            output.push_str(&format!(
                "\n<aside class=\"footnote\" epub:type=\"footnote\" role=\"doc-footnote\" id=\"{}\">\n{}{}\n</aside>\n",
                escape_xml(&note_anchor),
                body.trim(),
                backlink_html
            ));
        }

        output
    }

    fn extract_markdown_definitions(&mut self, page: &str, page_index: usize) -> String {
        let definition_re = &*MD_DEF_RE;
        let lines = page.lines().collect::<Vec<_>>();
        let mut cleaned = Vec::with_capacity(lines.len());
        let mut index = 0_usize;
        let mut in_fence = false;

        while index < lines.len() {
            let line = lines[index];
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
                cleaned.push(line.to_owned());
                index += 1;
                continue;
            }

            if !in_fence {
                if let Some(captures) = definition_re.captures(line) {
                    let label = captures
                        .get(1)
                        .map(|value| value.as_str().trim())
                        .unwrap_or("");
                    let mut body = captures
                        .get(2)
                        .map(|value| value.as_str().trim().to_owned())
                        .unwrap_or_default();
                    index += 1;
                    while index < lines.len() {
                        let continuation = lines[index];
                        if continuation.trim().is_empty() {
                            break;
                        }
                        let indented = continuation.starts_with("    ")
                            || continuation.starts_with('\t')
                            || continuation.starts_with("   ");
                        if !indented && !definition_re.is_match(continuation) {
                            break;
                        }
                        if definition_re.is_match(continuation) {
                            break;
                        }
                        if !body.is_empty() {
                            body.push('\n');
                        }
                        body.push_str(continuation.trim_start());
                        index += 1;
                    }
                    let display = self.next_markdown_display();
                    self.add_note(
                        format!("md:{label}"),
                        display,
                        body.trim().to_owned(),
                        page_index,
                    );
                    continue;
                }
            }

            cleaned.push(line.to_owned());
            index += 1;
        }

        cleaned.join("\n")
    }

    fn extract_trailing_superscript_definitions(
        &mut self,
        page: &str,
        page_index: usize,
    ) -> String {
        let definition_re = &*SUP_DEF_RE;
        let mut lines = page.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
        let mut index = lines.len();

        loop {
            while index > 0 && lines[index - 1].trim().is_empty() {
                index -= 1;
            }
            if index == 0 {
                break;
            }
            let line = lines[index - 1].trim();
            let Some(captures) = definition_re.captures(line) else {
                break;
            };
            let label = captures.get(1).map(|value| value.as_str()).unwrap_or("");
            let body = captures
                .get(2)
                .map(|value| value.as_str().trim())
                .unwrap_or("");
            // A line that mentions another marker is an affiliation/footnote line
            // with multiple labels, not a single bottom-of-page definition.
            if body.contains("$^{") || body.is_empty() {
                break;
            }
            self.add_note(
                format!("sup:{label}"),
                label.to_owned(),
                body.to_owned(),
                page_index,
            );
            lines.remove(index - 1);
            index = lines.len().min(index - 1);
        }

        lines.join("\n")
    }

    fn next_markdown_display(&mut self) -> String {
        self.markdown_counter += 1;
        self.markdown_counter.to_string()
    }

    fn add_note(&mut self, key: String, display: String, markdown: String, origin_page: usize) {
        let note_id = self.notes.len();
        self.by_key
            .entry(key.clone())
            .or_default()
            .push((origin_page, note_id));
        self.notes.push(Note {
            display,
            markdown,
            origin_page,
        });
    }

    fn lookup_note(&self, key: &str, page_index: usize) -> Option<usize> {
        let candidates = self.by_key.get(key)?;
        nearest_candidate(candidates, page_index)
    }

    fn lookup_sup_note(&self, label: &str, page_index: usize) -> Option<usize> {
        let key = format!("sup:{label}");
        let candidates = self.by_key.get(&key)?;
        let nearby = candidates
            .iter()
            .copied()
            .filter(|(origin_page, _)| origin_page.abs_diff(page_index) <= 1)
            .collect::<Vec<_>>();
        nearest_candidate(&nearby, page_index)
    }
}

fn nearest_candidate(candidates: &[(usize, usize)], page_index: usize) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    candidates
        .iter()
        .min_by_key(|(origin_page, note_id)| {
            let distance = if *origin_page == page_index {
                0
            } else {
                (origin_page.abs_diff(page_index)).max(1)
            };
            // Prefer the same page, then the nearest definition, preferring a
            // slightly earlier page when distances tie.
            let earlier_bias = if *origin_page <= page_index { 0 } else { 1 };
            (distance, earlier_bias, *note_id)
        })
        .map(|(_, note_id)| *note_id)
}

fn is_exponent_position(text_before: &str) -> bool {
    let Some(last) = text_before.chars().last() else {
        return false;
    };
    if last.is_ascii_digit() {
        return true;
    }

    let trimmed = text_before.trim_end();
    let mut word_start = trimmed.len();
    for (index, ch) in trimmed.char_indices().rev() {
        if ch.is_alphabetic() || matches!(ch, '°' | 'µ' | '℃' | '℉') {
            word_start = index;
        } else {
            break;
        }
    }
    if word_start == trimmed.len() {
        return false;
    }

    let word = &trimmed[word_start..];
    if word.chars().count() == 1 && word.chars().all(|ch| ch.is_alphabetic()) {
        return true;
    }

    let lowered = word.to_lowercase();
    if !is_unit_word(&lowered) {
        return false;
    }
    let before = trimmed[..word_start].trim_end();
    before.is_empty()
        || before
            .chars()
            .last()
            .is_some_and(|ch| ch.is_ascii_digit() || matches!(ch, ')' | ']'))
}

fn is_unit_word(word: &str) -> bool {
    matches!(
        word,
        "m" | "cm"
            | "mm"
            | "km"
            | "dm"
            | "ft"
            | "in"
            | "s"
            | "h"
            | "kg"
            | "g"
            | "mg"
            | "l"
            | "ml"
            | "cl"
            | "dl"
            | "lb"
            | "oz"
            | "yd"
            | "mi"
            | "min"
            | "sec"
            | "hr"
            | "hz"
            | "kpa"
            | "mpa"
            | "mph"
            | "kph"
            | "kwh"
            | "v"
            | "w"
            | "a"
            | "j"
            | "pa"
            | "°c"
            | "°f"
            | "℃"
            | "℉"
    )
}

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::FootnoteStore;

    fn render_plain(markdown: &str) -> String {
        format!("<p>{}</p>", markdown.trim())
    }

    #[test]
    fn extracts_superscript_note_and_replaces_reference() {
        let mut pages = vec![
            "Body text ends here.\n\n$^{1}$ A note body.".to_owned(),
            "And the sentence continues with a reference$^{1}$.".to_owned(),
        ];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        assert!(!pages[0].contains("$^{1}$ A note body"));
        store.tokenize_references(&mut pages);

        let html = render_plain(&pages[1]);
        let resolved = store.resolve_chapter_html(html, 1, render_plain);
        assert!(resolved.contains("href=\"#chapter-001-note-0\""));
        assert!(resolved.contains("epub:type=\"noteref\""));
        assert!(resolved.contains("A note body."));
        assert!(resolved.contains("epub:type=\"footnote\""));
        assert!(resolved.contains("role=\"doc-backlink\""));
        assert!(!resolved.contains("BAEGUNFN"));
    }

    #[test]
    fn extracts_markdown_note_and_links_back() {
        let mut pages = vec![
            "[^0]: Meaning that what it told was dry.".to_owned(),
            "The Mouse was the driest thing she knew.[^0]".to_owned(),
        ];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        store.tokenize_references(&mut pages);

        let html = render_plain(&pages[1]);
        let resolved = store.resolve_chapter_html(html, 2, render_plain);
        assert!(resolved.contains(">1</a></sup>"));
        assert!(resolved.contains("href=\"#chapter-002-note-0\""));
        assert!(resolved.contains("Meaning that what it told was dry."));
        assert!(resolved.contains("role=\"doc-backlink\""));
    }

    #[test]
    fn keeps_orphan_definition_in_its_chapter() {
        let mut pages = vec!["Title\n\n[^0]: * Corresponding author.".to_owned()];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        store.tokenize_references(&mut pages);

        let html = render_plain(&pages[0]);
        let resolved = store.resolve_chapter_html(html, 1, render_plain);
        assert!(resolved.contains("Corresponding author."));
        assert!(!resolved.contains("epub:type=\"noteref\""));
        assert!(resolved.contains("epub:type=\"footnote\""));
    }

    #[test]
    fn repeated_labels_pair_with_nearest_page() {
        let mut pages = vec![
            "First chapter text$^{1}$.\n\n$^{1}$ First note.".to_owned(),
            "Unrelated page.".to_owned(),
            "Second chapter text$^{1}$.\n\n$^{1}$ Second note.".to_owned(),
        ];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        store.tokenize_references(&mut pages);

        let first = store.resolve_chapter_html(render_plain(&pages[0]), 1, render_plain);
        let second = store.resolve_chapter_html(render_plain(&pages[2]), 2, render_plain);
        assert!(first.contains("First note."));
        assert!(!first.contains("Second note."));
        assert!(second.contains("Second note."));
        assert!(!second.contains("First note."));
    }

    #[test]
    fn exponents_are_not_linked_as_footnotes() {
        let mut pages = vec![
            "$^{2}$ In the yearbook of the town.".to_owned(),
            "A garden of 20 m$^{2}$ needs little work. A field of 10$^{2}$ and towns.$^{2}$."
                .to_owned(),
        ];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        store.tokenize_references(&mut pages);

        assert!(pages[1].contains("20 m$^{2}$"));
        assert!(pages[1].contains("10$^{2}$"));
        assert!(pages[1].contains("towns.BAEGUNFNREF0K"));

        let resolved = store.resolve_chapter_html(render_plain(&pages[1]), 1, render_plain);
        assert_eq!(resolved.matches("epub:type=\"noteref\"").count(), 1);
        assert!(resolved.contains("In the yearbook of the town."));
    }

    #[test]
    fn definition_more_than_one_page_away_is_not_linked() {
        let mut pages = vec![
            "$^{2}$ In the yearbook of the town.".to_owned(),
            "A page in between.".to_owned(),
            "Another page in between.".to_owned(),
            "A field of towns.$^{2}$".to_owned(),
        ];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        store.tokenize_references(&mut pages);

        assert!(pages[3].contains("towns.$^{2}$"));
        assert!(!pages[3].contains("BAEGUNFNREF"));
    }

    #[test]
    fn second_same_page_reference_is_left_as_written() {
        let mut pages = vec![
            "The towns.$^{2}$ and villages.$^{2}$ are quiet.\n\n$^{2}$ In the yearbook of the town."
                .to_owned(),
        ];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        store.tokenize_references(&mut pages);

        assert_eq!(pages[0].matches("BAEGUNFNREF").count(), 1);
        assert!(pages[0].contains("villages.$^{2}$"));
    }

    #[test]
    fn affiliation_line_with_multiple_markers_is_not_a_note_definition() {
        let mut pages =
            vec!["$^{1}$ Institute for Small Roads, $^{2}$ Fence Laboratory".to_owned()];
        let mut store = FootnoteStore::new();
        store.extract_from_pages(&mut pages);
        store.tokenize_references(&mut pages);
        assert!(pages[0].contains("$^{1}$ Institute for Small Roads"));
        assert!(pages[0].contains("$^{2}$ Fence Laboratory"));
    }
}
