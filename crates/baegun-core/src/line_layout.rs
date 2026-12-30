use regex::Regex;
use std::sync::LazyLock;

static DATE_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\d{1,2}\.\s+\p{L}+\.?\s+\d{4}\.?$").expect("valid date line regex")
});

static CONTENTS_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:[ivxlcdm]+|\d+)[.)]?\s+.*(?:\.\s*){3,}(?:[0-9]+|[ivxlcdm]+)\s*$")
        .expect("valid contents line regex")
});

/// Prepares OCR Markdown before it is parsed into HTML.
///
/// OCR returns verse, contents entries, addresses and date lines as consecutive
/// lines without blank lines between them. Markdown treats those single newlines as
/// soft breaks and runs the lines together. Short line blocks get explicit hard
/// breaks, while date lines are escaped so `12. März 1987` does not become an ordered
/// list. Code fences, tables, lists, headings and long wrapped prose are left alone.
pub(crate) fn prepare_markdown(markdown: &str) -> String {
    let mut output: Vec<String> = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let mut in_fence = false;

    for line in markdown.lines() {
        let trimmed_start = line.trim_start();
        let is_fence = trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~");

        if is_fence {
            in_fence = !in_fence;
        }

        if line.trim().is_empty() && !in_fence {
            if !block.is_empty() {
                flush_block(&mut block, &mut output);
            }
            output.push(String::new());
        } else {
            block.push(line);
        }
    }

    if !block.is_empty() {
        flush_block(&mut block, &mut output);
    }

    output.join("\n")
}

fn flush_block(block: &mut Vec<&str>, output: &mut Vec<String>) {
    let lines = block
        .iter()
        .map(|line| escape_date_line(line))
        .collect::<Vec<_>>();
    block.clear();

    let is_fence = lines.first().is_some_and(|line| {
        line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~")
    });
    if is_fence || lines.len() < 2 || starts_structural_block(&lines) {
        output.extend(lines);
        return;
    }

    if is_contents_block(&lines) || is_short_line_block(&lines) {
        for (index, line) in lines.iter().enumerate() {
            if index + 1 < lines.len() {
                output.push(format!("{}  ", line.trim_end()));
            } else {
                output.push(line.clone());
            }
        }
    } else {
        output.extend(lines);
    }
}

fn escape_date_line(line: &str) -> String {
    if !DATE_LINE_RE.is_match(line.trim()) {
        return line.to_owned();
    }
    let Some(period) = line.find('.') else {
        return line.to_owned();
    };
    let mut escaped = line.to_owned();
    escaped.insert(period, '\\');
    escaped
}

fn starts_structural_block(lines: &[String]) -> bool {
    let Some(first) = lines.first() else {
        return false;
    };
    let start = first.trim_start();
    start.is_empty()
        || start.starts_with('#')
        || start.starts_with('>')
        || start.starts_with('|')
        || start.starts_with('<')
        || start.starts_with("$$")
        || start.starts_with("![")
        || start.starts_with("- ")
        || start.starts_with("* ")
        || start.starts_with("+ ")
        || is_thematic_break(start)
        || is_ordered_list_line(start)
}

fn is_contents_block(lines: &[String]) -> bool {
    let matching = lines
        .iter()
        .filter(|line| CONTENTS_LINE_RE.is_match(line.trim()))
        .count();
    matching >= 2
}

fn is_short_line_block(lines: &[String]) -> bool {
    let mut total_words = 0_usize;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 60 {
            return false;
        }
        total_words += trimmed.split_whitespace().count();
    }
    total_words <= lines.len() * 9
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

fn is_ordered_list_line(line: &str) -> bool {
    let digits = line.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits == 0 {
        return false;
    }
    let after = &line[digits..];
    after.starts_with(". ") || after.starts_with(") ")
}

#[cfg(test)]
mod tests {
    use super::prepare_markdown;

    #[test]
    fn keeps_poem_lines_on_separate_lines() {
        let markdown = "How doth the little crocodile\nImprove his shining tail,\nAnd pour the waters of the Nile\nOn every golden scale!";
        let prepared = prepare_markdown(markdown);
        assert!(prepared.contains("crocodile  \nImprove"));
        assert!(prepared.contains("tail,  \nAnd"));
        assert!(prepared.contains("Nile  \nOn"));
        assert!(!prepared.contains("scale!  \n"));
    }

    #[test]
    fn keeps_contents_entries_on_separate_lines() {
        let markdown = "I. DOWN THE RABBIT-HOLE . . . . . . . . . . 3\nII. THE POOL OF TEARS . . . . . . . . . . 14\nIII. A CAUCUS-RACE . . . . . . . . . . 25";
        let prepared = prepare_markdown(markdown);
        assert!(prepared.contains("3  \nII."));
        assert!(prepared.contains("14  \nIII."));
    }

    #[test]
    fn keeps_address_lines_apart() {
        let markdown = "Anna Muster\nBeispielweg 3\n8000 Zürich";
        let prepared = prepare_markdown(markdown);
        assert!(prepared.contains("Muster  \nBeispielweg"));
        assert!(prepared.contains("3  \n8000"));
    }

    #[test]
    fn escapes_date_line_that_would_become_a_list() {
        assert_eq!(prepare_markdown("12. März 1987"), r"12\. März 1987");
    }

    #[test]
    fn leaves_ordinary_prose_tables_lists_and_code_alone() {
        let markdown = "A single prose paragraph stays on one line.\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n- one item\n  - nested item\n\n```\ncode line one\ncode line two\n```";
        let prepared = prepare_markdown(markdown);
        assert!(prepared.contains("A single prose paragraph stays on one line."));
        assert!(prepared.contains("| a | b |\n| --- | --- |"));
        assert!(prepared.contains("- one item\n  - nested item"));
        assert!(prepared.contains("code line one\ncode line two"));
    }

    #[test]
    fn leaves_long_wrapped_prose_without_hard_breaks() {
        let line_one =
            "This is a long wrapped prose line that fills most of the measure and continues";
        let line_two = "onto a second line without any verse-like structure or address layout.";
        assert!(line_one.chars().count() > 60);
        let prepared = prepare_markdown(&format!("{line_one}\n{line_two}"));
        assert_eq!(prepared, format!("{line_one}\n{line_two}"));
    }
}
