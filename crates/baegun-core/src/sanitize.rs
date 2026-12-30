use crate::normalize::slugify;
use html5ever::tendril::TendrilSink;
use html5ever::tree_builder::ElemName;
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{parse_document, Attribute, LocalName, Namespace, ParseOpts, QualName};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;

type Handle = usize;

const MAX_DEPTH: usize = 128;
const MAX_COLSPAN: u32 = 1_000;
const MAX_HEADING_TITLE_CHARS: usize = 200;
const MATHML_NAMESPACE: &str = "http://www.w3.org/1998/Math/MathML";

#[derive(Debug, Clone)]
struct SinkName {
    ns: Namespace,
    local: LocalName,
}

impl ElemName for SinkName {
    fn ns(&self) -> &Namespace {
        &self.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.local
    }
}

#[derive(Clone)]
enum NodeKind {
    Document,
    Element {
        name: QualName,
        attrs: Vec<Attribute>,
        template_contents: Option<Handle>,
    },
    Text(String),
    Comment,
    Doctype,
    ProcessingInstruction,
}

struct Node {
    parent: Option<Handle>,
    children: Vec<Handle>,
    kind: NodeKind,
}

struct Dom {
    nodes: RefCell<Vec<Node>>,
}

impl fmt::Debug for Dom {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Dom")
    }
}

impl Dom {
    fn new() -> Self {
        Self {
            nodes: RefCell::new(vec![Node {
                parent: None,
                children: Vec::new(),
                kind: NodeKind::Document,
            }]),
        }
    }

    fn allocate(&self, kind: NodeKind, parent: Option<Handle>) -> Handle {
        let mut nodes = self.nodes.borrow_mut();
        let handle = nodes.len();
        nodes.push(Node {
            parent,
            children: Vec::new(),
            kind,
        });
        handle
    }

    fn parent_of(&self, handle: Handle) -> Option<Handle> {
        self.nodes.borrow().get(handle).and_then(|node| node.parent)
    }

    fn detach(&self, handle: Handle) -> Handle {
        if let Some(parent) = self.parent_of(handle) {
            let mut nodes = self.nodes.borrow_mut();
            if let Some(parent_node) = nodes.get_mut(parent) {
                parent_node.children.retain(|child| *child != handle);
            }
            if let Some(node) = nodes.get_mut(handle) {
                node.parent = None;
            }
        }
        handle
    }

    fn append_text(&self, parent: Handle, text: &str) {
        if text.is_empty() {
            return;
        }
        let last_child = self
            .nodes
            .borrow()
            .get(parent)
            .and_then(|node| node.children.last().copied());
        if let Some(last) = last_child {
            let mut nodes = self.nodes.borrow_mut();
            if let Some(Node {
                kind: NodeKind::Text(existing),
                ..
            }) = nodes.get_mut(last)
            {
                existing.push_str(text);
                return;
            }
        }
        let child = self.allocate(NodeKind::Text(text.to_owned()), Some(parent));
        if let Some(node) = self.nodes.borrow_mut().get_mut(parent) {
            node.children.push(child);
        }
    }

    fn append_node(&self, parent: Handle, child: Handle) {
        self.detach(child);
        if let Some(node) = self.nodes.borrow_mut().get_mut(child) {
            node.parent = Some(parent);
        }
        if let Some(node) = self.nodes.borrow_mut().get_mut(parent) {
            node.children.push(child);
        }
    }

    fn insert_before_sibling(&self, sibling: Handle, item: NodeOrText<Handle>) {
        let Some(parent) = self.parent_of(sibling) else {
            return;
        };
        let position = self
            .nodes
            .borrow()
            .get(parent)
            .and_then(|node| node.children.iter().position(|child| *child == sibling))
            .unwrap_or(0);
        match item {
            NodeOrText::AppendText(text) => {
                if text.is_empty() {
                    return;
                }
                if position > 0 {
                    let previous = self
                        .nodes
                        .borrow()
                        .get(parent)
                        .and_then(|node| node.children.get(position - 1).copied());
                    if let Some(previous) = previous {
                        let mut nodes = self.nodes.borrow_mut();
                        if let Some(Node {
                            kind: NodeKind::Text(existing),
                            ..
                        }) = nodes.get_mut(previous)
                        {
                            existing.push_str(&text);
                            return;
                        }
                    }
                }
                let child = self.allocate(NodeKind::Text(text.to_string()), Some(parent));
                if let Some(node) = self.nodes.borrow_mut().get_mut(parent) {
                    let position = position.min(node.children.len());
                    node.children.insert(position, child);
                }
            }
            NodeOrText::AppendNode(child) => {
                self.detach(child);
                if let Some(node) = self.nodes.borrow_mut().get_mut(child) {
                    node.parent = Some(parent);
                }
                if let Some(node) = self.nodes.borrow_mut().get_mut(parent) {
                    let position = position.min(node.children.len());
                    node.children.insert(position, child);
                }
            }
        }
    }
}

impl TreeSink for Dom {
    type Handle = Handle;
    type Output = Self;
    type ElemName<'a>
        = SinkName
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        self
    }

    fn parse_error(&self, _message: std::borrow::Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let nodes = self.nodes.borrow();
        match &nodes[*target].kind {
            NodeKind::Element { name, .. } => SinkName {
                ns: name.ns.clone(),
                local: name.local.clone(),
            },
            _ => panic!("elem_name called on a non-element node"),
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let template_contents = if flags.template {
            Some(self.allocate(NodeKind::Document, None))
        } else {
            None
        };
        self.allocate(
            NodeKind::Element {
                name,
                attrs,
                template_contents,
            },
            None,
        )
    }

    fn create_comment(&self, _text: html5ever::tendril::StrTendril) -> Self::Handle {
        self.allocate(NodeKind::Comment, None)
    }

    fn create_pi(
        &self,
        _target: html5ever::tendril::StrTendril,
        _data: html5ever::tendril::StrTendril,
    ) -> Self::Handle {
        self.allocate(NodeKind::ProcessingInstruction, None)
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        match child {
            NodeOrText::AppendNode(node) => self.append_node(*parent, node),
            NodeOrText::AppendText(text) => self.append_text(*parent, &text),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        if self.parent_of(*element).is_some() {
            self.insert_before_sibling(*element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: html5ever::tendril::StrTendril,
        _public_id: html5ever::tendril::StrTendril,
        _system_id: html5ever::tendril::StrTendril,
    ) {
        let node = self.allocate(NodeKind::Doctype, Some(0));
        if let Some(document) = self.nodes.borrow_mut().get_mut(0) {
            document.children.push(node);
        }
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        let nodes = self.nodes.borrow();
        match &nodes[*target].kind {
            NodeKind::Element {
                template_contents: Some(contents),
                ..
            } => *contents,
            _ => *target,
        }
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        self.insert_before_sibling(*sibling, new_node);
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        let mut nodes = self.nodes.borrow_mut();
        let Some(Node {
            kind: NodeKind::Element {
                attrs: existing, ..
            },
            ..
        }) = nodes.get_mut(*target)
        else {
            return;
        };
        for attr in attrs {
            let already_present = existing.iter().any(|current| {
                current.name.local == attr.name.local && current.name.ns == attr.name.ns
            });
            if !already_present {
                existing.push(attr);
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        self.detach(*target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let children = {
            let mut nodes = self.nodes.borrow_mut();
            let Some(node) = nodes.get_mut(*node) else {
                return;
            };
            std::mem::take(&mut node.children)
        };
        for child in children {
            if let Some(child_node) = self.nodes.borrow_mut().get_mut(child) {
                child_node.parent = Some(*new_parent);
            }
            if let Some(parent_node) = self.nodes.borrow_mut().get_mut(*new_parent) {
                parent_node.children.push(child);
            }
        }
    }
}

/// Renders an HTML fragment as well-formed XHTML using an explicit allowlist.
///
/// OCR markdown and provider table HTML are untrusted: the parser builds a DOM
/// with the real HTML5 tree builder, entities are decoded to characters, and
/// only the elements, attributes and URLs in the allowlist below are emitted
/// back with XML escaping. Unknown elements are unwrapped; active or embedded
/// content is dropped with its subtree. `allowed_images` contains the exact
/// relative package paths (for example `../images/img-0.jpeg`) that may be
/// referenced by an `img`.
pub(crate) fn sanitize_xhtml_fragment(html: &str, allowed_images: &HashSet<String>) -> String {
    let dom = parse_document(Dom::new(), ParseOpts::default()).one(html);
    let body = find_body(&dom).unwrap_or(0);
    let mut serializer = Serializer {
        dom: &dom,
        allowed_images,
        used_ids: HashSet::new(),
        duplicate_slugs: HashMap::new(),
        output: String::new(),
    };
    serializer.render_children(body, 0);
    serializer.output
}

/// Escapes text or an attribute value for XML, removing characters that XML
/// 1.0 cannot represent.
pub(crate) fn escape_xml_text(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for ch in input.chars().filter(|ch| is_valid_xml_char(*ch)) {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            _ => output.push(ch),
        }
    }
    output
}

pub(crate) fn escape_xml_attribute(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for ch in input.chars().filter(|ch| is_valid_xml_char(*ch)) {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            _ => output.push(ch),
        }
    }
    output
}

pub(crate) fn is_valid_xml_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

/// Returns a valid simplified BCP-47 tag, or `None` when the value is not a
/// plausible language tag (for example when OCR metadata contains markup).
pub(crate) fn sanitize_language_tag(value: &str) -> Option<String> {
    let normalized = value.trim().replace('_', "-");
    if normalized.is_empty() || normalized.len() > 35 {
        return None;
    }
    let mut parts = normalized.split('-');
    let primary = parts.next()?;
    if !(2..=3).contains(&primary.len()) || !primary.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    for part in parts {
        if part.is_empty() || part.len() > 8 || !part.chars().all(|ch| ch.is_ascii_alphanumeric()) {
            return None;
        }
    }
    Some(normalized)
}

/// Returns true for Markdown raw HTML events whose tag is a known HTML element
/// (or a comment/doctype-like construct). Unknown angle-bracket tags such as
/// `<Name>` or `List<String>` are treated as text instead of being removed.
pub(crate) fn html_event_is_known_element(raw: &str, math_depth: &mut usize) -> bool {
    let trimmed = raw.trim_start();
    let Some(rest) = trimmed.strip_prefix('<') else {
        return true;
    };
    if rest.starts_with('!') || rest.starts_with('?') {
        return true;
    }
    let closing = rest.starts_with('/');
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let name = rest
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | ':'))
        .collect::<String>();
    if name.is_empty() {
        return true;
    }
    // Markdown can emit each inline MathML tag separately. Pass them to
    // the namespace-aware sanitizer, but keep literal <mi> in ordinary prose.
    let name = name.to_ascii_lowercase();
    if name == "math" {
        if closing {
            *math_depth = math_depth.saturating_sub(1);
        } else if !trimmed.trim_end().ends_with("/>") {
            *math_depth += 1;
        }
    }
    is_known_html_element(&name) || (*math_depth > 0 && is_allowed_math_element(&name))
}

fn is_known_html_element(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "acronym"
            | "address"
            | "applet"
            | "area"
            | "article"
            | "aside"
            | "audio"
            | "b"
            | "base"
            | "basefont"
            | "bdi"
            | "bdo"
            | "bgsound"
            | "big"
            | "blink"
            | "blockquote"
            | "body"
            | "br"
            | "button"
            | "canvas"
            | "caption"
            | "center"
            | "cite"
            | "code"
            | "col"
            | "colgroup"
            | "data"
            | "datalist"
            | "dd"
            | "del"
            | "details"
            | "dfn"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "embed"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "font"
            | "footer"
            | "form"
            | "frame"
            | "frameset"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "i"
            | "iframe"
            | "img"
            | "input"
            | "ins"
            | "isindex"
            | "kbd"
            | "keygen"
            | "label"
            | "legend"
            | "li"
            | "link"
            | "listing"
            | "main"
            | "map"
            | "mark"
            | "marquee"
            | "math"
            | "menu"
            | "menuitem"
            | "meta"
            | "meter"
            | "nav"
            | "nobr"
            | "noembed"
            | "noframes"
            | "noscript"
            | "object"
            | "ol"
            | "optgroup"
            | "option"
            | "output"
            | "p"
            | "param"
            | "picture"
            | "plaintext"
            | "pre"
            | "progress"
            | "q"
            | "rb"
            | "rp"
            | "rt"
            | "rtc"
            | "ruby"
            | "s"
            | "samp"
            | "script"
            | "search"
            | "section"
            | "select"
            | "slot"
            | "small"
            | "source"
            | "span"
            | "strike"
            | "strong"
            | "style"
            | "sub"
            | "summary"
            | "sup"
            | "svg"
            | "table"
            | "tbody"
            | "td"
            | "template"
            | "textarea"
            | "tfoot"
            | "th"
            | "thead"
            | "time"
            | "title"
            | "tr"
            | "track"
            | "tt"
            | "u"
            | "ul"
            | "var"
            | "video"
            | "wbr"
            | "xmp"
            | "portal"
            | "fencedframe"
    )
}

fn find_body(dom: &Dom) -> Option<Handle> {
    let nodes = dom.nodes.borrow();
    let mut stack = vec![0_usize];
    while let Some(handle) = stack.pop() {
        if let Some(node) = nodes.get(handle) {
            if let NodeKind::Element { name, .. } = &node.kind {
                if name.local.as_ref() == "body" && is_html_namespace(&name.ns) {
                    return Some(handle);
                }
            }
            stack.extend(node.children.iter().rev().copied());
        }
    }
    None
}

fn is_html_namespace(ns: &Namespace) -> bool {
    ns.as_ref() == "http://www.w3.org/1999/xhtml"
}

fn is_mathml_namespace(ns: &Namespace) -> bool {
    ns.as_ref() == MATHML_NAMESPACE
}

fn is_allowed_math_element(tag: &str) -> bool {
    matches!(
        tag,
        "math"
            | "mrow"
            | "mi"
            | "mn"
            | "mo"
            | "mtext"
            | "mspace"
            | "mfrac"
            | "msqrt"
            | "mroot"
            | "msub"
            | "msup"
            | "msubsup"
            | "munder"
            | "mover"
            | "munderover"
            | "mtable"
            | "mtr"
            | "mtd"
            | "mstyle"
    )
}

fn allowed_math_attribute(key: &str) -> Option<&'static str> {
    match key {
        "display" => Some("display"),
        "alttext" => Some("alttext"),
        "mathvariant" => Some("mathvariant"),
        "width" => Some("width"),
        "stretchy" => Some("stretchy"),
        "fence" => Some("fence"),
        "separator" => Some("separator"),
        "accent" => Some("accent"),
        "displaystyle" => Some("displaystyle"),
        "scriptlevel" => Some("scriptlevel"),
        _ => None,
    }
}

fn is_dropped_with_subtree(tag: &str) -> bool {
    matches!(
        tag,
        "applet"
            | "audio"
            | "base"
            | "button"
            | "canvas"
            | "datalist"
            | "dialog"
            | "embed"
            | "frame"
            | "frameset"
            | "iframe"
            | "link"
            | "math"
            | "meta"
            | "meter"
            | "noscript"
            | "object"
            | "optgroup"
            | "option"
            | "progress"
            | "script"
            | "select"
            | "slot"
            | "source"
            | "style"
            | "svg"
            | "template"
            | "textarea"
            | "title"
            | "track"
            | "video"
    )
}

fn is_allowed_element(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "abbr"
            | "article"
            | "aside"
            | "b"
            | "blockquote"
            | "br"
            | "caption"
            | "cite"
            | "code"
            | "col"
            | "colgroup"
            | "dd"
            | "del"
            | "dfn"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "figcaption"
            | "figure"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "hr"
            | "i"
            | "img"
            | "ins"
            | "kbd"
            | "li"
            | "mark"
            | "ol"
            | "p"
            | "pre"
            | "q"
            | "rb"
            | "rp"
            | "rt"
            | "rtc"
            | "ruby"
            | "s"
            | "samp"
            | "small"
            | "span"
            | "strong"
            | "sub"
            | "sup"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "u"
            | "ul"
            | "var"
    )
}

fn is_void_element(tag: &str) -> bool {
    matches!(tag, "br" | "col" | "hr" | "img")
}

fn is_phrasing_element(tag: &str) -> bool {
    matches!(
        tag,
        "abbr"
            | "b"
            | "cite"
            | "code"
            | "del"
            | "dfn"
            | "em"
            | "i"
            | "ins"
            | "kbd"
            | "mark"
            | "q"
            | "rb"
            | "rp"
            | "rt"
            | "rtc"
            | "ruby"
            | "s"
            | "samp"
            | "small"
            | "span"
            | "strong"
            | "sub"
            | "sup"
            | "u"
            | "var"
    )
}

fn is_block_element(tag: &str) -> bool {
    is_allowed_element(tag) && !is_phrasing_element(tag) && !is_void_element(tag) && tag != "a"
}

struct Serializer<'a> {
    dom: &'a Dom,
    allowed_images: &'a HashSet<String>,
    used_ids: HashSet<String>,
    duplicate_slugs: HashMap<String, usize>,
    output: String,
}

enum NodeText {
    Text(String),
    Glyph(&'static str),
    Children(Vec<Handle>),
    Skip,
}

impl Serializer<'_> {
    fn render_children(&mut self, handle: Handle, depth: usize) {
        let children = self
            .dom
            .nodes
            .borrow()
            .get(handle)
            .map(|node| node.children.clone())
            .unwrap_or_default();
        if depth > MAX_DEPTH {
            // Flattening an item directly into an ordered or unordered
            // list would leave bare text where XHTML requires an li.
            for child in children {
                let is_item = matches!(
                    &self.dom.nodes.borrow()[child].kind,
                    NodeKind::Element { name, .. }
                        if is_html_namespace(&name.ns) && name.local.as_ref() == "li"
                );
                if is_item {
                    self.output.push_str("<li>");
                }
                self.render_text_only(child);
                if is_item {
                    self.output.push_str("</li>");
                }
            }
            return;
        }
        for child in children {
            self.render_node(child, depth);
        }
    }

    fn render_text_only(&mut self, handle: Handle) {
        let mut stack = vec![handle];
        while let Some(current) = stack.pop() {
            let action = {
                let nodes = self.dom.nodes.borrow();
                let Some(node) = nodes.get(current) else {
                    continue;
                };
                match &node.kind {
                    NodeKind::Text(text) => Some(NodeText::Text(text.clone())),
                    NodeKind::Element { name, attrs, .. } => {
                        if !is_html_namespace(&name.ns) {
                            Some(NodeText::Skip)
                        } else {
                            let tag = name.local.as_ref();
                            if is_dropped_with_subtree(tag) {
                                Some(NodeText::Skip)
                            } else if tag == "input" {
                                let is_checkbox = attrs.iter().any(|attr| {
                                    attr.name.local.as_ref().eq_ignore_ascii_case("type")
                                        && attr.value.trim().eq_ignore_ascii_case("checkbox")
                                });
                                if is_checkbox {
                                    let checked = attrs.iter().any(|attr| {
                                        attr.name.local.as_ref().eq_ignore_ascii_case("checked")
                                    });
                                    Some(NodeText::Glyph(if checked { "☑" } else { "☐" }))
                                } else {
                                    Some(NodeText::Skip)
                                }
                            } else {
                                Some(NodeText::Children(node.children.clone()))
                            }
                        }
                    }
                    _ => Some(NodeText::Skip),
                }
            };
            match action {
                Some(NodeText::Text(text)) => self.output.push_str(&escape_xml_text(&text)),
                Some(NodeText::Glyph(glyph)) => self.output.push_str(glyph),
                Some(NodeText::Children(children)) => {
                    for child in children.into_iter().rev() {
                        stack.push(child);
                    }
                }
                Some(NodeText::Skip) | None => {}
            }
        }
    }

    fn render_node(&mut self, handle: Handle, depth: usize) {
        if depth > MAX_DEPTH {
            self.render_text_only(handle);
            return;
        }
        let kind = {
            let nodes = self.dom.nodes.borrow();
            let Some(node) = nodes.get(handle) else {
                return;
            };
            match &node.kind {
                NodeKind::Text(text) => NodeKind::Text(text.clone()),
                NodeKind::Element {
                    name,
                    attrs,
                    template_contents,
                } => NodeKind::Element {
                    name: name.clone(),
                    attrs: attrs.clone(),
                    template_contents: *template_contents,
                },
                _ => return,
            }
        };

        match kind {
            NodeKind::Text(text) => {
                self.output.push_str(&escape_xml_text(&text));
            }
            NodeKind::Element { name, attrs, .. } => {
                if is_mathml_namespace(&name.ns) {
                    let tag = name.local.as_ref();
                    if is_allowed_math_element(tag) {
                        self.render_math_element(handle, tag, &attrs, depth);
                    }
                    return;
                }
                if !is_html_namespace(&name.ns) {
                    return;
                }
                let tag = name.local.as_ref();
                if is_dropped_with_subtree(tag) {
                    return;
                }
                if tag == "input" {
                    self.render_input(&attrs);
                    return;
                }
                if !is_allowed_element(tag) {
                    // Unknown formatting containers are unwrapped so their
                    // text and allowed children survive.
                    self.render_children(handle, depth + 1);
                    return;
                }
                if tag == "img" && self.allowed_image_source(&attrs).is_none() {
                    return;
                }
                if is_phrasing_element(tag) && self.contains_block_descendant(handle, 0) {
                    // Unclosed inline formatting can be reconstructed by the HTML5
                    // parser around following blocks. XHTML does not allow blocks
                    // inside inline phrasing elements, so unwrap the formatting
                    // around those blocks instead of emitting invalid nesting.
                    self.render_children(handle, depth + 1);
                    return;
                }
                self.render_element(handle, tag, &attrs, depth);
            }
            _ => {}
        }
    }

    fn render_math_element(
        &mut self,
        handle: Handle,
        tag: &str,
        attrs: &[Attribute],
        depth: usize,
    ) {
        let mut rendered: Vec<(&str, String)> = Vec::new();
        if tag == "math" {
            rendered.push(("xmlns", MATHML_NAMESPACE.to_string()));
        }
        for attr in attrs {
            let key = attr.name.local.as_ref();
            if let Some(name) = allowed_math_attribute(key) {
                let value = attr.value.to_string();
                let value = if name == "alttext" {
                    value.chars().take(1_000).collect()
                } else {
                    value
                };
                rendered.push((name, value));
            }
        }
        self.output.push('<');
        self.output.push_str(tag);
        for (name, value) in rendered {
            self.output.push(' ');
            self.output.push_str(name);
            self.output.push_str("=\"");
            self.output.push_str(&escape_xml_attribute(&value));
            self.output.push('"');
        }
        if tag == "mspace" {
            self.output.push_str(" />");
            return;
        }
        self.output.push('>');
        self.render_children(handle, depth + 1);
        self.output.push_str("</");
        self.output.push_str(tag);
        self.output.push('>');
    }

    fn render_input(&mut self, attrs: &[Attribute]) {
        let is_checkbox = attrs.iter().any(|attr| {
            attr.name.local.as_ref().eq_ignore_ascii_case("type")
                && attr.value.trim().eq_ignore_ascii_case("checkbox")
        });
        if !is_checkbox {
            return;
        }
        let checked = attrs
            .iter()
            .any(|attr| attr.name.local.as_ref().eq_ignore_ascii_case("checked"));
        self.output.push_str(if checked { "☑" } else { "☐" });
    }

    fn render_element(&mut self, handle: Handle, tag: &str, attrs: &[Attribute], depth: usize) {
        let output_tag = if tag == "blockquote" { "aside" } else { tag };
        let heading = matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6");

        let mut rendered: Vec<(&'static str, String)> = Vec::new();
        let mut class_tokens: Vec<String> = Vec::new();
        if tag == "blockquote" {
            class_tokens.push("callout".to_string());
        }
        let mut explicit_id: Option<String> = None;
        let mut image_src: Option<String> = None;
        let mut image_alt: Option<String> = None;
        let mut href: Option<String> = None;
        let mut dir: Option<String> = None;
        let mut lang: Option<String> = None;
        let mut epub_type: Option<String> = None;
        let mut align_attr: Option<&'static str> = None;
        let mut style_align: Option<&'static str> = None;
        let mut role: Option<String> = None;
        let mut aria_label: Option<String> = None;
        let mut title_attr: Option<String> = None;
        let mut numeric_attrs: Vec<(&'static str, String)> = Vec::new();

        for attr in attrs {
            let key = attr.name.local.as_ref();
            let value = attr.value.trim();
            match key {
                "id" => {
                    explicit_id = sanitize_id(value);
                }
                "class" => {
                    for token in value.split_whitespace() {
                        if is_allowed_class(token)
                            && !class_tokens.iter().any(|existing| existing == token)
                        {
                            class_tokens.push(token.to_string());
                        }
                    }
                }
                "href" if tag == "a" => {
                    href = sanitize_href(value);
                }
                "src" if tag == "img" => {
                    image_src = sanitize_image_src(&attr.value);
                }
                "alt" if tag == "img" => {
                    image_alt = Some(value.to_string());
                }
                "dir" => {
                    let lowered = value.to_ascii_lowercase();
                    if matches!(lowered.as_str(), "ltr" | "rtl" | "auto") {
                        dir = Some(lowered);
                    }
                }
                "lang" => {
                    lang = sanitize_language_tag(value);
                }
                "epub:type" => {
                    epub_type = sanitize_epub_type(value);
                }
                "role" => {
                    let lowered = value.to_ascii_lowercase();
                    if matches!(
                        lowered.as_str(),
                        "doc-noteref" | "doc-footnote" | "doc-backlink" | "doc-pagebreak"
                    ) {
                        role = Some(lowered);
                    }
                }
                "aria-label" => {
                    let cleaned = value
                        .chars()
                        .filter(|ch| is_valid_xml_char(*ch))
                        .take(1_000)
                        .collect::<String>();
                    if !cleaned.trim().is_empty() {
                        aria_label = Some(cleaned);
                    }
                }
                "title" => {
                    let cleaned = value
                        .chars()
                        .filter(|ch| is_valid_xml_char(*ch))
                        .take(1_000)
                        .collect::<String>();
                    if !cleaned.trim().is_empty() {
                        title_attr = Some(cleaned);
                    }
                }
                "colspan" | "rowspan" if matches!(tag, "td" | "th") => {
                    if let Some(bounded) = bounded_positive(value) {
                        numeric_attrs.push((
                            if key == "colspan" {
                                "colspan"
                            } else {
                                "rowspan"
                            },
                            bounded,
                        ));
                    }
                }
                "span" if matches!(tag, "col" | "colgroup") => {
                    if let Some(bounded) = bounded_positive(value) {
                        numeric_attrs.push(("span", bounded));
                    }
                }
                "start" if tag == "ol" => {
                    if let Ok(number) = value.parse::<i64>() {
                        if (-1_000_000..=1_000_000).contains(&number) {
                            numeric_attrs.push(("start", number.to_string()));
                        }
                    }
                }
                "align" if matches!(tag, "td" | "th") => {
                    align_attr = allowed_alignment(value);
                }
                "style" if matches!(tag, "td" | "th") => {
                    style_align = style_text_alignment(value);
                }
                _ => {}
            }
        }

        if tag == "img" {
            let Some(src) = image_src.filter(|src| self.allowed_images.contains(src)) else {
                return;
            };
            rendered.push(("src", src));
            rendered.push(("alt", image_alt.unwrap_or_default()));
        }

        if tag == "a" {
            if let Some(href) = href {
                rendered.push(("href", href));
            }
        }

        if heading {
            let id = match explicit_id.filter(|id| !self.used_ids.contains(id)) {
                Some(id) => {
                    self.used_ids.insert(id.clone());
                    id
                }
                None => {
                    let text = self.collect_text(handle, 0);
                    let base = slug_fallback(&text);
                    self.unique_slug(&base)
                }
            };
            rendered.insert(0, ("id", id));
        } else if let Some(id) = explicit_id {
            if !self.used_ids.contains(&id) {
                self.used_ids.insert(id.clone());
                rendered.push(("id", id));
            }
        }

        if !class_tokens.is_empty() {
            rendered.push(("class", class_tokens.join(" ")));
        }
        if let Some(dir) = dir {
            rendered.push(("dir", dir));
        }
        if let Some(lang) = lang {
            rendered.push(("lang", lang));
        }
        if let Some(epub_type) = epub_type {
            rendered.push(("epub:type", epub_type));
        }
        if let Some(role) = role {
            rendered.push(("role", role));
        }
        if let Some(aria_label) = aria_label {
            rendered.push(("aria-label", aria_label));
        }
        if let Some(title_attr) = title_attr {
            rendered.push(("title", title_attr));
        }
        if let Some(alignment) = style_align.or(align_attr) {
            rendered.push(("style", format!("text-align: {alignment}")));
        }
        rendered.extend(numeric_attrs);

        self.output.push('<');
        self.output.push_str(output_tag);
        for (name, value) in rendered {
            self.output.push(' ');
            self.output.push_str(name);
            self.output.push_str("=\"");
            self.output.push_str(&escape_xml_attribute(&value));
            self.output.push('"');
        }
        if is_void_element(output_tag) {
            self.output.push_str(" />");
            return;
        }
        self.output.push('>');
        self.render_children(handle, depth + 1);
        self.output.push_str("</");
        self.output.push_str(output_tag);
        self.output.push('>');
    }

    fn contains_block_descendant(&self, handle: Handle, depth: usize) -> bool {
        let children = self
            .dom
            .nodes
            .borrow()
            .get(handle)
            .map(|node| node.children.clone())
            .unwrap_or_default();
        self.children_contain_block(&children, depth)
    }

    fn children_contain_block(&self, children: &[Handle], depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        for &child in children {
            let nodes = self.dom.nodes.borrow();
            let Some(node) = nodes.get(child) else {
                continue;
            };
            let NodeKind::Element { name, .. } = &node.kind else {
                continue;
            };
            if !is_html_namespace(&name.ns) {
                continue;
            }
            let tag = name.local.as_ref();
            if is_block_element(tag) {
                return true;
            }
            let nested = node.children.clone();
            drop(nodes);
            if self.children_contain_block(&nested, depth + 1) {
                return true;
            }
        }
        false
    }

    fn allowed_image_source(&self, attrs: &[Attribute]) -> Option<String> {
        attrs.iter().find_map(|attr| {
            if attr.name.local.as_ref() == "src" {
                sanitize_image_src(&attr.value)
            } else {
                None
            }
        })
    }

    fn collect_text(&self, handle: Handle, depth: usize) -> String {
        if depth > MAX_DEPTH {
            return String::new();
        }
        let mut text = String::new();
        let mut stack = vec![handle];
        while let Some(current) = stack.pop() {
            let nodes = self.dom.nodes.borrow();
            let Some(node) = nodes.get(current) else {
                continue;
            };
            match &node.kind {
                NodeKind::Text(value) => {
                    if text.chars().count() < MAX_HEADING_TITLE_CHARS * 2 {
                        text.push_str(value);
                    }
                }
                NodeKind::Element { name, .. } => {
                    let tag = name.local.as_ref();
                    if !is_dropped_with_subtree(tag) {
                        stack.extend(node.children.iter().rev().copied());
                    }
                }
                _ => {}
            }
        }
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_HEADING_TITLE_CHARS)
            .collect()
    }

    fn unique_slug(&mut self, base: &str) -> String {
        let count = self.duplicate_slugs.entry(base.to_owned()).or_insert(0);
        loop {
            *count += 1;
            let candidate = if *count == 1 {
                base.to_owned()
            } else {
                format!("{base}-{}", *count)
            };
            if self.used_ids.insert(candidate.clone()) {
                return candidate;
            }
        }
    }
}

fn slug_fallback(text: &str) -> String {
    let slug = slugify(text);
    if slug == "chapter" && text.trim().is_empty() {
        "section".to_string()
    } else {
        slug
    }
}

fn sanitize_id(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 80 {
        return None;
    }
    let valid = value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
    valid.then(|| value.to_owned())
}

fn is_allowed_class(token: &str) -> bool {
    matches!(
        token,
        "callout"
            | "footnote"
            | "footnote-ref"
            | "footnote-back"
            | "footnote-definition"
            | "footnote-reference"
            | "footnote-definition-label"
            | "figure"
            | "table"
    ) || token.strip_prefix("language-").is_some_and(|language| {
        !language.is_empty()
            && language.len() <= 24
            && language
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '#' | '_'))
    })
}

fn sanitize_href(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 2048 || value.chars().any(|ch| ch.is_control()) {
        return None;
    }
    if let Some(fragment) = value.strip_prefix('#') {
        if !fragment.is_empty()
            && fragment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            return Some(value.to_owned());
        }
        return None;
    }
    let lowered = value.to_ascii_lowercase();
    if lowered.starts_with("https://")
        || lowered.starts_with("http://")
        || lowered.starts_with("mailto:")
    {
        if value
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '"' || ch == '<' || ch == '>')
        {
            return None;
        }
        return Some(value.to_owned());
    }
    None
}

fn sanitize_image_src(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() > 300 || value.chars().any(|ch| ch.is_control()) {
        return None;
    }
    let file_name = value.strip_prefix("../images/")?;
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains("..")
        || file_name.contains(':')
    {
        return None;
    }
    Some(format!("../images/{file_name}"))
}

fn sanitize_epub_type(value: &str) -> Option<String> {
    let tokens: Vec<&str> = value
        .split_whitespace()
        .filter(|token| {
            !token.is_empty()
                && token.len() <= 40
                && token
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        })
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn allowed_alignment(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "left" => Some("left"),
        "center" => Some("center"),
        "right" => Some("right"),
        _ => None,
    }
}

fn style_text_alignment(value: &str) -> Option<&'static str> {
    let mut found = None;
    for declaration in value.split(';') {
        let declaration = declaration.trim();
        if declaration.is_empty() {
            continue;
        }
        let (property, property_value) = declaration.split_once(':')?;
        if !property.trim().eq_ignore_ascii_case("text-align") {
            return None;
        }
        let alignment = allowed_alignment(property_value)?;
        if found.is_some() && found != Some(alignment) {
            return None;
        }
        found = Some(alignment);
    }
    found
}

fn bounded_positive(value: &str) -> Option<String> {
    let parsed = value.parse::<u32>().ok()?;
    if (1..=MAX_COLSPAN).contains(&parsed) {
        Some(parsed.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        escape_xml_attribute, escape_xml_text, sanitize_language_tag, sanitize_xhtml_fragment, Dom,
        TreeSink,
    };
    use std::collections::HashSet;

    fn sanitize(html: &str) -> String {
        sanitize_xhtml_fragment(html, &HashSet::new())
    }

    fn assert_well_formed_xml(fragment: &str) {
        let document = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><root>{fragment}</root>");
        let mut reader = quick_xml::Reader::from_str(&document);
        loop {
            match reader.read_event() {
                Ok(quick_xml::events::Event::Eof) => break,
                Ok(_) => {}
                Err(error) => panic!("not well-formed XML: {error}\n{document}"),
            }
        }
    }

    #[test]
    fn named_html_entities_become_xml_safe_characters() {
        let rendered =
            sanitize("<table><tr><td>&minus;1.4&nbsp;&auml; &copy; &unknown;</td></tr></table>");
        assert!(rendered.contains('−'));
        assert!(rendered.contains('\u{a0}'));
        assert!(rendered.contains('ä'));
        assert!(rendered.contains('©'));
        assert!(rendered.contains("&amp;unknown;"));
        assert!(!rendered.contains("&minus;"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn active_remote_and_form_content_is_removed() {
        let rendered = sanitize(concat!(
            "<h1>A Title <script>alert(1)</script></h1>",
            "<p onclick=\"alert(2)\">text <b>bold</b></p>",
            "<img src=\"https://tracker.example/pixel.gif\" onerror=\"alert(3)\" alt=\"remote\" />",
            "<iframe src=\"https://tracker.example/\"></iframe>",
            "<form action=\"https://tracker.example/\"><input name=\"q\" /></form>",
            "<a href=\"javascript:alert(4)\">js</a>",
            "<a href=\"file:///etc/passwd\">file</a>",
            "<a href=\"https://example.org/ok\">ok</a>",
            "<svg onload=\"alert(5)\"><circle r=\"9\" /></svg>",
            "<math><mi>x</mi></math>",
            "<script>fetch('https://tracker.example')</script>"
        ));
        assert!(!rendered.contains("<script"));
        assert!(!rendered.contains("onerror"));
        assert!(!rendered.contains("onclick"));
        assert!(!rendered.contains("onload"));
        assert!(!rendered.contains("javascript:"));
        assert!(!rendered.contains("file:"));
        assert!(!rendered.contains("tracker.example"));
        assert!(!rendered.contains("<iframe"));
        assert!(!rendered.contains("<form"));
        assert!(!rendered.contains("<input"));
        assert!(!rendered.contains("<svg"));
        assert!(rendered
            .contains("<math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi>x</mi></math>"));
        assert!(rendered.contains("<a href=\"https://example.org/ok\">ok</a>"));
        assert!(rendered.contains("text <b>bold</b>"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn malformed_table_becomes_valid_xhtml() {
        let rendered = sanitize(concat!(
            "<table><tr><td onclick=\"alert(6)\">cell<td>no end",
            "<tr><td colspan=\"99999999\"><script>alert(7)</script>",
            "<img src=x onerror=alert(8)></table><p>after"
        ));
        assert!(rendered.contains("<td>cell</td>"));
        assert!(rendered.contains("<p>after</p>"));
        assert!(!rendered.contains("onclick"));
        assert!(!rendered.contains("onerror"));
        assert!(!rendered.contains("<script"));
        assert!(!rendered.contains("99999999"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn control_characters_and_invalid_xml_characters_are_dropped() {
        let rendered =
            sanitize("<p>Control: \u{1}\u{2}\u{b}\u{1f} \u{fffe} and &#0; &#xFFFF; ]]></p>");
        assert!(!rendered
            .chars()
            .any(|ch| matches!(ch as u32, 0x1 | 0x2 | 0xb | 0x1f | 0xfffe)));
        assert!(!rendered.contains("]]>"));
        assert_well_formed_xml(&rendered);
        assert_eq!(escape_xml_text("a\u{0}b<&>"), "ab&lt;&amp;&gt;");
        assert_eq!(escape_xml_attribute("a&quot;'\u{1}"), "a&amp;quot;&apos;");
    }

    #[test]
    fn task_list_checkboxes_become_text_glyphs() {
        let rendered = sanitize(concat!(
            "<ul><li><input disabled=\"\" type=\"checkbox\" checked=\"\" />",
            "Done</li><li><input disabled=\"\" type=\"checkbox\" />Todo</li></ul>"
        ));
        assert!(rendered.contains("☑"));
        assert!(rendered.contains("☐"));
        assert!(!rendered.contains("<input"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn duplicate_ids_are_removed_and_heading_ids_are_unique() {
        let rendered = sanitize(
            "<h1 id=\"x\">one</h1><h1 id=\"x\">two</h1><a id=\"x\">link</a><a id=\"x\">link2</a><h2>Two</h2><h2>Two</h2>",
        );
        assert_eq!(rendered.matches("id=\"x\"").count(), 1);
        assert!(rendered.contains("<h1 id=\"x\">one</h1>"));
        assert!(rendered.contains("<h1 id=\"two\">two</h1>"));
        assert!(rendered.contains("<h2 id=\"two-2\">Two</h2>"));
        assert!(rendered.contains("<h2 id=\"two-3\">Two</h2>"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn only_known_book_images_are_kept() {
        let mut allowed = HashSet::new();
        allowed.insert("../images/ok.png".to_string());
        let rendered = sanitize_xhtml_fragment(
            concat!(
                "<img src=\"../images/ok.png\" alt=\"ok\" />",
                "<img src=\"https://tracker.example/x.png\" alt=\"remote\" />",
                "<img src=\"../images/missing.png\" alt=\"missing\" />"
            ),
            &allowed,
        );
        assert_eq!(rendered.matches("<img").count(), 1);
        assert!(rendered.contains("src=\"../images/ok.png\""));
        assert!(rendered.contains("alt=\"ok\""));
        assert!(!rendered.contains("remote"));
        assert!(!rendered.contains("missing"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn unclosed_inline_formatting_does_not_wrap_following_blocks() {
        let rendered = sanitize(concat!(
            "<p>Unclosed <b>bold and <i>italic</p>",
            "<p>next paragraph</p>",
            "<table><tr><td>cell</td></tr></table>"
        ));
        assert!(!rendered.contains("<b><i><p"));
        assert!(!rendered.contains("<i><p"));
        assert!(!rendered.contains("<b><i><table"));
        assert!(rendered.contains("next paragraph"));
        assert!(rendered.contains("<table>"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn table_cell_alignment_is_preserved_only_for_left_center_right() {
        let rendered = sanitize(concat!(
            "<table><tr>",
            "<th align=\"right\">Sum</th>",
            "<td style=\"text-align: right\">15.50</td>",
            "<td style=\"text-align: right; color: red\">bad</td>",
            "<td align=\"justify\">bad2</td>",
            "<td align=\"center\">ok</td>",
            "</tr></table>"
        ));
        assert_eq!(rendered.matches("style=\"text-align: right\"").count(), 2);
        assert!(rendered.contains("<th style=\"text-align: right\">Sum</th>"));
        assert!(rendered.contains("<td style=\"text-align: right\">15.50</td>"));
        assert!(rendered.contains("<td style=\"text-align: center\">ok</td>"));
        assert!(!rendered.contains("color"));
        assert!(!rendered.contains("justify"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn depth_limit_keeps_list_items_around_plain_text() {
        for tag in ["ol", "ul"] {
            let html = format!(
                "{}<{tag}><li><b>one</b></li><li>two<script>ignore()</script></li></{tag}>",
                "<div>".repeat(super::MAX_DEPTH),
            );
            let rendered = sanitize(&html);
            assert!(rendered.contains(&format!("<{tag}><li>one</li><li>two</li></{tag}>")));
            assert!(!rendered.contains("ignore"));
            assert_well_formed_xml(&rendered);
        }
    }

    #[test]
    fn text_after_more_than_depth_limit_survives_without_tags() {
        let html = format!("{}Text inside two hundred open boxes.", "<div>".repeat(200));
        let rendered = sanitize(&html);
        assert!(rendered.contains("Text inside two hundred open boxes."));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn formula_note_and_figure_survive_unchanged() {
        let formula = concat!(
            "<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"block\" alttext=\"x squared\">",
            "<mrow><mi mathvariant=\"italic\">x</mi><mo>=</mo>",
            "<msup><mi>y</mi><mn>2</mn></msup>",
            "<mspace width=\"0.5em\" /></mrow></math>"
        );
        let note = concat!(
            "<aside id=\"fn1\" class=\"footnote\" epub:type=\"footnote\" role=\"doc-footnote\" aria-label=\"Note 1\">",
            "<p>Text with a note <a href=\"#fnref1\" id=\"fnref1\" class=\"footnote-ref\" epub:type=\"noteref\" role=\"doc-noteref\" aria-label=\"Reference 1\">1</a>",
            " and <a href=\"#fn1\" class=\"footnote-back\" epub:type=\"backlink\" role=\"doc-backlink\" aria-label=\"Back to text\">↩</a></p></aside>"
        );
        let figure = "<figure class=\"figure\"><figcaption>Caption text</figcaption></figure>";
        let rendered = sanitize(&format!("{formula}{note}{figure}"));
        assert_eq!(rendered, format!("{formula}{note}{figure}"));
        assert_well_formed_xml(&rendered);
        let table_figure =
            sanitize("<figure class=\"table\"><figcaption>Table</figcaption></figure>");
        assert_eq!(
            table_figure,
            "<figure class=\"table\"><figcaption>Table</figcaption></figure>"
        );
    }

    #[test]
    fn mathml_drops_links_events_and_annotation_xml() {
        let rendered = sanitize(concat!(
            "<math><annotation-xml encoding=\"text/html\"><script>alert(1)</script></annotation-xml>",
            "<mi onclick=\"alert(2)\" href=\"javascript:alert(3)\">x</mi>",
            "<a href=\"https://example.org\">link</a></math>"
        ));
        assert!(!rendered.contains("annotation-xml"));
        assert!(!rendered.contains("script"));
        assert!(!rendered.contains("onclick"));
        assert!(!rendered.contains("javascript:"));
        assert!(!rendered.contains("<a "));
        assert!(!rendered.contains("link"));
        assert!(rendered
            .contains("<math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi>x</mi></math>"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn only_doc_note_roles_are_kept() {
        let rendered = sanitize(concat!(
            "<aside role=\"doc-footnote\" aria-label=\"Good\">ok</aside>",
            "<span role=\"button\" aria-label=\"Bad\">text</span>"
        ));
        assert!(rendered.contains("role=\"doc-footnote\""));
        assert!(rendered.contains("aria-label=\"Good\""));
        assert!(!rendered.contains("role=\"button\""));
    }

    #[test]
    fn pagebreak_marker_keeps_role_and_aria_label() {
        let rendered = sanitize(concat!(
            "<p><span epub:type=\"pagebreak\" role=\"doc-pagebreak\" id=\"page-003\" aria-label=\"3\"></span>Text</p>",
            "<span epub:type=\"pagebreak\" role=\"button\" id=\"page-004\" aria-label=\"4\"></span>"
        ));
        assert!(rendered.contains("epub:type=\"pagebreak\""));
        assert!(rendered.contains("role=\"doc-pagebreak\""));
        assert!(rendered.contains("id=\"page-003\""));
        assert!(rendered.contains("aria-label=\"3\""));
        assert!(!rendered.contains("role=\"button\""));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn pagebreak_marker_keeps_id_type_and_title() {
        let rendered = sanitize(
            "<p><span epub:type=\"pagebreak\" id=\"page-001\" title=\"iv\"></span>Text</p>",
        );
        assert!(rendered.contains("id=\"page-001\""));
        assert!(rendered.contains("epub:type=\"pagebreak\""));
        assert!(rendered.contains("title=\"iv\""));
        assert!(rendered.contains("Text"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn blockquote_becomes_callout_aside() {
        let rendered = sanitize("<blockquote><p>Quoted</p></blockquote>");
        assert!(rendered.contains("<aside class=\"callout\"><p>Quoted</p></aside>"));
        assert_well_formed_xml(&rendered);
    }

    #[test]
    fn language_tags_are_bounded_and_well_formed() {
        assert_eq!(sanitize_language_tag("en-US").as_deref(), Some("en-US"));
        assert_eq!(sanitize_language_tag("ja").as_deref(), Some("ja"));
        assert_eq!(sanitize_language_tag("de_CH").as_deref(), Some("de-CH"));
        assert_eq!(sanitize_language_tag("en\"><x"), None);
        assert_eq!(sanitize_language_tag("not a language"), None);
    }

    #[test]
    fn document_sink_handles_fragment_text_without_panicking() {
        let dom = Dom::new();
        assert_eq!(dom.get_document(), 0);
    }
}
