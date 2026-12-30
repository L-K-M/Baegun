use regex::Regex;
use std::sync::LazyLock;

static FIGURE_CAPTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<p>\s*(<img\b[^>]*?/?>)\s*</p>\s*<p>\s*((?:Figure|Fig\.)\s+\d+[.:].*?)</p>")
        .expect("valid figure caption regex")
});

static TABLE_CAPTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)(<table\b[^>]*>.*?</table>)\s*<p>\s*(Table\s+\d+[.:].*?)</p>")
        .expect("valid table caption regex")
});

/// Groups an image or table with an immediately following caption paragraph.
///
/// OCR emits captions as ordinary paragraphs (`Figure 1: ...`, `Table 1: ...`), so
/// when one directly follows a single-image paragraph or a table it becomes a
/// `<figure>` with `<figcaption>`. Prose that merely mentions a table or figure
/// number is left alone.
pub(crate) fn group_captions(html: String) -> String {
    let with_figures = FIGURE_CAPTION_RE
        .replace_all(&html, |captures: &regex::Captures<'_>| {
            let image = &captures[1];
            let caption = &captures[2];
            format!("<figure class=\"figure\">{image}<figcaption>{caption}</figcaption></figure>")
        })
        .into_owned();

    TABLE_CAPTION_RE
        .replace_all(&with_figures, |captures: &regex::Captures<'_>| {
            let table = &captures[1];
            let caption = &captures[2];
            format!("<figure class=\"table\">{table}<figcaption>{caption}</figcaption></figure>")
        })
        .into_owned()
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
    fn leaves_prose_that_mentions_a_table_or_figure_alone() {
        let html = "<p>Table 1 lists all towns.</p>\n<p>Figure 2 shows the same result.</p>";
        assert_eq!(group_captions(html.to_owned()), html);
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
}
