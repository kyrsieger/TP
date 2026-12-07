//! Trim clipboard representations without flattening HTML or RTF formatting.
use scraper::{ElementRef, Html, Node};
use std::ops::Range;

#[derive(Default)]
pub(crate) struct RichText {
    pub html: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
}

impl RichText {
    pub fn is_empty(&self) -> bool {
        self.html.is_none() && self.rtf.is_none()
    }

    pub fn trim_trailing_whitespace(&mut self) {
        if let Some(html) = &mut self.html {
            let trimmed = if html.starts_with(b"Version:") {
                trim_windows_html(html)
            } else {
                std::str::from_utf8(html)
                    .ok()
                    .map(|source| trim_html(source).into_bytes())
            };
            if let Some(trimmed) = trimmed {
                *html = trimmed;
            }
        }
        if let Some(rtf) = &mut self.rtf {
            *rtf = trim_rtf(rtf);
        }
    }
}

pub fn trim_html(source: &str) -> String {
    use html5ever::{driver::parse_fragment, tendril::TendrilSink, QualName};
    let start = markup_start(source);
    let full_document = ["<!doctype", "<html", "<head", "<body"]
        .iter()
        .any(|tag| starts_markup(start, tag));
    let context = if ["<td", "<th"].iter().any(|tag| starts_markup(start, tag)) {
        "tr"
    } else if starts_markup(start, "<tr") {
        "tbody"
    } else if ["<tbody", "<thead", "<tfoot", "<caption", "<colgroup"]
        .iter()
        .any(|tag| starts_markup(start, tag))
    {
        "table"
    } else if starts_markup(start, "<col") {
        "colgroup"
    } else {
        "body"
    };
    let mut changed = false;
    let mut document = if full_document {
        Html::parse_document(source)
    } else {
        parse_fragment(
            scraper::HtmlTreeSink::new(Html::new_fragment()),
            Default::default(),
            QualName::new(None, "http://www.w3.org/1999/xhtml".into(), context.into()),
            Vec::new(),
            false,
        )
        .one(source)
    };
    let root = if full_document {
        let Some(body) = document
            .select(&scraper::Selector::parse("body").unwrap())
            .next()
        else {
            return source.to_owned();
        };
        body.id()
    } else {
        document.tree.root().id()
    };
    let ids: Vec<_> = document
        .tree
        .get(root)
        .unwrap()
        .descendants()
        .map(|n| n.id())
        .collect();
    for id in ids.into_iter().rev() {
        let node = document.tree.get(id).unwrap();
        if node.ancestors().any(|n| matches!(n.value(), Node::Element(e) if matches!(e.name(), "style" | "script" | "template" | "svg" | "canvas"))) {
            continue;
        }
        match node.value() {
            Node::Text(text) => {
                let trimmed = text.trim_end_matches(char::is_whitespace).to_owned();
                changed |= trimmed != text.text.as_ref();
                let empty = trimmed.is_empty();
                if let Node::Text(text) = document.tree.get_mut(id).unwrap().value() {
                    text.text = trimmed.into();
                }
                if !empty {
                    break;
                }
            }
            Node::Element(e)
                if matches!(e.name(), "style" | "script" | "template" | "meta" | "link") => {}
            Node::Element(e) if e.name() == "br" => {
                changed = true;
                document.tree.get_mut(id).unwrap().detach();
            }
            Node::Element(e)
                if matches!(
                    e.name(),
                    "p" | "div"
                        | "span"
                        | "a"
                        | "b"
                        | "strong"
                        | "i"
                        | "em"
                        | "u"
                        | "s"
                        | "strike"
                        | "font"
                        | "small"
                        | "big"
                        | "sub"
                        | "sup"
                        | "mark"
                        | "code"
                        | "pre"
                        | "blockquote"
                ) =>
            {
                // Only empty text containers may be removed. Other elements,
                // including empty table cells and list items, preserve structure
                // and mark the boundary of trailing text whitespace.
                changed = true;
                document.tree.get_mut(id).unwrap().detach();
            }
            Node::Element(e) if e.name() != "html" && e.name() != "body" => break,
            _ => {}
        }
    }
    if !changed {
        return source.to_owned();
    }
    if full_document {
        document.html()
    } else {
        document.root_element().inner_html()
    }
}

// Rich-text readers may parse the whole CF_HTML document rather than just its
// fragment. Newlines in the closing context then become visible trailing spaces.
// Compact only an end context made entirely of closing tags/comments/ASCII space;
// leave any following source content or opening elements byte-for-byte intact.
fn compact_html_end_context(source: &str) -> String {
    let mut rest = source;
    let mut compact = String::with_capacity(source.len());
    while !rest.is_empty() {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if rest.is_empty() {
            break;
        }
        let length = if let Some(comment) = rest.strip_prefix("<!--") {
            let Some(end) = comment.find("-->") else {
                return source.to_owned();
            };
            4 + end + 3
        } else if let Some(closing) = rest.strip_prefix("</") {
            let Some(end) = closing.find('>') else {
                return source.to_owned();
            };
            let name = closing[..end].trim_end_matches(|c: char| c.is_ascii_whitespace());
            if !name.starts_with(|c: char| c.is_ascii_alphabetic())
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':')
            {
                return source.to_owned();
            }
            2 + end + 1
        } else {
            return source.to_owned();
        };
        compact.push_str(&rest[..length]);
        rest = &rest[length..];
    }
    compact
}

fn html_field<'a>(source: &'a str, key: &str) -> Option<&'a str> {
    source
        .split(['\r', '\n'])
        .find_map(|line| line.strip_prefix(key).map(str::trim))
}

pub(crate) fn html_offset(source: &str, key: &str) -> Option<usize> {
    html_field(source, key)?.parse().ok()
}

pub fn windows_html_fragment(source: &str) -> Option<&str> {
    source.get(html_offset(source, "StartFragment:")?..html_offset(source, "EndFragment:")?)
}

fn markup_start(source: &str) -> &str {
    let mut source = source.trim_start_matches(|ch: char| ch == '\u{feff}' || ch.is_whitespace());
    while let Some(comment) = source.strip_prefix("<!--") {
        let Some((_, rest)) = comment.split_once("-->") else {
            break;
        };
        source = rest.trim_start();
    }
    source
}

fn starts_markup(source: &str, tag: &str) -> bool {
    source
        .get(..tag.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(tag))
        && source
            .as_bytes()
            .get(tag.len())
            .is_some_and(|next| *next == b'>' || next.is_ascii_whitespace())
}

fn trim_windows_fragment(fragment: &str) -> String {
    if !starts_markup(markup_start(fragment), "<body") {
        return trim_html(fragment);
    }
    // A body element carries attributes from the original selection. Parsing
    // it as a fragment drops the body tag and its attributes.
    let document = format!("<html>{}</html>", fragment.trim_start_matches('\u{feff}'));
    let trimmed = trim_html(&document);
    if trimmed == document {
        return fragment.to_owned();
    }
    Html::parse_document(&trimmed)
        .root_element()
        .child_elements()
        .find(|element| element.value().name() == "body")
        .map_or_else(|| fragment.to_owned(), |body| body.html())
}

struct WindowsHtml<'a> {
    header: &'a str,
    fragment: &'a str,
    context: Option<(&'a str, &'a str)>,
    selection: Option<Range<usize>>,
}

impl<'a> WindowsHtml<'a> {
    fn parse(source: &'a str) -> Option<Self> {
        source.strip_prefix("Version:")?;
        let start = html_offset(source, "StartFragment:")?;
        let end = html_offset(source, "EndFragment:")?;
        let fragment = source.get(start..end)?;
        let (header, context) = match (
            html_field(source, "StartHTML:")?,
            html_field(source, "EndHTML:")?,
        ) {
            ("-1", "-1") => (source.get(..start)?, None),
            (html_start, html_end) => {
                let html_start = html_start.parse::<usize>().ok()?;
                let html_end = html_end.parse::<usize>().ok()?;
                let before = source.get(html_start..start)?;
                let after = source.get(end..html_end)?;
                (source.get(..html_start)?, Some((before, after)))
            }
        };
        // Offset fields must be in the header, not matching lines from the document.
        for key in [
            "Version:",
            "StartHTML:",
            "EndHTML:",
            "StartFragment:",
            "EndFragment:",
        ] {
            html_field(header, key)?;
        }
        let selection = match (
            html_field(header, "StartSelection:"),
            html_field(header, "EndSelection:"),
        ) {
            (None, None) => None,
            (Some(first), Some(last)) => {
                let first = first.parse::<usize>().ok()?.checked_sub(start)?;
                let last = last.parse::<usize>().ok()?.checked_sub(start)?;
                fragment.get(first..last)?;
                Some(first..last)
            }
            _ => return None,
        };
        Some(Self {
            header,
            fragment,
            context,
            selection,
        })
    }
}

pub(crate) struct MarkedHtml {
    pub document: Html,
    pub start: String,
    pub end: String,
}

impl MarkedHtml {
    fn parse(before: &str, fragment: &str, after: &str) -> Self {
        // Comments locate the byte boundaries without adding visible text.
        let id = uuid::Uuid::new_v4();
        let start = format!("tp-start-{id}");
        let end = format!("tp-end-{id}");
        let document = Html::parse_document(&format!(
            "{before}<!--{start}-->{fragment}<!--{end}-->{after}"
        ));
        Self {
            document,
            start,
            end,
        }
    }

    fn ancestors(&self, marker: &str) -> Option<Vec<ElementRef<'_>>> {
        let boundary =
            self.document.tree.root().descendants().find(
                |node| matches!(node.value(), Node::Comment(comment) if &**comment == marker),
            )?;
        Some(boundary.ancestors().filter_map(ElementRef::wrap).collect())
    }
}

pub(crate) fn windows_html_display_context(source: &str) -> Option<MarkedHtml> {
    let WindowsHtml {
        fragment,
        context,
        selection,
        ..
    } = WindowsHtml::parse(source)?;
    if context.is_none() && selection.is_none() {
        return None;
    }
    let (before, after) = context.unwrap_or_default();
    let selection = selection.unwrap_or(0..fragment.len());
    Some(MarkedHtml::parse(
        &format!("{before}{}", &fragment[..selection.start]),
        &fragment[selection.clone()],
        &format!("{}{after}", &fragment[selection.end..]),
    ))
}

// CF_HTML offsets are UTF-8 byte offsets. Preserve the source URL, styles and
// fragment boundaries while trimming the fragment and its inert end context.
pub fn trim_windows_html(bytes: &[u8]) -> Option<Vec<u8>> {
    let source = std::str::from_utf8(bytes).ok()?.trim_end_matches('\0');
    let WindowsHtml {
        header: original,
        fragment,
        context,
        selection,
    } = WindowsHtml::parse(source)?;
    if selection
        .as_ref()
        .is_some_and(|range| *range != (0..fragment.len()))
    {
        // The standalone serializer cannot rebase a separate selection inside the fragment.
        return Some(bytes.to_vec());
    }
    let (before, after) = context.unwrap_or_default();
    let trimmed = trim_windows_fragment(fragment);
    if trimmed != fragment && context.is_some() {
        let marked = MarkedHtml::parse(before, fragment, after);
        let start = marked.ancestors(&marked.start);
        let end = marked.ancestors(&marked.end);
        if start.is_none() || start != end {
            // A fragment parser can discard a tag when it closes an element opened outside it.
            return Some(bytes.to_vec());
        }
    }
    let compact_after = compact_html_end_context(after);
    if trimmed == fragment && compact_after == after {
        return Some(bytes.to_vec());
    }
    let selection = selection.map(|_| 0..trimmed.len());
    Some(encode_windows_html(
        html_field(original, "Version:")?,
        html_field(original, "SourceURL:"),
        context.map(|(before, _)| (before, compact_after.as_str())),
        &trimmed,
        selection,
    ))
}

fn encode_windows_html(
    version: &str,
    source_url: Option<&str>,
    context: Option<(&str, &str)>,
    fragment: &str,
    selection: Option<Range<usize>>,
) -> Vec<u8> {
    let (before, after) = context.unwrap_or_default();
    let mut header = format!("Version:{version}\r\n");
    if context.is_some() {
        header.push_str("StartHTML:0000000000\r\nEndHTML:0000000000\r\n");
    } else {
        header.push_str("StartHTML:-1\r\nEndHTML:-1\r\n");
    }
    header.push_str("StartFragment:0000000000\r\nEndFragment:0000000000\r\n");
    if selection.is_some() {
        header.push_str("StartSelection:0000000000\r\nEndSelection:0000000000\r\n");
    }
    if let Some(url) = source_url {
        header.push_str("SourceURL:");
        header.push_str(url);
        header.push_str("\r\n");
    }
    let start_html = header.len();
    let start_fragment = start_html + before.len();
    let end_fragment = start_fragment + fragment.len();
    let selection = selection.unwrap_or(0..0);
    for (key, value) in [
        ("StartHTML", start_html),
        ("EndHTML", end_fragment + after.len()),
        ("StartFragment", start_fragment),
        ("EndFragment", end_fragment),
        ("StartSelection", start_fragment + selection.start),
        ("EndSelection", start_fragment + selection.end),
    ] {
        header = header.replacen(
            &format!("{key}:0000000000\r\n"),
            &format!("{key}:{value:010}\r\n"),
            1,
        );
    }
    format!("{header}{before}{fragment}{after}\0").into_bytes()
}

#[cfg(any(windows, test))]
pub(crate) fn windows_clipboard_html(bytes: &[u8]) -> Option<std::borrow::Cow<'_, [u8]>> {
    use std::borrow::Cow;

    if bytes.starts_with(b"Version:") {
        return Some(Cow::Borrowed(bytes));
    }
    let html = std::str::from_utf8(bytes).ok()?.trim_end_matches('\0');
    if html.is_empty() || html.contains('\0') {
        return None;
    }
    let start = markup_start(html);
    if ["<!doctype", "<html", "<head", "<body"]
        .iter()
        .any(|tag| starts_markup(start, tag))
    {
        let document = Html::parse_document(html);
        let root = document.root_element();
        let head = root
            .child_elements()
            .find(|element| element.value().name() == "head")?;
        let body = root
            .child_elements()
            .find(|element| element.value().name() == "body")?;
        let open = html_open_tags([root.value()].into_iter())?;
        let open_body = html_open_tags([body.value()].into_iter())?;
        let before = format!(
            "<!DOCTYPE html>{open}{}{open_body}<!--StartFragment-->",
            head.html()
        );
        return Some(Cow::Owned(encode_windows_html(
            "1.0",
            None,
            Some((&before, "<!--EndFragment--></body></html>")),
            &body.inner_html(),
            None,
        )));
    }
    Some(Cow::Owned(encode_windows_html(
        "1.0",
        None,
        Some((
            "<html><body><!--StartFragment-->",
            "<!--EndFragment--></body></html>",
        )),
        html,
        None,
    )))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn windows_html_to_macos(bytes: &[u8]) -> Option<String> {
    use scraper::Selector;

    let source = std::str::from_utf8(bytes).ok()?.trim_end_matches('\0');
    let WindowsHtml {
        header,
        fragment,
        context,
        selection,
    } = WindowsHtml::parse(source)?;
    let selection = selection.unwrap_or(0..fragment.len());
    let partial_selection = selection != (0..fragment.len());
    let selected = &fragment[selection.clone()];
    let source_url = html_field(header, "SourceURL:")
        .and_then(|url| url::Url::parse(url).ok())
        .filter(|url| !url.cannot_be_a_base());
    let base_html = |url: Option<&url::Url>| {
        url.map_or_else(String::new, |url| {
            let href = url.as_str().replace('&', "&amp;").replace('"', "&quot;");
            format!("<base href=\"{href}\">")
        })
    };
    let fragment_only =
        || (!partial_selection).then(|| format!("{}{selected}", base_html(source_url.as_ref())));
    if context.is_none() && !partial_selection {
        return fragment_only();
    }

    let (before, after) = context.unwrap_or(("<html><body>", "</body></html>"));
    let marked = MarkedHtml::parse(
        &format!("{before}{}", &fragment[..selection.start]),
        selected,
        &format!("{}{after}", &fragment[selection.end..]),
    );
    let document = &marked.document;
    let ancestors = |marker: &str| {
        let mut tags = marked.ancestors(marker)?;
        if let Some(body) = tags.iter().position(|el| el.value().name() == "body") {
            tags.truncate(body + 1);
        } else if tags
            .first()
            .is_some_and(|element| element.value().name() == "html")
        {
            // CF_HTML can mark the whole body as the selection. The fragment
            // already contains the body tag, while its head lives in the context.
            tags.clear();
        } else {
            return None;
        }
        Some(tags)
    };
    let (Some(start), Some(end)) = (ancestors(&marked.start), ancestors(&marked.end)) else {
        return fragment_only();
    };

    let head = Selector::parse("head style, head link[rel~='stylesheet' i], head base").unwrap();
    let base = Selector::parse("head base[href]").unwrap();
    let base_href = document.select(&base).next().and_then(|el| el.attr("href"));
    let resolved_base = source_url.and_then(|url| url.join(base_href.unwrap_or_default()).ok());
    let mut html = html_open_tags(std::iter::once(document.root_element().value()))?;
    html.push_str("<head><meta charset=\"utf-8\">");
    html.push_str(&base_html(resolved_base.as_ref()));
    for element in document.select(&head) {
        html.push_str(&element.html());
    }
    html.push_str("</head>");
    // Copy just the selected bytes, their enclosing elements and stylesheet metadata.
    html.push_str(&html_open_tags(
        start.into_iter().rev().map(|el| el.value()),
    )?);
    html.push_str(selected);
    for element in end {
        html.push_str("</");
        html.push_str(element.value().name());
        html.push('>');
    }
    html.push_str("</html>");
    Some(html)
}

#[cfg(any(windows, target_os = "macos", test))]
fn html_open_tags<'a>(
    elements: impl Iterator<Item = &'a scraper::node::Element>,
) -> Option<String> {
    use html5ever::serialize::{HtmlSerializer, Serializer};

    let mut bytes = Vec::new();
    let mut serializer = HtmlSerializer::new(&mut bytes, Default::default());
    for element in elements {
        serializer
            .start_elem(
                element.name.clone(),
                element
                    .attrs
                    .iter()
                    .map(|(name, value)| (name, value.as_ref())),
            )
            .ok()?;
    }
    String::from_utf8(bytes).ok()
}

/// Keep all RTF control groups and remove only trailing visible whitespace tokens.
/// With other code pages or font charsets, trim explicit control whitespace and
/// treat ANSI bytes and escapes as opaque.
pub fn trim_rtf(source: &[u8]) -> Vec<u8> {
    #[derive(Clone, Copy)]
    struct State {
        hidden: bool,
        uc: usize,
    }
    let mut state = State {
        hidden: false,
        uc: 1,
    };
    let mut stack = Vec::new();
    let mut spaces = Vec::new();
    let mut explicit_spaces_start = 0;
    let mut ansi_is_windows_1252 = true;
    let mut has_literal_high_bytes = false;
    let mut i = 0;
    while i < source.len() {
        let start = i;
        let mut visible = None;
        let mut ansi_byte = false;
        match source[i] {
            b'{' => {
                stack.push(state);
                i += 1;
            }
            b'}' => {
                let Some(previous) = stack.pop() else {
                    return source.to_vec();
                };
                state = previous;
                i += 1;
            }
            b'\r' | b'\n' | 0 => {
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= source.len() {
                    return source.to_vec();
                }
                match source[i] {
                    b'*' => {
                        state.hidden = true;
                        i += 1;
                    }
                    b'~' => {
                        visible = Some(true);
                        i += 1;
                    }
                    b'\\' | b'{' | b'}' | b'_' | b'-' => {
                        visible = Some(false);
                        i += 1;
                    }
                    b'\'' if i + 2 < source.len() => {
                        let Some(code) = std::str::from_utf8(&source[i + 1..i + 3])
                            .ok()
                            .and_then(|s| u8::from_str_radix(s, 16).ok())
                        else {
                            return source.to_vec();
                        };
                        ansi_byte = true;
                        visible = Some(matches!(code, 9 | 10 | 13 | 32 | 160));
                        i += 3;
                    }
                    b'\'' => return source.to_vec(),
                    byte if byte.is_ascii_alphabetic() => {
                        let (word, number) = rtf_word(source, &mut i);
                        match word {
                            b"ansicpg" | b"cpg" if number != Some(1252) => {
                                ansi_is_windows_1252 = false;
                            }
                            b"fcharset" if number != Some(0) => ansi_is_windows_1252 = false,
                            b"mac" | b"pc" | b"pca" => ansi_is_windows_1252 = false,
                            b"pict" | b"object" => {
                                if !state.hidden {
                                    spaces.clear();
                                    explicit_spaces_start = 0;
                                }
                                state.hidden = true;
                            }
                            b"fonttbl" | b"colortbl" | b"stylesheet" | b"info" | b"fldinst"
                            | b"header" | b"footer" | b"filetbl" | b"listtable"
                            | b"listoverridetable" => state.hidden = true,
                            b"uc" => state.uc = number.unwrap_or(1).max(0) as usize,
                            b"par" | b"line" | b"tab" | b"enspace" | b"emspace" | b"qmspace" => {
                                visible = Some(true);
                            }
                            b"u" => {
                                let Some(code) = number.and_then(|n| i16::try_from(n).ok()) else {
                                    return source.to_vec();
                                };
                                let code = code as u16;
                                visible = Some(
                                    char::from_u32(code as u32).is_some_and(char::is_whitespace),
                                );
                                let fallback_start = i;
                                skip_rtf_fallback(source, &mut i, state.uc);
                                has_literal_high_bytes |=
                                    source[fallback_start..i].iter().any(|byte| *byte >= 128);
                            }
                            b"bin" => {
                                let Some(length) = number.and_then(|n| usize::try_from(n).ok())
                                else {
                                    return source.to_vec();
                                };
                                let Some(end) =
                                    i.checked_add(length).filter(|end| *end <= source.len())
                                else {
                                    return source.to_vec();
                                };
                                i = end;
                                visible = Some(false);
                            }
                            b"emdash" | b"endash" | b"bullet" | b"lquote" | b"rquote"
                            | b"ldblquote" | b"rdblquote" | b"zwj" | b"zwnj" | b"page"
                            | b"sect" | b"column" | b"row" | b"cell" | b"nestrow" | b"nestcell" => {
                                visible = Some(false);
                            }
                            _ => {}
                        }
                    }
                    _ => {
                        visible = Some(false);
                        i += 1;
                    }
                }
            }
            byte => {
                has_literal_high_bytes |= byte >= 128;
                ansi_byte = true;
                visible = Some(byte.is_ascii_whitespace() || byte == 160);
                i += 1;
            }
        }
        if !state.hidden {
            match visible {
                Some(true) => {
                    spaces.push(start..i);
                    if ansi_byte {
                        explicit_spaces_start = spaces.len();
                    }
                }
                Some(false) => {
                    spaces.clear();
                    explicit_spaces_start = 0;
                }
                None => {}
            }
        }
    }
    if !stack.is_empty() || (!ansi_is_windows_1252 && has_literal_high_bytes) {
        return source.to_vec();
    }
    let spaces = if ansi_is_windows_1252 {
        &spaces[..]
    } else {
        &spaces[explicit_spaces_start..]
    };
    let mut result = Vec::with_capacity(source.len());
    let mut copied = 0;
    for range in spaces {
        result.extend_from_slice(&source[copied..range.start]);
        copied = range.end;
    }
    result.extend_from_slice(&source[copied..]);
    result
}

fn rtf_word<'a>(source: &'a [u8], i: &mut usize) -> (&'a [u8], Option<i32>) {
    let start = *i;
    while source.get(*i).is_some_and(u8::is_ascii_alphabetic) {
        *i += 1;
    }
    let word = &source[start..*i];
    let number_start = *i;
    if source.get(*i) == Some(&b'-') {
        *i += 1;
    }
    while source.get(*i).is_some_and(u8::is_ascii_digit) {
        *i += 1;
    }
    let number = std::str::from_utf8(&source[number_start..*i])
        .ok()
        .and_then(|s| s.parse().ok());
    if source.get(*i) == Some(&b' ') {
        *i += 1;
    }
    (word, number)
}

fn skip_rtf_fallback(source: &[u8], i: &mut usize, count: usize) {
    let mut skipped = 0;
    while skipped < count {
        match source.get(*i) {
            None | Some(b'{' | b'}') => break,
            Some(b'\r' | b'\n') => {
                *i += 1;
                continue;
            }
            Some(b'\\') => match source.get(*i + 1) {
                Some(b'\'') if *i + 3 < source.len() => *i += 4,
                None | Some(b'\'') => break,
                Some(byte) if byte.is_ascii_alphabetic() => {
                    *i += 1;
                    let (word, number) = rtf_word(source, i);
                    if word == b"bin" {
                        *i = i
                            .saturating_add(number.unwrap_or(0).max(0) as usize)
                            .min(source.len());
                    }
                }
                Some(_) => *i += 2,
            },
            Some(_) => *i += 1,
        }
        skipped += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn windows_html_fixture(before: &str, fragment: &str, after: &str) -> Vec<u8> {
        let mut header = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\nSourceURL:http://localhost:5173/\r\n".to_owned();
        let start = header.len() + before.len();
        for (key, offset) in [
            ("StartHTML", header.len()),
            ("EndHTML", start + fragment.len() + after.len()),
            ("StartFragment", start),
            ("EndFragment", start + fragment.len()),
        ] {
            header = header.replace(&format!("{key}:0000000000"), &format!("{key}:{offset:010}"));
        }
        format!("{header}{before}{fragment}{after}\0").into_bytes()
    }

    #[test]
    fn cf_html_removes_footer_whitespace_that_codex_turns_into_two_spaces() {
        let text = "开启后，关闭面板仍保留内容且不挂起，快捷键唤出更快，但会占用更多内存。";
        let fragment = format!("<span style=\"color:rgb(91,100,114)\">{text}</span>");
        let before = "<html>\r\n<body>\r\n<!--StartFragment-->";
        let source = windows_html_fixture(
            before,
            &fragment,
            "<!--EndFragment-->\r\n</body>\r\n</html>",
        );
        let original = String::from_utf8(source.clone()).unwrap();
        let body_text = |html: &str| {
            Html::parse_document(html)
                .select(&scraper::Selector::parse("body").unwrap())
                .next()
                .unwrap()
                .text()
                .collect::<String>()
        };
        // Codex's HTML reader replaces each DOM text-node newline with a space.
        assert!(body_text(&original[original.find("<html>").unwrap()..]).ends_with("\n\n"));
        let cleaned = trim_windows_html(&source).unwrap();
        let output = String::from_utf8(cleaned.clone()).unwrap();
        let offset = |key: &str| -> usize {
            output
                .lines()
                .find_map(|line| line.strip_prefix(key)?.parse().ok())
                .unwrap()
        };
        let html = &output[offset("StartHTML:")..offset("EndHTML:")];
        assert_eq!(body_text(html).trim_start(), text);
        assert_eq!(
            &output[offset("StartFragment:")..offset("EndFragment:")],
            fragment
        );
        assert_eq!(offset("EndHTML:"), output.len() - 1);
        assert!(output.contains("SourceURL:http://localhost:5173/"));
        assert_eq!(trim_windows_html(&cleaned).unwrap(), cleaned);
    }

    #[test]
    fn cf_html_keeps_following_source_content_and_selection_whitespace() {
        let fragment = "<b>  first</b><br>    second";
        let source = windows_html_fixture(
            "<html><head><style>b{color:red}</style></head><body><!--StartFragment-->",
            fragment,
            "<!--EndFragment-->\n<p>following source text </p>\n</body>\n</html>",
        );
        assert_eq!(trim_windows_html(&source).unwrap(), source);
        assert_eq!(
            compact_html_end_context("<!--EndFragment-->\r\n</span>\n</body>\n</html>"),
            "<!--EndFragment--></span></body></html>"
        );
        for suffix in [
            "<!--EndFragment-->\n<img src='x'>",
            "<!--unfinished\n",
            "</span extra>\n",
            "</span>\nvisible",
            "</span>\u{00a0}",
        ] {
            assert_eq!(compact_html_end_context(suffix), suffix);
        }
    }

    #[test]
    fn cf_html_without_document_context_still_trims_the_fragment() {
        let url = "https://example.com/path/";
        let source = encode_windows_html("0.9", Some(url), None, "<b>中文&nbsp; </b><br>", None);
        let trimmed = trim_windows_html(&source).unwrap();
        let html = std::str::from_utf8(&trimmed).unwrap();
        assert_eq!(html_field(html, "StartHTML:"), Some("-1"));
        assert_eq!(html_field(html, "EndHTML:"), Some("-1"));
        assert_eq!(html_field(html, "SourceURL:"), Some(url));
        assert_eq!(windows_html_fragment(html), Some("<b>中文</b>"));
        assert_eq!(trim_windows_html(&trimmed).unwrap(), trimmed);
        assert_eq!(
            windows_html_to_macos(&trimmed).unwrap(),
            "<base href=\"https://example.com/path/\"><b>中文</b>"
        );
    }

    #[test]
    fn macos_conversion_keeps_styles_and_only_selected_body_text() {
        let before = "<!DOCTYPE html><html><head><base href='../assets/'><style>.note b{color:red}</style><link rel='stylesheet' href='clipboard.css'></head><body class='theme'><p>before</p><div class='note' style='font-size:20px'><b>unselected prefix<!--StartFragment-->";
        let fragment = "中文</b><a href='link'> middle </a><i>last";
        let after = "<!--EndFragment-->unselected suffix</i></div><p>after</p></body></html>";
        let source = encode_windows_html(
            "1.0",
            Some("https://example.com/path/page"),
            Some((before, after)),
            fragment,
            None,
        );
        let output = windows_html_to_macos(&source).unwrap();
        let document = Html::parse_document(&output);
        let select = |query| {
            document
                .select(&scraper::Selector::parse(query).unwrap())
                .next()
                .unwrap()
        };
        assert_eq!(
            select("body.theme > .note").attr("style"),
            Some("font-size:20px")
        );
        assert_eq!(
            select("body").text().collect::<String>(),
            "中文 middle last"
        );
        assert_eq!(select(".note > b").text().collect::<String>(), "中文");
        assert_eq!(select(".note > i").text().collect::<String>(), "last");
        assert_eq!(select("a").attr("href"), Some("link"));
        assert_eq!(
            select("head base").attr("href"),
            Some("https://example.com/assets/")
        );
        assert_eq!(
            select("head style").text().collect::<String>(),
            ".note b{color:red}"
        );
        assert_eq!(select("head link").attr("href"), Some("clipboard.css"));
    }

    #[test]
    fn cf_html_keeps_a_separate_selection_and_macos_pastes_that_selection() {
        let fragment = "<b>previous 中文 following </b><br>";
        let start = fragment.find("中文").unwrap();
        let end = start + "中文".len();
        let context = Some((
            "<html><body><!--StartFragment-->",
            "<!--EndFragment--></body></html>",
        ));
        let source = encode_windows_html("1.0", None, context, fragment, Some(start..end));
        assert_eq!(trim_windows_html(&source).unwrap(), source);
        let output = windows_html_to_macos(&source).unwrap();
        assert!(output.contains("<b>中文</b>"));
        assert!(!output.contains("previous") && !output.contains("following"));

        let source = encode_windows_html("1.0", None, context, fragment, Some(0..fragment.len()));
        let trimmed = trim_windows_html(&source).unwrap();
        let html = std::str::from_utf8(&trimmed).unwrap();
        assert_eq!(
            html_offset(html, "StartSelection:"),
            html_offset(html, "StartFragment:")
        );
        assert_eq!(
            html_offset(html, "EndSelection:"),
            html_offset(html, "EndFragment:")
        );
        assert_eq!(
            windows_html_fragment(html),
            Some("<b>previous 中文 following</b>")
        );
    }

    #[test]
    fn cf_html_retains_trailing_whitespace_when_trimming_would_drop_enclosing_tags() {
        let before = "<html><body><b><!--StartFragment-->";
        let fragment = "first</b><i>second </i><br>";
        let after = "<!--EndFragment--></body></html>";
        let source = encode_windows_html("1.0", None, Some((before, after)), fragment, None);
        assert_eq!(trim_windows_html(&source).unwrap(), source);
    }

    #[test]
    fn windows_conversion_prepares_utf8_and_preserves_native_bytes() {
        let foreign = "<span style='color:red'>中文</span>";
        let bytes = windows_clipboard_html(foreign.as_bytes()).unwrap();
        let encoded = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(windows_html_fragment(encoded), Some(foreign));
        assert_eq!(
            windows_clipboard_html(&bytes).as_deref(),
            Some(bytes.as_ref())
        );
        assert!(windows_clipboard_html(b"<span>\xff</span>").is_none());
        assert!(windows_clipboard_html(b"<b>\0x</b>").is_none());
    }

    #[test]
    fn html_document_conversion_keeps_head_styles_and_body_markup() {
        let before = "<!DOCTYPE html><html lang='zh'><head><style>.note{color:red}</style></head>";
        let body = "<body class='page'><b class='note'>中文</b></body>";
        let native = format!("{before}{body}</html>");
        let encoded = windows_clipboard_html(native.as_bytes()).unwrap();
        let encoded = std::str::from_utf8(&encoded).unwrap();
        let begin = html_offset(encoded, "StartHTML:").unwrap();
        let end = html_offset(encoded, "EndHTML:").unwrap();
        assert_eq!(
            windows_html_fragment(encoded),
            Some("<b class=\"note\">中文</b>")
        );
        let source = &encoded[begin..end];
        assert_eq!(source.matches("<html").count(), 1);
        assert_eq!(source.matches("<body").count(), 1);
        assert!(source.contains("<head><style>.note{color:red}</style></head>"));
        assert!(source.contains("<body class=\"page\"><!--StartFragment-->"));

        let wrapped = format!("{before}<!--StartFragment-->");
        let encoded = encode_windows_html(
            "1.0",
            None,
            Some((&wrapped, "<!--EndFragment--></html>")),
            body,
            None,
        );
        let decoded = windows_html_to_macos(&encoded).unwrap();
        assert!(decoded.contains("<style>.note{color:red}</style>"));
        assert!(decoded.contains(body));
    }

    #[test]
    fn html_document_detection_ignores_a_bom_and_leading_comments() {
        let prefix = "\u{feff}<!-- generator -->\r\n<!-- another comment -->";
        let native = format!("{prefix}<!DOCTYPE html><html><head><style>b{{color:red}}</style></head><body class='page'><b>中文&nbsp;</b></body></html>");
        let cleaned = trim_html(&native);
        assert!(cleaned.contains("head><style>b{color:red}</style></head>"));
        let encoded = windows_clipboard_html(cleaned.as_bytes()).unwrap();
        let encoded = std::str::from_utf8(&encoded).unwrap();
        assert_eq!(windows_html_fragment(encoded), Some("<b>中文</b>"));
        assert!(encoded.contains("<body class=\"page\"><!--StartFragment-->"));
    }

    #[test]
    fn cleanup_preserves_the_head_and_styled_body_without_an_html_root() {
        let source = "<head><style>b{font-size:18px}</style></head><body style='color:red'><b>x&nbsp;</b></body>";
        let cleaned = trim_html(source);
        assert!(cleaned.contains("<head><style>b{font-size:18px}</style></head>"));
        assert!(cleaned.contains("<body style=\"color:red\"><b>x</b></body>"));
        assert_eq!(
            trim_html("<body style='color:red'><b>x&nbsp;</b></body>"),
            "<html><head></head><body style=\"color:red\"><b>x</b></body></html>"
        );
    }

    #[test]
    fn cf_html_trims_a_whole_body_selection_without_dropping_its_attributes() {
        let source = encode_windows_html(
            "1.0",
            None,
            Some(("<html><!--StartFragment-->", "<!--EndFragment--></html>")),
            "<body style='color:red'>x&nbsp;</body>",
            None,
        );
        let trimmed = trim_windows_html(&source).unwrap();
        let trimmed = std::str::from_utf8(&trimmed).unwrap();
        assert_eq!(
            windows_html_fragment(trimmed),
            Some("<body style=\"color:red\">x</body>")
        );
    }

    #[test]
    fn mac_html_full_document_also_cleans_footer_without_losing_formatting() {
        let output = trim_html("<html>\r\n<body>\r\n<!--StartFragment--><b>  first</b><br>    second<!--EndFragment-->\r\n</body>\r\n</html>");
        let doc = Html::parse_document(&output);
        let body = doc
            .select(&scraper::Selector::parse("body").unwrap())
            .next()
            .unwrap();
        assert!(body.inner_html().contains("<b>  first</b><br>    second"));
        assert!(!body
            .text()
            .collect::<String>()
            .ends_with(char::is_whitespace));
    }
    #[test]
    fn html_keeps_styles_links_and_inner_whitespace() {
        let html = trim_html("<div style=\"color:red\"><b>  first  </b><br><a href=\"https://example.com\">second&nbsp; </a><br><p><br></p></div>");
        assert_eq!(html, "<div style=\"color:red\"><b>  first  </b><br><a href=\"https://example.com\">second</a></div>");
        assert!(trim_html("<b>text</b><img src=\"x\"> ").contains("<img src=\"x\">"));
    }
    #[test]
    fn codex_selection_removes_only_terminal_empty_paragraphs_and_is_idempotent() {
        let source = "<p><strong style=\"color:red\">first</strong></p><p></p><p>    <a href=\"https://example.com\">last</a></p><p><span>&nbsp;</span></p>";
        let expected = "<p><strong style=\"color:red\">first</strong></p><p></p><p>    <a href=\"https://example.com\">last</a></p>";
        assert_eq!(trim_html(source), expected);
        assert_eq!(trim_html(expected), expected);
        let unchanged = "<p class='keep-this-spelling'><b>text</b></p>";
        assert_eq!(trim_html(unchanged), unchanged);
    }
    #[test]
    fn html_preserves_table_structure_and_document_styles() {
        assert_eq!(
            trim_html("<tr><td style=\"color:red\">cell&nbsp; </td></tr>"),
            "<tr><td style=\"color:red\">cell</td></tr>"
        );
        let full = trim_html("<!doctype html><html><head><style>b { color: red }</style></head><body style=\"font-size:20px\"><b>文字 </b><br></body></html>");
        assert!(full.contains("<style>b { color: red }</style>"));
        assert!(full.contains("<body style=\"font-size:20px\"><b>文字</b></body>"));
    }

    #[test]
    fn html_retains_a_document_with_no_body_element() {
        let source = "<!doctype html><html><frameset><frame src='page.html'></frameset></html>";
        assert_eq!(trim_html(source), source);
    }

    #[test]
    fn html_preserves_trailing_empty_table_cells_and_rows() {
        for source in [
            "<table><tr><td>A</td><td></td></tr></table>",
            "<table><tr><td>A</td><td></td></tr><tr><td></td><td></td></tr></table>",
            "<table><thead><tr><th>A</th><th></th></tr></thead><tbody><tr><td></td><td></td></tr></tbody><tfoot><tr><td colspan=\"2\"></td></tr></tfoot></table>",
            "<tr><td>A</td><td></td></tr><tr><td></td><td></td></tr>",
            "<td>A</td><td></td>",
            "<table><tr><td></td></tr></table>",
        ] {
            assert_eq!(trim_html(source), source);
        }
    }

    #[test]
    fn html_cleans_empty_paragraphs_without_removing_table_or_list_structure() {
        let source = "<div><table><tbody><tr><td style=\"color:red\">A</td><td colspan=\"2\"><p><span>&nbsp;</span><br></p></td></tr><tr><td></td><td></td></tr></tbody></table><p><br></p></div>";
        let expected = "<div><table><tbody><tr><td style=\"color:red\">A</td><td colspan=\"2\"><p><span>&nbsp;</span><br></p></td></tr><tr><td></td><td></td></tr></tbody></table></div>";
        assert_eq!(trim_html(source), expected);
        assert_eq!(trim_html(expected), expected);
        assert_eq!(
            trim_html("<ul><li>A</li><li></li></ul><p><br></p>"),
            "<ul><li>A</li><li></li></ul>"
        );
        assert_eq!(
            trim_html("<table><tbody><tr><td>A</td><td><p><br></p></td></tr></tbody></table>"),
            "<table><tbody><tr><td>A</td><td></td></tr></tbody></table>"
        );
    }

    #[test]
    fn cf_html_offsets_follow_unicode_bytes_and_preserve_context() {
        let header = "Version:1.0\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\nSourceURL:https://example.com/\r\n";
        let before = "<html><head><style>b{color:red}</style></head><body><!--StartFragment-->";
        let fragment = "<b>中文&nbsp; </b><br>";
        let after = "<!--EndFragment--></body></html>";
        let start = header.len() + before.len();
        let mut source = header.to_owned();
        for (key, offset) in [
            ("StartHTML", header.len()),
            ("EndHTML", start + fragment.len() + after.len()),
            ("StartFragment", start),
            ("EndFragment", start + fragment.len()),
        ] {
            source = source.replace(&format!("{key}:0000000000"), &format!("{key}:{offset:010}"));
        }
        source.push_str(&format!("{before}{fragment}{after}"));
        let bytes = trim_windows_html(source.as_bytes()).unwrap();
        let output = String::from_utf8(bytes).unwrap();
        let read_offset = |key: &str| -> usize {
            output
                .lines()
                .find_map(|s| s.strip_prefix(key)?.trim().parse().ok())
                .unwrap()
        };
        assert_eq!(
            &output[read_offset("StartFragment:")..read_offset("EndFragment:")],
            "<b>中文</b>"
        );
        assert!(output.contains("<style>b{color:red}</style>"));
        assert!(output.contains("SourceURL:https://example.com/"));
        assert_eq!(read_offset("EndHTML:"), output.trim_end_matches('\0').len());
        assert!(trim_windows_html(b"broken HTML header").is_none());
    }
    #[test]
    fn rtf_keeps_formatting_groups_and_inner_lines() {
        assert_eq!(
            trim_rtf(br"{\rtf1{\fonttbl{\f0 Arial;}}\b  first  \line second\b0  \par\par}"),
            br"{\rtf1{\fonttbl{\f0 Arial;}}\b  first  \line second\b0 }"
        );
        assert_eq!(trim_rtf(br"{\rtf1{\b text  }\par}"), br"{\rtf1{\b text}}");
        assert_eq!(
            trim_rtf(br"{\rtf1 text\u160?\'a0\tab\par}"),
            br"{\rtf1 text}"
        );
        assert_eq!(trim_rtf(br"{\rtf1 text \emdash}"), br"{\rtf1 text \emdash}");
    }

    #[test]
    fn rtf_treats_inline_picture_as_content_when_trimming_whitespace() {
        assert_eq!(
            trim_rtf(br"{\rtf1\ansi\ansicpg932 first\line{\pict\pngblip 89504e47}\par}"),
            br"{\rtf1\ansi\ansicpg932 first\line{\pict\pngblip 89504e47}}"
        );
        let with_space = br"{\rtf1\ansi\ansicpg932 first {\pict\pngblip 89504e47}}";
        assert_eq!(trim_rtf(with_space), with_space);
        assert_eq!(
            trim_rtf(br"{\rtf1\ansi\ansicpg932 first {\pict\pngblip 89504e47}\par}"),
            with_space,
        );
    }

    #[test]
    fn rtf_trims_documented_whitespace_without_interpreting_multibyte_escapes() {
        assert_eq!(
            trim_rtf(br"{\rtf1\ansi\ansicpg932 \'82\'a0\par\tab}"),
            br"{\rtf1\ansi\ansicpg932 \'82\'a0}"
        );
        assert_eq!(
            trim_rtf(br"{\rtf1\ansi\ansicpg936 \'81\'a0 \par}"),
            br"{\rtf1\ansi\ansicpg936 \'81\'a0 }"
        );
        assert_eq!(
            trim_rtf(br"{\rtf1\ansi\ansicpg99999 text\par\'a0\line}"),
            br"{\rtf1\ansi\ansicpg99999 text\par\'a0}"
        );
        let late_encoding = br"{\rtf1 text\par{\ansicpg932 \'82\'a0}}";
        assert_eq!(trim_rtf(late_encoding), late_encoding);
    }

    #[test]
    fn rtf_preserves_escaped_legacy_font_bytes() {
        for source in [
            br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0\fcharset128 MS Gothic;}}\f0 \'82\'a0\par}"
                .as_slice(),
            br"{\rtf1\ansi{\fonttbl{\f0\cpg932 MS Gothic;}}\f0 \'82\'a0\par}".as_slice(),
            br"{\rtf1\ansi{\fonttbl{\f0\fcharset2 Symbol;}}\f0 \'a0\par}".as_slice(),
            br"{\rtf1\ansi{\fonttbl{\f0\fcharset1 Default;}}\f0 \'a0\par}".as_slice(),
            br"{\rtf1\mac text\'a0\par}".as_slice(),
            br"{\rtf1\pc text\'a0\par}".as_slice(),
            br"{\rtf1\pca text\'a0\par}".as_slice(),
        ] {
            let mut expected = source[..source.len() - b"\\par}".len()].to_vec();
            expected.push(b'}');
            assert_eq!(trim_rtf(source), expected);
        }
        assert_eq!(
            trim_rtf(br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0\fcharset0\cpg1252 Arial;}}\f0 text\'a0\tab\par}"),
            br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0\fcharset0\cpg1252 Arial;}}\f0 text}"
        );
    }

    #[test]
    fn rtf_keeps_structure_and_stops_unicode_fallback_at_group_boundaries() {
        assert_eq!(trim_rtf(br"{\rtf1 text\page\par}"), br"{\rtf1 text\page}");
        assert_eq!(
            trim_rtf(br"{\rtf1\uc2147483647{\u160}\par}"),
            br"{\rtf1\uc2147483647{}}"
        );
        assert_eq!(
            trim_rtf(br"{\rtf1\uc1 text\u160\emdash\par}"),
            br"{\rtf1\uc1 text}"
        );
    }
}
