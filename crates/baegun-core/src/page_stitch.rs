use regex::Regex;
use std::sync::OnceLock;

pub(crate) fn stitch_page_markdown(pages: &[String]) -> String {
    let mut output: Vec<String> = Vec::new();

    for page in pages {
        let page = strip_leading_running_head(page);
        let mut blocks = split_blocks(&page);
        if blocks.is_empty() {
            continue;
        }

        if output.is_empty() {
            output.extend(blocks);
            continue;
        }

        let mut trailing_notes = Vec::new();
        while output
            .last()
            .is_some_and(|block| is_page_footnote_block(block))
        {
            if let Some(note) = output.pop() {
                trailing_notes.insert(0, note);
            }
        }

        let join = match (output.last(), blocks.first()) {
            (Some(previous_last), Some(next_first)) => continuation_kind(previous_last, next_first),
            _ => None,
        };

        if let Some(join) = join {
            let previous_last = output.pop().unwrap_or_default();
            let next_first = blocks.remove(0);
            output.push(join_blocks(&previous_last, &next_first, join));
        }
        output.extend(trailing_notes);
        output.extend(blocks);
    }

    output.join("\n\n")
}

fn split_blocks(markdown: &str) -> Vec<String> {
    static SPLITTER: OnceLock<Regex> = OnceLock::new();
    let splitter = SPLITTER.get_or_init(|| Regex::new(r"\n\s*\n").expect("valid block pattern"));
    splitter
        .split(markdown.trim())
        .map(str::trim)
        .filter(|block| !block.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn strip_leading_running_head(markdown: &str) -> String {
    let trimmed = markdown.trim_start();
    let Some(first_line_end) = trimmed.find('\n') else {
        return if is_running_head_line(trimmed) {
            String::new()
        } else {
            trimmed.to_owned()
        };
    };
    let first_line = &trimmed[..first_line_end];
    if !is_running_head_line(first_line) {
        return trimmed.to_owned();
    }
    trimmed[first_line_end + 1..].trim_start().to_owned()
}

fn is_running_head_line(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return false;
    }
    if line.len() <= 3 && line.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }

    let Some((number, rest)) = line.split_once(char::is_whitespace) else {
        return false;
    };
    if number.is_empty()
        || number.len() > 4
        || !number.bytes().all(|byte| byte.is_ascii_digit())
        || rest.len() > 100
    {
        return false;
    }

    let letters = rest
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .collect::<Vec<_>>();
    letters.len() >= 3
        && rest.split_whitespace().count() >= 2
        && letters.iter().all(|ch| !ch.is_lowercase())
        && letters.iter().any(|ch| ch.is_uppercase())
}

fn is_page_footnote_block(block: &str) -> bool {
    let first_line = block.trim_start().lines().next().unwrap_or("");
    if first_line.starts_with("[^") && first_line.contains("]:") {
        return true;
    }

    let Some(rest) = first_line.strip_prefix("$^{") else {
        return false;
    };
    let Some(end) = rest.find("}$") else {
        return false;
    };
    let marker = &rest[..end];
    let after = &rest[end + 2..];
    !marker.is_empty()
        && marker
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '*' | '+' | '-' | ','))
        && after.chars().next().is_some_and(char::is_whitespace)
}

#[derive(Clone, Copy)]
enum JoinKind {
    Space,
    JoinWithoutSpace,
    Dehyphenate,
}

fn continuation_kind(previous: &str, next: &str) -> Option<JoinKind> {
    if is_structural_block(previous)
        || is_structural_block(next)
        || looks_like_verse(previous)
        || looks_like_verse(next)
        || looks_like_title_fragment(previous)
    {
        return None;
    }

    let end = significant_end_char(previous)?;
    let next_letter = first_letter(next)?;
    if is_hyphen(end) && (next_letter.is_lowercase() || is_caseless_letter(next_letter)) {
        return Some(JoinKind::Dehyphenate);
    }
    if is_terminal_punctuation(end) {
        return None;
    }
    if is_caseless_letter(next_letter)
        && last_letter(previous).is_some_and(is_cjk_letter)
        && is_cjk_letter(next_letter)
    {
        return Some(JoinKind::JoinWithoutSpace);
    }
    if next_letter.is_lowercase()
        || is_clause_punctuation(end)
        || is_caseless_letter(next_letter)
        || (next_letter.is_uppercase() && end.is_alphabetic())
    {
        return Some(JoinKind::Space);
    }
    None
}

fn join_blocks(previous: &str, next: &str, kind: JoinKind) -> String {
    match kind {
        JoinKind::Space => format!("{}\n{}", previous.trim_end(), next.trim_start()),
        JoinKind::JoinWithoutSpace => format!("{}{}", previous.trim_end(), next.trim_start()),
        JoinKind::Dehyphenate => {
            let without_hyphen = remove_trailing_hyphen(previous);
            format!("{}{}", without_hyphen, next.trim_start())
        }
    }
}

fn remove_trailing_hyphen(text: &str) -> String {
    let mut end = text.trim_end().to_owned();
    for hyphen in ['-', '\u{2010}', '\u{2011}'] {
        if end.ends_with(hyphen) {
            end.pop();
            break;
        }
    }
    end
}

fn is_structural_block(block: &str) -> bool {
    let first_line = block.trim_start().lines().next().unwrap_or("");
    if first_line.is_empty() {
        return true;
    }
    if first_line.starts_with('#')
        || first_line.starts_with('!')
        || first_line.starts_with('|')
        || first_line.starts_with('<')
        || first_line.starts_with('>')
        || first_line.starts_with("[^")
        || first_line.starts_with("[tbl-")
        || first_line.starts_with("```")
    {
        return true;
    }
    if matches!(first_line, "***" | "---" | "___") {
        return true;
    }
    if first_line.starts_with("- ") || first_line.starts_with("+ ") || first_line.starts_with("* ")
    {
        return true;
    }

    let digits = first_line
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .count();
    digits > 0 && first_line[digits..].starts_with(". ")
        || digits > 0 && first_line[digits..].starts_with(") ")
}

fn looks_like_verse(block: &str) -> bool {
    let lines = block
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    lines.len() >= 2
        && lines.iter().all(|line| line.chars().count() <= 100)
        && lines
            .iter()
            .filter(|line| {
                significant_end_char(line)
                    .is_some_and(|end| !is_terminal_punctuation(end) || is_clause_punctuation(end))
            })
            .count()
            >= 2
}

fn looks_like_title_fragment(block: &str) -> bool {
    let text = block.trim();
    if text.lines().count() != 1 || text.chars().count() > 120 {
        return false;
    }
    let letters = text
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .collect::<Vec<_>>();
    letters.len() >= 4
        && letters.iter().all(|ch| !ch.is_lowercase())
        && letters.iter().any(|ch| ch.is_uppercase())
}

fn first_letter(text: &str) -> Option<char> {
    text.chars().find(|ch| ch.is_alphabetic())
}

fn last_letter(text: &str) -> Option<char> {
    text.chars().rev().find(|ch| ch.is_alphabetic())
}

fn is_cjk_letter(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2e80..=0x2fff
            | 0x3040..=0x30ff
            | 0x31f0..=0x31ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xf900..=0xfaff
            | 0x20000..=0x2a6df
            | 0x2a700..=0x2ebef
    )
}

fn significant_end_char(text: &str) -> Option<char> {
    text.trim_end().chars().rev().find(|ch| {
        !matches!(
            ch,
            ')' | ']' | '}' | '"' | '\'' | '”' | '’' | '»' | '›' | '*' | '_'
        )
    })
}

fn is_hyphen(ch: char) -> bool {
    matches!(ch, '-' | '\u{2010}' | '\u{2011}')
}

fn is_terminal_punctuation(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '…' | '。' | '！' | '？' | '؟')
}

fn is_clause_punctuation(ch: char) -> bool {
    matches!(ch, ',' | ';' | ':' | '،' | '؛')
}

fn is_caseless_letter(ch: char) -> bool {
    ch.is_alphabetic() && !ch.is_lowercase() && !ch.is_uppercase()
}

#[cfg(test)]
mod tests {
    use super::stitch_page_markdown;

    fn stitched(pages: &[&str]) -> String {
        stitch_page_markdown(
            &pages
                .iter()
                .map(|page| page.to_string())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn joins_a_sentence_continued_on_the_next_page() {
        let result = stitched(&[
            "There are no mice in the air, I'm afraid, but you",
            "might catch a bat, and that's very like a mouse.",
        ]);

        assert!(result.contains("but you\nmight catch"), "{result}");
        assert!(!result.contains("but you\n\nmight catch"), "{result}");
    }

    #[test]
    fn dehyphenates_a_word_broken_at_the_page_end() {
        let result = stitched(&[
            "Wir danken allen Helferinnen und Hel-",
            "fern, die an vielen Wochenenden dabei waren.",
        ]);

        assert!(result.contains("Helfern, die"), "{result}");
        assert!(!result.contains("Hel-\n\nfern"), "{result}");
    }

    #[test]
    fn moves_a_bottom_footnote_after_the_interrupted_paragraph() {
        let result = stitched(&[
            "she had learnt several things of this\n\n$^{1}$ Compare the fall of the hero in the old ballads.",
            "sort in her lessons in the schoolroom.",
        ]);

        let continuation = result.find("of this\nsort in").expect(&result);
        let footnote = result.find("$^{1}$ Compare").expect(&result);
        assert!(continuation < footnote, "{result}");
    }

    #[test]
    fn strips_a_numeric_running_head_before_joining() {
        let result = stitched(&[
            "And she",
            "9 DOWN THE RABBIT-HOLE\n\ntried to fancy what the flame would look like.",
        ]);

        assert!(!result.contains("9 DOWN THE RABBIT-HOLE"), "{result}");
        assert!(result.contains("And she\ntried to fancy"), "{result}");
    }

    #[test]
    fn keeps_structure_and_complete_sentences_apart() {
        let result = stitched(&[
            "The paragraph is complete.",
            "# CHAPTER II\n\nA new chapter begins.",
        ]);
        assert!(result.contains("complete.\n\n# CHAPTER II"), "{result}");

        let result = stitched(&[
            "The page ends with an illustration.\n\n![img-0.jpeg](img-0.jpeg)",
            "lower-case text that must not be pulled into the image",
        ]);
        assert!(result.contains("img-0.jpeg)\n\nlower-case"), "{result}");
    }

    #[test]
    fn keeps_lists_and_tables_apart_even_when_text_is_unfinished() {
        let result = stitched(&["The recipe continues with", "- 1 cup milk\n- 1 egg"]);
        assert!(result.contains("with\n\n- 1 cup milk"), "{result}");

        let result = stitched(&[
            "The results are",
            "| Town | Count |\n| --- | --- |\n| Pity Me | 870 |",
        ]);
        assert!(result.contains("are\n\n| Town | Count |"), "{result}");
    }

    #[test]
    fn joins_uppercase_names_and_dialogue_when_the_sentence_is_unfinished() {
        let result = stitched(&[
            "this six-inch chapter is the stoneless grave of",
            "Bulkington. Let me only say that it fared with him.",
        ]);
        assert!(result.contains("grave of\nBulkington."), "{result}");

        let result = stitched(&[
            "a voice she had never heard before, \"Sure then",
            "I'm here! Digging for apples, yer honour!\"",
        ]);
        assert!(result.contains("Sure then\nI'm here!"), "{result}");
    }

    #[test]
    fn joins_caseless_scripts_but_not_terminal_japanese_sentences() {
        let result = stitched(&[
            "هي نتيجة اندماج عدد كبير من الخلايا بطريقة معقّدة وشديدة",
            "الدقّة. فالكائن البشري الراشد مؤلّف من نحو مليون مليار خليّة.",
        ]);
        assert!(result.contains("وشديدة\nالدقّة."), "{result}");

        let result = stitched(&[
            "あらゆる俗界の寵児よりも幸福である。",
            "世に住むこと二十年にして、住むに甲斐ある世と知った。",
        ]);
        assert!(result.contains("幸福である。\n\n世に住む"), "{result}");
    }

    #[test]
    fn joins_split_cjk_text_without_introducing_a_latin_word_space() {
        let result = stitched(&["山路を登りながら、こう考え", "た。次の文へ進む。"]);

        assert!(result.contains("こう考えた。"), "{result}");
        assert!(!result.contains("こう考え\nた。"), "{result}");
    }

    #[test]
    fn does_not_join_title_matter_or_verse_only_because_punctuation_is_missing() {
        let result = stitched(&[
            "# ALICE'S ADVENTURES\n\n![img-0.jpeg](img-0.jpeg)\n\nWITH ILLUSTRATIONS BY ARTHUR RACKHAM",
            "*This edition was first published in the United Kingdom in 1907.*",
        ]);
        assert!(result.contains("RACKHAM\n\n*This edition"), "{result}");

        let result = stitched(&[
            "Die, anstatt durch weise Lehren\nSich zum Guten zu bekehren,",
            "Oftmals noch darüber lachten\nUnd sich heimlich lustig machten.",
        ]);
        assert!(result.contains("bekehren,\n\nOftmals"), "{result}");
    }
}
