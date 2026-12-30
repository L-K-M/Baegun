use regex::Regex;
use std::sync::LazyLock;

static IMAGE_MD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("valid inline image markdown regex")
});

static SIMPLE_SCRIPT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*([\^_])\s*(?:\{([^{}]*)\}|([A-Za-z0-9]))\s*$")
        .expect("valid simple script regex")
});

/// Renders one TeX math span as HTML/MathML.
///
/// Simple superscripts and subscripts become ordinary `<sup>`/`<sub>` so every
/// reader shows them. Everything else becomes MathML with the original TeX in
/// `alttext`; unsupported commands fall back to their name instead of leaking raw
/// TeX into the paragraph.
pub(crate) fn render_math(tex: &str, display: bool) -> String {
    let without_images = IMAGE_MD_RE.replace_all(tex, "1");
    if let Some(captures) = SIMPLE_SCRIPT_RE.captures(&without_images) {
        let marker = captures.get(1).map(|value| value.as_str()).unwrap_or("^");
        let content = captures
            .get(2)
            .or_else(|| captures.get(3))
            .map(|value| value.as_str())
            .unwrap_or("");
        if !content.contains('\\') && !content.contains('$') {
            let tag = if marker == "_" { "sub" } else { "sup" };
            return format!("<{tag}>{}</{tag}>", escape_xml(content.trim()));
        }
    }

    let source = without_images.trim();
    let mut parser = TexParser {
        chars: source.chars().collect(),
        pos: 0,
    };
    let body = parser.parse_sequence(None);
    let body = if body.is_empty() {
        String::from("<mrow></mrow>")
    } else {
        format!("<mrow>{body}</mrow>")
    };
    let display_attr = if display { "block" } else { "inline" };
    format!(
        "<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"{display_attr}\" alttext=\"{}\">{body}</math>",
        escape_xml(tex.trim())
    )
}

struct TexParser {
    chars: Vec<char>,
    pos: usize,
}

impl TexParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, expected: char) {
        if self.peek() == Some(expected) {
            self.pos += 1;
        }
    }

    fn parse_sequence(&mut self, stop: Option<char>) -> String {
        let mut output = String::new();
        loop {
            self.skip_space();
            match self.peek() {
                None => break,
                Some(ch) if Some(ch) == stop => break,
                Some('}') if stop.is_none() => break,
                _ => {}
            }
            let before = self.pos;
            let node = self.parse_atom();
            if !node.is_empty() {
                output.push_str(&node);
            }
            if self.pos == before {
                self.pos += 1;
            }
        }
        output
    }

    fn parse_atom(&mut self) -> String {
        self.skip_space();
        let base = match self.peek() {
            None => return String::new(),
            Some('^' | '_') => String::from("<mrow></mrow>"),
            Some('{') => {
                self.pos += 1;
                let inner = self.parse_sequence(Some('}'));
                self.eat('}');
                format!("<mrow>{inner}</mrow>")
            }
            Some('}') => return String::new(),
            Some('\\') => {
                self.pos += 1;
                self.parse_command()
            }
            Some(ch) if ch.is_ascii_digit() => {
                let mut number = String::new();
                while let Some(current) = self.peek() {
                    let decimal_point = current == '.'
                        && !number.contains('.')
                        && self
                            .chars
                            .get(self.pos + 1)
                            .is_some_and(|next| next.is_ascii_digit());
                    if current.is_ascii_digit() || decimal_point {
                        number.push(current);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                format!("<mn>{}</mn>", escape_xml(&number))
            }
            Some(ch) if ch.is_alphabetic() => {
                self.pos += 1;
                format!("<mi>{}</mi>", escape_xml(&ch.to_string()))
            }
            Some(ch) => {
                self.pos += 1;
                render_operator(ch)
            }
        };
        self.parse_scripts(base)
    }

    fn parse_scripts(&mut self, base: String) -> String {
        let mut subscript = None;
        let mut superscript = None;
        loop {
            self.skip_space();
            match self.peek() {
                Some('^') => {
                    self.pos += 1;
                    superscript = Some(self.parse_argument());
                }
                Some('_') => {
                    self.pos += 1;
                    subscript = Some(self.parse_argument());
                }
                _ => break,
            }
        }

        match (subscript, superscript) {
            (Some(sub), Some(sup)) => format!("<msubsup>{base}{sub}{sup}</msubsup>"),
            (Some(sub), None) => format!("<msub>{base}{sub}</msub>"),
            (None, Some(sup)) => format!("<msup>{base}{sup}</msup>"),
            (None, None) => base,
        }
    }

    fn parse_argument(&mut self) -> String {
        self.skip_space();
        if self.peek() == Some('{') {
            self.pos += 1;
            let inner = self.parse_sequence(Some('}'));
            self.eat('}');
            format!("<mrow>{inner}</mrow>")
        } else {
            self.parse_atom()
        }
    }

    fn parse_command(&mut self) -> String {
        let Some(first) = self.peek() else {
            return String::new();
        };
        if !first.is_alphabetic() {
            self.pos += 1;
            return match first {
                ',' => String::from("<mspace width=\"0.167em\"/>"),
                ';' => String::from("<mspace width=\"0.278em\"/>"),
                ':' => String::from("<mspace width=\"0.222em\"/>"),
                '!' => String::new(),
                ' ' => String::from("<mspace width=\"0.25em\"/>"),
                '{' => String::from("<mo>{</mo>"),
                '}' => String::from("<mo>}</mo>"),
                '%' => String::from("<mo>%</mo>"),
                '&' => String::from("<mo>&amp;</mo>"),
                '#' => String::from("<mo>#</mo>"),
                '_' => String::from("<mo>_</mo>"),
                '|' => String::from("<mo>‖</mo>"),
                other => format!("<mo>{}</mo>", escape_xml(&other.to_string())),
            };
        }

        let mut name = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_alphabetic() {
                name.push(ch);
                self.pos += 1;
            } else {
                break;
            }
        }

        match name.as_str() {
            "frac" | "dfrac" | "tfrac" => {
                let numerator = self.parse_argument();
                let denominator = self.parse_argument();
                format!("<mfrac>{numerator}{denominator}</mfrac>")
            }
            "sqrt" => {
                self.skip_space();
                let mut index = None;
                if self.peek() == Some('[') {
                    self.pos += 1;
                    let inner = self.parse_sequence(Some(']'));
                    self.eat(']');
                    index = Some(format!("<mrow>{inner}</mrow>"));
                }
                let radicand = self.parse_argument();
                match index {
                    Some(index) => format!("<mroot>{radicand}{index}</mroot>"),
                    None => format!("<msqrt>{radicand}</msqrt>"),
                }
            }
            "text" | "textrm" | "textit" | "textbf" | "mbox" => {
                let raw = self.read_raw_argument();
                format!("<mtext>{}</mtext>", escape_xml(&raw))
            }
            "mathrm" | "mathbf" | "mathit" | "mathsf" | "mathtt" | "mathcal" | "mathbb" => {
                let raw = self.read_raw_argument();
                let variant = match name.as_str() {
                    "mathbf" => "bold",
                    "mathit" => "italic",
                    "mathsf" => "sans-serif",
                    "mathtt" => "monospace",
                    "mathcal" => "script",
                    "mathbb" => "double-struck",
                    _ => "normal",
                };
                format!("<mi mathvariant=\"{variant}\">{}</mi>", escape_xml(&raw))
            }
            "operatorname" => {
                let raw = self.read_raw_argument();
                format!("<mo>{}</mo>", escape_xml(&raw))
            }
            "hat" | "widehat" => self.accent("^"),
            "bar" | "overline" => self.accent("¯"),
            "vec" => self.accent("→"),
            "tilde" | "widetilde" => self.accent("~"),
            "dot" => self.accent("˙"),
            "ddot" => self.accent("¨"),
            "tag" => {
                let raw = self.read_raw_argument();
                format!(
                    "<mspace width=\"2em\"/><mtext>({})</mtext>",
                    escape_xml(&raw)
                )
            }
            "left" | "right" | "middle" | "big" | "Big" | "bigg" | "Bigg" => self.parse_delimiter(),
            "limits" | "nolimits" | "displaystyle" | "textstyle" | "scriptstyle"
            | "scriptscriptstyle" => String::new(),
            "quad" => String::from("<mspace width=\"1em\"/>"),
            "qquad" => String::from("<mspace width=\"2em\"/>"),
            _ => match symbol_for_command(&name) {
                Some((symbol, true)) => format!("<mo>{}</mo>", escape_xml(symbol)),
                Some((symbol, false)) => format!("<mi>{}</mi>", escape_xml(symbol)),
                None => format!("<mi>{}</mi>", escape_xml(&name)),
            },
        }
    }

    fn accent(&mut self, mark: &str) -> String {
        let base = self.parse_argument();
        format!(
            "<mover accent=\"true\">{base}<mo>{}</mo></mover>",
            escape_xml(mark)
        )
    }

    fn read_raw_argument(&mut self) -> String {
        self.skip_space();
        if self.peek() == Some('{') {
            self.pos += 1;
            let mut depth = 1_usize;
            let mut raw = String::new();
            while let Some(ch) = self.next() {
                if ch == '{' {
                    depth += 1;
                    raw.push(ch);
                } else if ch == '}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    raw.push(ch);
                } else {
                    raw.push(ch);
                }
            }
            raw
        } else {
            self.next().map(|ch| ch.to_string()).unwrap_or_default()
        }
    }

    fn parse_delimiter(&mut self) -> String {
        self.skip_space();
        match self.peek() {
            None => String::new(),
            Some('\\') => {
                self.pos += 1;
                match self.next() {
                    Some('{') => String::from("<mo>{</mo>"),
                    Some('}') => String::from("<mo>}</mo>"),
                    Some('|') => String::from("<mo>‖</mo>"),
                    Some(other) => format!("<mo>{}</mo>", escape_xml(&other.to_string())),
                    None => String::new(),
                }
            }
            Some(ch) => {
                self.pos += 1;
                if ch == '.' {
                    String::new()
                } else {
                    format!("<mo>{}</mo>", escape_xml(&ch.to_string()))
                }
            }
        }
    }
}

fn render_operator(ch: char) -> String {
    let rendered = match ch {
        '-' => '−',
        '*' => '∗',
        '\'' => '′',
        _ => ch,
    };
    format!("<mo>{}</mo>", escape_xml(&rendered.to_string()))
}

fn symbol_for_command(name: &str) -> Option<(&'static str, bool)> {
    let symbol = match name {
        "alpha" => ("α", false),
        "beta" => ("β", false),
        "gamma" => ("γ", false),
        "delta" => ("δ", false),
        "epsilon" | "varepsilon" => ("ε", false),
        "zeta" => ("ζ", false),
        "eta" => ("η", false),
        "theta" | "vartheta" => ("θ", false),
        "iota" => ("ι", false),
        "kappa" => ("κ", false),
        "lambda" => ("λ", false),
        "mu" => ("μ", false),
        "nu" => ("ν", false),
        "xi" => ("ξ", false),
        "pi" => ("π", false),
        "rho" => ("ρ", false),
        "sigma" => ("σ", false),
        "tau" => ("τ", false),
        "upsilon" => ("υ", false),
        "phi" | "varphi" => ("φ", false),
        "chi" => ("χ", false),
        "psi" => ("ψ", false),
        "omega" => ("ω", false),
        "Gamma" => ("Γ", false),
        "Delta" => ("Δ", false),
        "Theta" => ("Θ", false),
        "Lambda" => ("Λ", false),
        "Xi" => ("Ξ", false),
        "Pi" => ("Π", false),
        "Sigma" => ("Σ", false),
        "Phi" => ("Φ", false),
        "Psi" => ("Ψ", false),
        "Omega" => ("Ω", false),
        "partial" => ("∂", false),
        "infty" => ("∞", true),
        "to" | "rightarrow" => ("→", true),
        "leftarrow" => ("←", true),
        "leftrightarrow" => ("↔", true),
        "times" => ("×", true),
        "cdot" => ("·", true),
        "div" => ("÷", true),
        "pm" => ("±", true),
        "mp" => ("∓", true),
        "le" | "leq" => ("≤", true),
        "ge" | "geq" => ("≥", true),
        "neq" | "ne" => ("≠", true),
        "approx" => ("≈", true),
        "sim" => ("∼", true),
        "propto" => ("∝", true),
        "in" => ("∈", true),
        "notin" => ("∉", true),
        "subset" => ("⊂", true),
        "subseteq" => ("⊆", true),
        "cup" => ("∪", true),
        "cap" => ("∩", true),
        "forall" => ("∀", true),
        "exists" => ("∃", true),
        "nabla" => ("∇", false),
        "sum" => ("∑", true),
        "prod" => ("∏", true),
        "int" => ("∫", true),
        "oint" => ("∮", true),
        "lim" | "sin" | "cos" | "tan" | "log" | "ln" | "exp" | "max" | "min" | "sup" | "inf" => {
            (name_to_static(name)?, true)
        }
        "ldots" | "dots" => ("…", true),
        "cdots" => ("⋯", true),
        _ => return None,
    };
    Some(symbol)
}

fn name_to_static(name: &str) -> Option<&'static str> {
    match name {
        "lim" => Some("lim"),
        "sin" => Some("sin"),
        "cos" => Some("cos"),
        "tan" => Some("tan"),
        "log" => Some("log"),
        "ln" => Some("ln"),
        "exp" => Some("exp"),
        "max" => Some("max"),
        "min" => Some("min"),
        "sup" => Some("sup"),
        "inf" => Some("inf"),
        _ => None,
    }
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
    use super::render_math;

    #[test]
    fn simple_scripts_become_sup_and_sub() {
        assert_eq!(render_math("^{3}", false), "<sup>3</sup>");
        assert_eq!(render_math("_{2}", false), "<sub>2</sub>");
    }

    #[test]
    fn inline_formula_becomes_mathml_with_alttext() {
        let rendered = render_math(r"f_0 = \frac{c}{2L}", false);
        assert!(rendered.starts_with("<math "));
        assert!(rendered.contains("display=\"inline\""));
        assert!(rendered.contains("<msub>"));
        assert!(rendered.contains("<mfrac>"));
        assert!(rendered.contains("alttext=\"f_0 = \\frac{c}{2L}\""));
        let body = rendered.split_once('>').expect("math body").1;
        assert!(!body.contains("\\frac"));
    }

    #[test]
    fn display_formula_handles_roots_sums_and_tags() {
        let rendered = render_math(
            r"\epsilon_x = \sqrt{\frac{1}{N}\sum_{i=1}^{N} (y_i - \hat{y}_i)^2} \tag{1}",
            true,
        );
        assert!(rendered.contains("display=\"block\""));
        assert!(rendered.contains("<msqrt>"));
        assert!(rendered.contains("<msubsup>"));
        assert!(rendered.contains("<mover"));
        assert!(rendered.contains("<mtext>(1)</mtext>"));
    }

    #[test]
    fn percent_and_comparisons_are_escaped() {
        let rendered = render_math(r"3.2\,\%", false);
        assert!(rendered.contains("<mo>%</mo>"));
        let comparison = render_math(r"v < 60\,\mathrm{km/h}", false);
        assert!(comparison.contains("&lt;"));
        assert!(comparison.contains(">km/h</mi>"));
        let body = comparison.split_once('>').expect("math body").1;
        assert!(!body.contains("\\mathrm"));
    }

    #[test]
    fn image_placeholder_inside_formula_is_not_rendered_as_image() {
        let rendered = render_math(r"\frac![img-2.jpeg](../images/img-2.jpeg){N}", false);
        assert!(!rendered.contains("<img"));
        assert!(rendered.contains("<mfrac>"));
    }
}
