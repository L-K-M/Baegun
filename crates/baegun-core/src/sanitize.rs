use std::collections::HashSet;

pub(crate) fn sanitize_html_fragment(html: &str, valid_image_targets: &HashSet<String>) -> String {
    let mut builder = ammonia::Builder::default();
    builder
        .add_generic_attributes(&["id"])
        .add_allowed_classes("aside", &["callout"])
        .add_allowed_classes("a", &["footnote-backref"])
        .add_allowed_classes("sup", &["footnote-reference", "footnote-definition-label"])
        .add_allowed_classes("div", &["footnote-definition"])
        .add_tags(&["input"])
        .add_tag_attributes("input", &["type", "checked", "disabled"])
        .set_tag_attribute_value("input", "type", "checkbox")
        .set_tag_attribute_value("input", "disabled", "disabled")
        .attribute_filter(|element, attribute, value| {
            if element.eq_ignore_ascii_case("img")
                && attribute.eq_ignore_ascii_case("src")
                && !value.starts_with("../images/")
            {
                None
            } else {
                Some(std::borrow::Cow::Borrowed(value))
            }
        });

    let sanitized = builder.clean(html).to_string();
    let sanitized = drop_invalid_images(&sanitized, valid_image_targets);
    let sanitized = unwrap_links_without_href(&sanitized, valid_image_targets);
    let sanitized = strip_inline_tags_wrapping_blocks(&sanitized);
    strip_invalid_xml_chars(&sanitized)
}

fn drop_invalid_images(html: &str, valid_image_targets: &HashSet<String>) -> String {
    let Ok(img_tag) = regex::Regex::new(r"(?i)<img\b[^>]*>") else {
        return html.to_owned();
    };
    let Ok(src_attr) = regex::Regex::new(r#"(?i)\bsrc\s*=\s*"([^"]*)""#) else {
        return html.to_owned();
    };
    let Ok(alt_attr) = regex::Regex::new(r#"(?i)\balt\s*="#) else {
        return html.to_owned();
    };

    img_tag
        .replace_all(html, |captures: &regex::Captures<'_>| {
            let tag = captures.get(0).map(|value| value.as_str()).unwrap_or("");
            let Some(src) = src_attr
                .captures(tag)
                .and_then(|values| values.get(1))
                .map(|value| value.as_str())
            else {
                return String::new();
            };
            let local_name = src.strip_prefix("../images/");
            let Some(local_name) = local_name else {
                return String::new();
            };
            if local_name.is_empty()
                || local_name.contains('/')
                || local_name.contains('\\')
                || local_name.contains("..")
                || !valid_image_targets.contains(src)
            {
                return String::new();
            }
            if alt_attr.is_match(tag) || !tag.ends_with('>') {
                return tag.to_owned();
            }

            let mut with_alt = tag[..tag.len() - 1].to_owned();
            with_alt.push_str(" alt=\"\">");
            with_alt
        })
        .to_string()
}

fn unwrap_links_without_href(html: &str, valid_image_targets: &HashSet<String>) -> String {
    let Ok(href_attr) = regex::Regex::new(r#"(?i)\bhref\s*=\s*"([^"]*)""#) else {
        return html.to_owned();
    };
    let mut output = String::with_capacity(html.len());
    let mut position = 0_usize;

    while position < html.len() {
        let Some(relative_start) = html[position..].find("<a") else {
            output.push_str(&html[position..]);
            break;
        };
        let start = position + relative_start;
        let after_name = start + 2;
        let boundary = html[after_name..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_whitespace() || ch == '/' || ch == '>');
        if !boundary {
            output.push_str(&html[position..after_name]);
            position = after_name;
            continue;
        }

        let Some(end) = html[start..].find('>').map(|index| start + index) else {
            output.push_str(&html[position..]);
            break;
        };
        output.push_str(&html[position..start]);
        let tag = &html[start..=end];
        let href = href_attr
            .captures(tag)
            .and_then(|captures| captures.get(1))
            .map(|value| value.as_str());
        let keep = href.is_some_and(|value| {
            value.starts_with('#')
                || value.starts_with("//")
                || value.starts_with("http:")
                || value.starts_with("https:")
                || value.starts_with("mailto:")
                || valid_image_targets.contains(value)
        });
        if keep {
            output.push_str(tag);
        } else if let Some(close) = html[end + 1..].find("</a>").map(|index| end + 1 + index) {
            output.push_str(&html[end + 1..close]);
            position = close + 4;
            continue;
        }
        position = end + 1;
    }

    output
}

fn strip_inline_tags_wrapping_blocks(html: &str) -> String {
    const INLINE_TAGS: &[&str] = &[
        "abbr", "b", "cite", "code", "del", "dfn", "em", "i", "ins", "kbd", "mark", "q", "s",
        "samp", "small", "span", "strong", "sub", "sup", "u", "var",
    ];
    const BLOCK_TAGS: &[&str] = &[
        "aside",
        "blockquote",
        "dd",
        "details",
        "div",
        "dl",
        "dt",
        "figcaption",
        "figure",
        "footer",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hr",
        "li",
        "main",
        "nav",
        "ol",
        "p",
        "pre",
        "section",
        "summary",
        "table",
        "tbody",
        "td",
        "tfoot",
        "th",
        "thead",
        "tr",
        "ul",
    ];

    let Ok(tag_regex) = regex::Regex::new(r"<[^>]+>") else {
        return html.to_owned();
    };
    let mut tags = Vec::new();
    for matched in tag_regex.find_iter(html) {
        let token = matched.as_str();
        let inner = token
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim_start_matches('/')
            .trim();
        let name = inner
            .split(|ch: char| ch.is_ascii_whitespace() || ch == '/' || ch == '>')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        tags.push((matched.start(), matched.end(), token, name));
    }

    let mut inline_stack: Vec<(String, usize)> = Vec::new();
    let mut invalid_opens = std::collections::HashSet::new();
    let mut close_to_open = std::collections::HashMap::new();

    for (token_index, (_, _, token, name)) in tags.iter().enumerate() {
        if token.starts_with("</") {
            if let Some(stack_index) = inline_stack
                .iter()
                .rposition(|(open_name, _)| open_name == name)
            {
                let (_, open_index) = inline_stack.remove(stack_index);
                close_to_open.insert(token_index, open_index);
            }
            continue;
        }
        if token.starts_with("<!") || token.ends_with("/>") {
            continue;
        }

        if BLOCK_TAGS.contains(&name.as_str()) {
            for (_, open_index) in &inline_stack {
                invalid_opens.insert(*open_index);
            }
        }
        if INLINE_TAGS.contains(&name.as_str()) {
            inline_stack.push((name.clone(), token_index));
        }
    }

    let invalid_closes = close_to_open
        .into_iter()
        .filter_map(|(close_index, open_index)| {
            invalid_opens.contains(&open_index).then_some(close_index)
        })
        .collect::<std::collections::HashSet<_>>();
    let invalid_opens = invalid_opens;

    let mut output = String::with_capacity(html.len());
    let mut position = 0_usize;
    for (token_index, (start, end, _, _)) in tags.iter().enumerate() {
        output.push_str(&html[position..*start]);
        if !invalid_opens.contains(&token_index) && !invalid_closes.contains(&token_index) {
            output.push_str(&html[*start..*end]);
        }
        position = *end;
    }
    output.push_str(&html[position..]);
    output
}

pub(crate) fn strip_invalid_xml_chars(input: &str) -> String {
    input
        .chars()
        .filter(|ch| {
            matches!(ch, '\t' | '\n' | '\r')
                || (' '..='\u{d7ff}').contains(ch)
                || ('\u{e000}'..='\u{fffd}').contains(ch)
                || ('\u{10000}'..='\u{10ffff}').contains(ch)
        })
        .collect()
}

pub(crate) fn xml_escape(input: &str) -> String {
    strip_invalid_xml_chars(input)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(crate) fn is_valid_language_tag(input: &str) -> bool {
    let tag = input.trim();
    if tag.is_empty()
        || tag.len() > 100
        || tag.starts_with('-')
        || tag.ends_with('-')
        || tag.contains("--")
        || !tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return false;
    }

    let parts = tag.split('-').collect::<Vec<_>>();
    let mut index = 0_usize;
    let primary = parts[index];
    if primary.eq_ignore_ascii_case("x") {
        return parse_private_use(&parts, 1);
    }
    if !(2..=8).contains(&primary.len()) || !is_alpha(primary) {
        return false;
    }
    index += 1;

    if primary.len() <= 3 {
        let mut extlang_count = 0_usize;
        while index < parts.len()
            && parts[index].len() == 3
            && is_alpha(parts[index])
            && extlang_count < 2
        {
            index += 1;
            extlang_count += 1;
        }
    }

    if index < parts.len() && parts[index].len() == 4 && is_alpha(parts[index]) {
        index += 1;
    }
    if index < parts.len()
        && ((parts[index].len() == 2 && is_alpha(parts[index]))
            || (parts[index].len() == 3 && is_digits(parts[index])))
    {
        index += 1;
    }

    while index < parts.len() && is_variant(parts[index]) {
        index += 1;
    }
    while index < parts.len() && is_extension_singleton(parts[index]) {
        index += 1;
        let extension_start = index;
        while index < parts.len()
            && (2..=8).contains(&parts[index].len())
            && is_alphanumeric(parts[index])
        {
            index += 1;
        }
        if index == extension_start {
            return false;
        }
    }

    if index < parts.len() && parts[index].eq_ignore_ascii_case("x") {
        return parse_private_use(&parts, index + 1);
    }

    index == parts.len()
}

fn parse_private_use(parts: &[&str], mut index: usize) -> bool {
    let start = index;
    while index < parts.len()
        && (1..=8).contains(&parts[index].len())
        && is_alphanumeric(parts[index])
    {
        index += 1;
    }
    index == parts.len() && index > start
}

fn is_variant(part: &str) -> bool {
    ((5..=8).contains(&part.len()) && is_alphanumeric(part))
        || (part.len() == 4
            && part
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_digit())
            && is_alphanumeric(part))
}

fn is_extension_singleton(part: &str) -> bool {
    part.len() == 1
        && !part.eq_ignore_ascii_case("x")
        && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn is_alpha(part: &str) -> bool {
    part.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn is_digits(part: &str) -> bool {
    part.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_alphanumeric(part: &str) -> bool {
    part.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::{is_valid_language_tag, sanitize_html_fragment, xml_escape};
    use std::collections::HashSet;

    #[test]
    fn xml_escape_removes_invalid_xml_characters() {
        assert_eq!(xml_escape("a\u{0}b & <c>"), "ab &amp; &lt;c&gt;");
    }

    #[test]
    fn language_tags_accept_common_tags_and_reject_markup() {
        assert!(is_valid_language_tag("en"));
        assert!(is_valid_language_tag("en-US"));
        assert!(is_valid_language_tag("zh-Hant"));
        assert!(!is_valid_language_tag("en\"><x"));
        assert!(!is_valid_language_tag(""));
        assert!(!is_valid_language_tag("englishlong"));
        assert!(is_valid_language_tag("de-1901"));
        assert!(is_valid_language_tag("sl-rozaj-biske"));
        assert!(is_valid_language_tag("en-a-bbb"));
        assert!(is_valid_language_tag("x-private"));
        assert!(is_valid_language_tag("en-x-twain"));
        assert!(!is_valid_language_tag("en-a"));
        assert!(!is_valid_language_tag("en--US"));
        assert!(!is_valid_language_tag("en-"));
    }

    #[test]
    fn sanitizer_removes_schema_breaking_remnants() {
        let cleaned = sanitize_html_fragment(
            "<p><a href=\"tbl-7.html\">missing table</a><a href=\"https://example.invalid/x\">external</a></p><img src=\"https://remote.invalid/track.png\"><img src=\"../images/../evil.png\"><img src=\"images/wrong-depth.png\"><img src=\"../images/unbacked.png\"><img src=\"../images/local.png\"><b><i><p>block inside formatting</p></i></b>",
            &HashSet::from([String::from("../images/local.png")]),
        );

        assert!(!cleaned.contains("tbl-7.html"));
        assert!(cleaned.contains("missing table"));
        assert!(cleaned.contains("href=\"https://example.invalid/x\""));
        assert!(!cleaned.contains("remote.invalid"));
        assert!(!cleaned.contains("../images/../evil.png"));
        assert!(!cleaned.contains("images/wrong-depth.png"));
        assert!(
            !cleaned.contains("../images/unbacked.png"),
            "valid-looking image paths must still be backed by packaged assets"
        );
        assert!(cleaned.contains("../images/local.png"));
        assert!(!cleaned.contains("<b>") && !cleaned.contains("<b "));
        assert!(!cleaned.contains("<i>") && !cleaned.contains("<i "));
        assert!(cleaned.contains("block inside formatting"));
    }
}
