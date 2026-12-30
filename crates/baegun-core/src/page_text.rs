use crate::models::OcrPage;
use std::collections::HashSet;

/// Joins normalized page markdown into one continuous document.
///
/// Page breaks from OCR usually fall in the middle of a paragraph. Joining is kept
/// conservative: only plain paragraphs are candidates, a finished sentence keeps its
/// paragraph break, and a hyphen is removed only when a lower-case word continues it.
/// Running heads that OCR did not place in the header/footer fields are removed when
/// their text is known from another page.
pub(crate) fn join_pages(pages: &[OcrPage], page_markdown: &mut [String]) -> String {
    strip_missed_running_heads(pages, page_markdown);

    let mut output_blocks: Vec<String> = Vec::new();
    let mut pending_footnotes: Vec<String> = Vec::new();

    for page in page_markdown.iter() {
        let mut blocks = split_blocks(page);
        if blocks.is_empty() {
            continue;
        }

        let mut footnotes = Vec::new();
        while blocks.last().is_some_and(|block| is_footnote_block(block)) {
            if let Some(block) = blocks.pop() {
                footnotes.push(block);
            }
        }
        footnotes.reverse();

        if blocks.is_empty() {
            pending_footnotes.extend(footnotes);
            continue;
        }

        let decision = match (output_blocks.last(), blocks.first()) {
            (Some(previous), Some(next)) => join_decision(previous, next),
            _ => JoinDecision::None,
        };

        match decision {
            JoinDecision::None => {
                output_blocks.append(&mut pending_footnotes);
                output_blocks.extend(blocks);
                pending_footnotes = footnotes;
            }
            decision => {
                let previous = output_blocks.pop().unwrap_or_default();
                let next = blocks.remove(0);
                output_blocks.push(apply_join(&previous, &next, decision));
                output_blocks.append(&mut pending_footnotes);
                output_blocks.extend(blocks);
                pending_footnotes = footnotes;
            }
        }
    }

    output_blocks.extend(pending_footnotes);
    output_blocks.join("\n\n")
}

fn strip_missed_running_heads(pages: &[OcrPage], page_markdown: &mut [String]) {
    let mut known_heads = HashSet::new();
    for page in pages {
        for value in [page.header.as_deref(), page.footer.as_deref()]
            .into_iter()
            .flatten()
        {
            let normalized = normalize_head(value);
            if is_running_head_candidate(&normalized) {
                known_heads.insert(normalized);
            }
        }
    }

    if known_heads.is_empty() {
        return;
    }

    for markdown in page_markdown.iter_mut() {
        let mut lines = markdown.lines().map(ToOwned::to_owned).collect::<Vec<_>>();

        if let Some(index) = lines.iter().position(|line| !line.trim().is_empty()) {
            if line_is_running_head(&lines[index], &known_heads) {
                lines.remove(index);
            }
        }

        if let Some(index) = lines.iter().rposition(|line| !line.trim().is_empty()) {
            if line_is_running_head(&lines[index], &known_heads) {
                lines.remove(index);
            }
        }

        *markdown = lines.join("\n").trim().to_owned();
    }
}

fn normalize_head(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn is_running_head_candidate(normalized: &str) -> bool {
    !normalized.is_empty()
        && normalized.chars().count() >= 2
        && normalized.chars().any(char::is_alphabetic)
}

fn line_is_running_head(line: &str, known_heads: &HashSet<String>) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with('!')
        || trimmed.starts_with('[')
        || trimmed.starts_with('<')
        || trimmed.starts_with('|')
        || trimmed.starts_with('-')
        || trimmed.starts_with('*')
        || trimmed.starts_with('+')
        || trimmed.starts_with('>')
    {
        return false;
    }

    let normalized = normalize_head(trimmed);
    if known_heads.contains(&normalized) {
        return true;
    }

    let tokens = trimmed.split_whitespace().collect::<Vec<_>>();
    if tokens.len() < 2 {
        return false;
    }

    if is_page_number_token(tokens[0]) {
        let rest = normalize_head(&tokens[1..].join(" "));
        if known_heads.contains(&rest) {
            return true;
        }
    }

    if is_page_number_token(tokens[tokens.len() - 1]) {
        let rest = normalize_head(&tokens[..tokens.len() - 1].join(" "));
        if known_heads.contains(&rest) {
            return true;
        }
    }

    false
}

fn is_page_number_token(token: &str) -> bool {
    let trimmed = token.trim_matches(|ch: char| !ch.is_alphanumeric());
    if trimmed.is_empty() || trimmed.chars().count() > 8 {
        return false;
    }
    if trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        return true;
    }
    trimmed.chars().all(|ch| {
        matches!(
            ch.to_ascii_lowercase(),
            'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'
        )
    })
}

fn split_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut in_fence = false;

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            in_fence = !in_fence;
        }

        if line.trim().is_empty() && !in_fence {
            if !current.is_empty() {
                let block = current.join("\n").trim().to_owned();
                if !block.is_empty() {
                    blocks.push(block);
                }
                current.clear();
            }
        } else {
            current.push(line);
        }
    }

    if !current.is_empty() {
        let block = current.join("\n").trim().to_owned();
        if !block.is_empty() {
            blocks.push(block);
        }
    }

    blocks
}

fn is_footnote_block(block: &str) -> bool {
    let trimmed = block.trim_start();
    if let Some(rest) = trimmed.strip_prefix("$^{") {
        if let Some((label, after)) = rest.split_once("}$") {
            return !label.is_empty()
                && label.chars().all(|ch| ch.is_ascii_digit())
                && !after.trim().is_empty();
        }
    }
    if let Some(rest) = trimmed.strip_prefix("[^") {
        if let Some((label, after)) = rest.split_once("]:") {
            return !label.is_empty() && !label.contains(']') && !after.trim().is_empty();
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinDecision {
    None,
    Space,
    NoSpace,
    Dehyphenate,
}

fn join_decision(previous: &str, next: &str) -> JoinDecision {
    if !looks_like_plain_paragraph(previous) || !looks_like_plain_paragraph(next) {
        return JoinDecision::None;
    }

    let Some(next_char) = first_visible_char(next) else {
        return JoinDecision::None;
    };
    let Some(last_char) = last_significant_char(previous) else {
        return JoinDecision::None;
    };

    if last_char == '-' && previous_ends_with_split_hyphen(previous) && next_char.is_lowercase() {
        return JoinDecision::Dehyphenate;
    }

    if is_terminal_punctuation(last_char) {
        return JoinDecision::None;
    }

    let strong_continuation = matches!(last_char, ',' | ';' | ':');
    let next_continues = next_char.is_lowercase()
        || next_char.is_numeric()
        || (next_char.is_alphabetic() && !next_char.is_uppercase() && !next_char.is_lowercase())
        || starts_with_english_i_pronoun(next);

    if !strong_continuation && !next_continues {
        return JoinDecision::None;
    }

    if joins_without_space(previous, next) {
        JoinDecision::NoSpace
    } else {
        JoinDecision::Space
    }
}

fn apply_join(previous: &str, next: &str, decision: JoinDecision) -> String {
    match decision {
        JoinDecision::None => format!("{}\n\n{}", previous.trim_end(), next.trim_start()),
        JoinDecision::Dehyphenate => {
            let base = previous
                .trim_end()
                .strip_suffix('-')
                .unwrap_or_else(|| previous.trim_end());
            format!("{}{}", base, next.trim_start())
        }
        JoinDecision::Space => {
            format!("{} {}", previous.trim_end(), next.trim_start())
        }
        JoinDecision::NoSpace => {
            format!("{}{}", previous.trim_end(), next.trim_start())
        }
    }
}

fn looks_like_plain_paragraph(block: &str) -> bool {
    let trimmed = block.trim();
    if trimmed.is_empty() || is_footnote_block(trimmed) {
        return false;
    }
    // Multi-line blocks are typically verse, contents, addresses or other
    // line-structured text; keep their page boundaries rather than guessing.
    if block.lines().filter(|line| !line.trim().is_empty()).count() != 1 {
        return false;
    }

    let first_line = block.lines().next().unwrap_or("");
    let leading_spaces = first_line
        .chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .count();
    if leading_spaces >= 4 {
        return false;
    }

    let start = first_line.trim_start();
    !(start.is_empty()
        || start.starts_with('#')
        || start.starts_with('>')
        || start.starts_with("```")
        || start.starts_with("~~~")
        || start.starts_with('|')
        || start.starts_with("$$")
        || start.starts_with('<')
        || start.starts_with("![")
        || is_thematic_break(start)
        || is_list_line(start))
}

fn is_thematic_break(line: &str) -> bool {
    let compact = line
        .trim()
        .chars()
        .filter(|ch| *ch != ' ')
        .collect::<String>();
    compact.len() >= 3
        && (compact.chars().all(|ch| ch == '*')
            || compact.chars().all(|ch| ch == '-')
            || compact.chars().all(|ch| ch == '_'))
}

fn is_list_line(line: &str) -> bool {
    let rest = if let Some(rest) = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
    {
        Some(rest)
    } else {
        let digits = line.chars().take_while(|ch| ch.is_ascii_digit()).count();
        if digits == 0 {
            None
        } else {
            let after = &line[digits..];
            after
                .strip_prefix(". ")
                .or_else(|| after.strip_prefix(") "))
        }
    };
    rest.is_some()
}

fn first_visible_char(block: &str) -> Option<char> {
    let trimmed = block.trim_start();
    for ch in trimmed.chars() {
        if matches!(ch, '*' | '_' | '`' | '“' | '"' | '«' | '\'' | '‘') {
            continue;
        }
        return Some(ch);
    }
    None
}

fn last_significant_char(block: &str) -> Option<char> {
    block
        .trim_end()
        .chars()
        .rev()
        .find(|ch| !ch.is_whitespace() && !is_closing_mark(*ch))
}

fn is_closing_mark(ch: char) -> bool {
    matches!(
        ch,
        '"' | '\'' | '”' | '’' | '»' | ')' | ']' | '}' | '*' | '_'
    )
}

fn is_terminal_punctuation(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '…' | '。' | '！' | '？')
}

fn previous_ends_with_split_hyphen(block: &str) -> bool {
    let trimmed = block.trim_end();
    let Some(base) = trimmed.strip_suffix('-') else {
        return false;
    };
    if base.ends_with('-') {
        return false;
    }
    base.chars().last().is_some_and(|ch| ch.is_alphabetic())
}

fn starts_with_english_i_pronoun(block: &str) -> bool {
    let trimmed = block.trim_start();
    let trimmed = trimmed.trim_start_matches(['*', '_', '"', '“', '\'', '‘']);
    let Some(rest) = trimmed.strip_prefix('I') else {
        return false;
    };
    rest.starts_with('\'')
        || rest.starts_with('’')
        || rest.starts_with(' ')
        || rest.starts_with(',')
}

fn joins_without_space(previous: &str, next: &str) -> bool {
    let prev_char = previous.trim_end().chars().last();
    let next_char = first_visible_char(next);
    match (prev_char, next_char) {
        (Some(prev), Some(next)) => {
            is_cjk(prev) && (is_cjk(next) || is_cjk_punctuation(prev))
                || is_cjk_punctuation(prev) && is_cjk(next)
        }
        _ => false,
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2FA1F}'
    )
}

fn is_cjk_punctuation(ch: char) -> bool {
    matches!(ch, '、' | '，' | '：' | '；' | '「' | '」' | '『' | '』')
}

#[cfg(test)]
mod tests {
    use super::{join_pages, JoinDecision};
    use crate::models::OcrPage;

    fn page(index: usize, markdown: &str, header: Option<&str>, footer: Option<&str>) -> OcrPage {
        OcrPage {
            index,
            markdown: markdown.to_owned(),
            images: Vec::new(),
            tables: Vec::new(),
            hyperlinks: Vec::new(),
            header: header.map(ToOwned::to_owned),
            footer: footer.map(ToOwned::to_owned),
            dimensions: None,
        }
    }

    fn join(pages: &[OcrPage], markdowns: &[&str]) -> String {
        let mut owned = markdowns
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>();
        join_pages(pages, &mut owned)
    }

    #[test]
    fn joins_unfinished_sentence_across_pages_with_a_space() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(
            &pages,
            &[
                "The sentence ends with an unfinished",
                "idea that continues here.",
            ],
        );
        assert_eq!(
            joined,
            "The sentence ends with an unfinished idea that continues here."
        );
    }

    #[test]
    fn keeps_paragraph_break_after_terminal_punctuation() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(
            &pages,
            &["First paragraph ends here.", "Second starts here."],
        );
        assert_eq!(joined, "First paragraph ends here.\n\nSecond starts here.");
    }

    #[test]
    fn joins_after_semicolon_even_when_next_starts_uppercase() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(&pages, &["There was one thing;", "Bill's got the other."]);
        assert_eq!(joined, "There was one thing; Bill's got the other.");
    }

    #[test]
    fn removes_hyphen_from_word_divided_across_pages() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(
            &pages,
            &[
                "Wir danken allen Helferinnen und Hel-",
                "fern, die dabei waren.",
            ],
        );
        assert_eq!(
            joined,
            "Wir danken allen Helferinnen und Helfern, die dabei waren."
        );
    }

    #[test]
    fn keeps_hyphen_when_continuation_is_not_lowercase() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(&pages, &["The out-of-", "Bounds section."]);
        assert!(joined.contains("out-of-"));
        assert!(joined.contains("Bounds"));
    }

    #[test]
    fn joins_english_pronoun_continuation() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(&pages, &["And then", "I'm here! Digging for apples."]);
        assert_eq!(joined, "And then I'm here! Digging for apples.");
    }

    #[test]
    fn does_not_insert_space_between_cjk_lines() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(&pages, &["吾輩は猫である。名前はまだ", "無い。"]);
        assert_eq!(joined, "吾輩は猫である。名前はまだ無い。");
    }

    #[test]
    fn joins_arabic_lines_with_a_space() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(
            &pages,
            &[
                "من أين تأتي الحياة؟ حسنًا! إن أردنا أن نفهم الآن وشديدة",
                "الدقّة.",
            ],
        );
        assert!(joined.contains("وشديدة الدقّة."));
    }

    #[test]
    fn does_not_join_headings_lists_or_images() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(
            &pages,
            &["An introduction heading", "# A real heading\nBody"],
        );
        assert!(joined.contains("An introduction heading\n\n# A real heading"));

        let joined = join(&pages, &["A sentence without an end", "- a list item"]);
        assert!(joined.contains("A sentence without an end\n\n- a list item"));

        let joined = join(
            &pages,
            &[
                "A sentence without an end",
                "![img-0.jpeg](../images/img-0.jpeg)",
            ],
        );
        assert!(joined.contains("A sentence without an end\n\n![img-0.jpeg]"));
    }

    #[test]
    fn does_not_join_multi_line_verse_across_pages() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(
            &pages,
            &[
                "Die, anstatt durch weise Lehren\nSich zum Guten zu bekehren,",
                "Oftmals noch darüber lachten",
            ],
        );
        assert!(joined.contains("Sich zum Guten zu bekehren,\n\nOftmals noch"));
    }

    #[test]
    fn strips_missed_running_head_from_page_start() {
        let pages = vec![
            page(0, "", Some("ALICE'S ADVENTURES"), Some("4")),
            page(1, "", Some("DOWN THE RABBIT-HOLE"), Some("5")),
            page(2, "", None, Some("9")),
        ];
        let joined = join(
            &pages,
            &[
                "The rabbit-hole went on.",
                "Next page body starts here.",
                "9 DOWN THE RABBIT-HOLE\n\ntried to fancy what the flame was.",
            ],
        );
        assert!(!joined.contains("9 DOWN THE RABBIT-HOLE"));
        assert!(joined.contains("tried to fancy what the flame was."));
    }

    #[test]
    fn footnote_block_at_page_end_does_not_block_sentence_join() {
        let pages = vec![page(0, "", None, None), page(1, "", None, None)];
        let joined = join(
            &pages,
            &[
                "Alice had learnt several things of this\n\n$^{1}$ Compare the fall of the hero.",
                "sort in her lessons in the schoolroom.",
            ],
        );
        assert!(joined.contains("several things of this sort in her lessons"));
        let footnote_pos = joined.find("Compare the fall").expect("footnote text kept");
        let sentence_pos = joined
            .find("several things of this sort")
            .expect("sentence joined");
        assert!(footnote_pos > sentence_pos);
    }

    #[test]
    fn decision_is_none_after_closing_quote_and_terminal_punctuation() {
        assert_eq!(
            super::join_decision("He said \"Hello.\"", "next paragraph starts."),
            JoinDecision::None
        );
    }
}
