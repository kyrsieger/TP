//! Read clipboard character formatting and align it to the saved plain text.
use scraper::{ElementRef, Html, Node};
use tp_core::records::{InlineStyle, Record, StyledSpan};

pub fn styles<'a>(store: &crate::Store, record: &'a Record) -> &'a [StyledSpan] {
    let Some(cache) = &record.rich_styles else {
        return &[];
    };
    cache.get_or_init(|| {
        let formats = store.read_data().ok().and_then(|_guard| {
            store
                .db
                .lock()
                .ok()?
                .query_row(
                    "SELECT clipboard_html, clipboard_rtf FROM records WHERE id=?1 AND body=?2",
                    [&record.id, &record.body],
                    |row| {
                        Ok((
                            row.get::<_, Option<Vec<u8>>>(0)?,
                            row.get::<_, Option<Vec<u8>>>(1)?,
                        ))
                    },
                )
                .ok()
        });
        let (html, rtf) = formats.unwrap_or_default();
        combined_styles(&record.body, html.as_deref(), rtf.as_deref())
    })
}

// The record marker already identifies a standalone link. Only mixed text
// needs inline link icons. Ignore surrounding clipboard whitespace.
fn single_anchor(body: &str, spans: &[RichSpan]) -> bool {
    let mut anchor = None;
    let mut end = 0;
    for span in spans {
        if !body[end..span.range.start].trim().is_empty() {
            return false;
        }
        end = span.range.end;
        if body[span.range.clone()].trim().is_empty() {
            continue;
        }
        let Some(link) = span.style.link else {
            return false;
        };
        if *anchor.get_or_insert(link) != link {
            return false;
        }
    }
    anchor.is_some() && body[end..].trim().is_empty()
}

pub(crate) fn standalone_link(body: &str, html: &[u8]) -> bool {
    html_styles(html, body).is_some_and(|styles| single_anchor(body, &styles.spans))
}

fn combined_styles(body: &str, html: Option<&[u8]>, rtf: Option<&[u8]>) -> Vec<StyledSpan> {
    let mut html = html
        .and_then(|html| html_styles(html, body))
        .unwrap_or_default();
    if single_anchor(body, &html.spans) {
        for span in &mut html.spans {
            span.style.link = None;
        }
    }
    let rtf = rtf
        .and_then(|rtf| rtf_styles(rtf, body))
        .unwrap_or_default();
    // Filter each representation independently so a web page's fill cannot
    // hide a highlight supplied by the other clipboard format.
    merge_styles(
        body.len(),
        [
            local_highlights(body, rtf),
            local_highlights(body, html),
            markdown_code_styles(body),
        ],
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RichStyle {
    link: Option<usize>,
    weight: Option<u16>,
    italic: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
    monospace: Option<bool>,
    background: Background,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Background {
    #[default]
    Unspecified,
    Clear,
    /// The visible fill and the outermost inline fill behind it. A different
    /// color inside a full-width wrapper can still be local emphasis.
    Inline {
        rgb: u32,
        base: u32,
    },
    Highlight(u32),
}

impl Background {
    fn inline(rgb: u32) -> Self {
        Self::Inline { rgb, base: rgb }
    }

    fn or(self, fallback: Self) -> Self {
        match self {
            Self::Unspecified => fallback,
            _ => self,
        }
    }

    fn rgb(self) -> Option<u32> {
        match self {
            Self::Inline { rgb, .. } | Self::Highlight(rgb) => Some(rgb),
            _ => None,
        }
    }
}

impl RichStyle {
    // A declaration that clears a property still takes priority over an earlier format.
    fn over(self, fallback: Self) -> Self {
        Self {
            link: self.link.or(fallback.link),
            weight: self.weight.or(fallback.weight),
            italic: self.italic.or(fallback.italic),
            underline: self.underline.or(fallback.underline),
            strike: self.strike.or(fallback.strike),
            monospace: self.monospace.or(fallback.monospace),
            background: self.background.or(fallback.background),
        }
    }

    fn display(self) -> InlineStyle {
        InlineStyle {
            link: self.link,
            weight: self.weight,
            italic: self.italic,
            underline: self.underline.unwrap_or(false),
            strike: self.strike.unwrap_or(false),
            monospace: self.monospace.unwrap_or(false),
            background: self.background.rgb(),
        }
    }
}

struct RichSpan {
    range: std::ops::Range<usize>,
    style: RichStyle,
}

#[derive(Default)]
struct AlignedStyles {
    spans: Vec<RichSpan>,
    fill_boundaries: Vec<usize>,
}

fn push_span(spans: &mut Vec<RichSpan>, range: std::ops::Range<usize>, style: RichStyle) {
    if style == RichStyle::default() || range.is_empty() {
        return;
    }
    match spans.last_mut() {
        Some(span) if span.range.end == range.start && span.style == style => {
            span.range.end = range.end;
        }
        _ => spans.push(RichSpan { range, style }),
    }
}

// Browsers can also put the page color on every inline run. A uniform fill
// across a paragraph or table cell is not emphasis, even when interrupted by
// changes of typeface or by an explicit <mark> / RTF highlighter.
fn local_highlights(body: &str, aligned: AlignedStyles) -> Vec<RichSpan> {
    let AlignedStyles {
        spans,
        fill_boundaries,
    } = aligned;
    if !spans
        .iter()
        .any(|s| matches!(s.style.background, Background::Inline { .. }))
    {
        return spans;
    }
    let mut result = Vec::with_capacity(spans.len());
    let mut remaining = spans.as_slice();
    let mut offset = 0;
    let rows = fill_boundaries
        .into_iter()
        .chain([body.len()])
        .flat_map(|end| {
            let section = &body[offset..end];
            offset = end;
            section.split_inclusive(['\r', '\n'])
        });
    let mut start = 0;
    for line in rows {
        if remaining.is_empty() {
            break;
        }
        let end = start + line.len();
        let count = remaining.partition_point(|s| s.range.start < end);
        let row = &remaining[..count];
        let clip = |span: &RichSpan| span.range.start.max(start)..span.range.end.min(end);
        let mut cursor = start;
        let mut base_fill = None;
        let mut visible_fill = None;
        let mut uniform_base = true;
        let mut uniform_visible = true;
        let covered = row.iter().all(|span| {
            let range = clip(span);
            let gap = &body[cursor..range.start];
            cursor = range.end;
            if !gap.trim().is_empty() {
                return false;
            }
            if body[range].trim().is_empty() {
                return true;
            }
            match span.style.background {
                Background::Highlight(_) => true,
                Background::Inline { rgb, base } => {
                    uniform_visible &= *visible_fill.get_or_insert(rgb) == rgb;
                    uniform_base &= *base_fill.get_or_insert(base) == base;
                    uniform_visible || uniform_base
                }
                _ => false,
            }
        }) && body[cursor..end].trim().is_empty();
        let fill = if uniform_visible {
            visible_fill
        } else {
            base_fill
        };
        for span in row {
            let mut style = span.style;
            // A whitespace-only slice (including the LF in CRLF) has no ink
            // from which to infer a fill. Don't leave a stripe on the separator.
            if covered
                && matches!(style.background, Background::Inline { rgb, .. } if fill.is_none_or(|color| color == rgb))
            {
                style.background = Background::Unspecified;
            }
            push_span(&mut result, clip(span), style);
        }
        remaining = &remaining[row.partition_point(|s| s.range.end <= end)..];
        start = end;
    }
    result
}

fn merge_styles<const N: usize>(len: usize, layers: [Vec<RichSpan>; N]) -> Vec<StyledSpan> {
    let mut layers = layers.map(|spans| spans.into_iter().peekable());
    let mut merged: Vec<StyledSpan> = Vec::new();
    let mut offset = 0;
    while offset < len {
        let mut next = len;
        let mut style = RichStyle::default();
        for spans in &mut layers {
            if spans.peek().is_some_and(|span| span.range.end <= offset) {
                spans.next();
            }
            if let Some(span) = spans.peek() {
                if offset < span.range.start {
                    next = next.min(span.range.start);
                } else {
                    next = next.min(span.range.end);
                    style = span.style.over(style);
                }
            }
        }
        let style = style.display();
        if style != InlineStyle::default() {
            match merged.last_mut() {
                Some(span) if span.range.end == offset && span.style == style => {
                    span.range.end = next;
                }
                _ => merged.push(StyledSpan {
                    range: offset..next,
                    style,
                }),
            }
        }
        offset = next;
    }
    merged
}

fn packed_rgb(red: u8, green: u8, blue: u8) -> u32 {
    u32::from_be_bytes([0, red, green, blue])
}

fn css_rgba(value: &str) -> Option<cssparser_color::RgbaLegacy> {
    let mut input = cssparser::ParserInput::new(value);
    let color = cssparser::Parser::new(&mut input)
        .parse_entirely(cssparser_color::Color::parse)
        .ok()?;
    let cssparser_color::Color::Rgba(rgba) = color else {
        return None;
    };
    Some(rgba)
}

// HTML presentational attributes follow the HTML Standard's legacy color rules.
fn legacy_html_color(input: &str) -> Option<u32> {
    if input.is_empty() {
        return None;
    }
    let value = input.trim_ascii();
    if value.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if let Ok((r, g, b)) = cssparser::color::parse_named_color(value) {
        return Some(packed_rgb(r, g, b));
    }
    if let Some(hex) = value
        .strip_prefix('#')
        .filter(|hex| matches!(hex.len(), 3 | 6))
    {
        if let Ok((r, g, b, _)) = cssparser::color::parse_hash_color(hex.as_bytes()) {
            return Some(packed_rgb(r, g, b));
        }
    }

    // Non-BMP characters count as two zeroes before the 128-digit limit.
    let mut digits: Vec<_> = value
        .chars()
        .flat_map(|ch| std::iter::repeat_n(ch.to_digit(16).unwrap_or(0) as u8, ch.len_utf16()))
        .take(128)
        .skip(usize::from(value.starts_with('#')))
        .collect();
    let width = digits.len().max(1).div_ceil(3);
    digits.resize(3 * width, 0);
    let channels = [
        &digits[..width],
        &digits[width..2 * width],
        &digits[2 * width..],
    ];
    let mut start = width.saturating_sub(8);
    while width - start > 2 && channels.iter().all(|channel| channel[start] == 0) {
        start += 1;
    }
    let [r, g, b] = channels.map(|channel| {
        if width == 1 {
            channel[0]
        } else {
            channel[start] * 16 + channel[start + 1]
        }
    });
    Some(packed_rgb(r, g, b))
}

fn monospace_family(families: &str) -> bool {
    families.split(',').any(|name| {
        matches!(
            name.trim()
                .trim_matches(['\'', '"'])
                .to_ascii_lowercase()
                .as_str(),
            "monospace"
                | "ui-monospace"
                | "consolas"
                | "menlo"
                | "monaco"
                | "cascadia code"
                | "cascadia mono"
                | "courier"
                | "courier new"
                | "sfmono-regular"
                | "sf mono"
                | "liberation mono"
                | "dejavu sans mono"
        )
    })
}

#[derive(Copy, Clone)]
enum CssProperty {
    Weight,
    Italic,
    Decoration,
    Fill,
    Family,
    Display,
    Visibility,
}

#[derive(Copy, Clone, Default)]
struct HtmlTextStyle {
    inline: RichStyle,
    block_fill: Option<u32>,
    block: bool,
    table_cell: bool,
    display_suppressed: bool,
    visibility_hidden: bool,
}

impl HtmlTextStyle {
    fn for_element(self, element: ElementRef<'_>) -> Self {
        let name = element.value().name();
        let mut current = self;
        if self.display_suppressed || matches!(name, "script" | "style" | "template" | "noscript") {
            current.display_suppressed = true;
            return current;
        }

        current.display_suppressed = element.attr("hidden").is_some();
        current.inline.underline = None;
        current.inline.strike = None;
        let style = &mut current.inline;
        if matches!(
            name,
            "body" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th"
        ) {
            if let Some(rgb) = element.attr("bgcolor").and_then(legacy_html_color) {
                style.background = Background::inline(rgb);
            }
        }
        match name {
            "b" | "strong" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => style.weight = Some(700),
            "i" | "em" | "cite" => style.italic = Some(true),
            "u" | "ins" => style.underline = Some(true),
            "s" | "strike" | "del" => style.strike = Some(true),
            "mark" => style.background = Background::Highlight(0xffff00),
            "code" | "pre" | "kbd" | "samp" | "tt" => style.monospace = Some(true),
            _ => {}
        }
        current.table_cell = matches!(name, "th" | "td");
        current.block = matches!(
            name,
            "html"
                | "body"
                | "main"
                | "section"
                | "article"
                | "header"
                | "footer"
                | "aside"
                | "nav"
                | "div"
                | "p"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "blockquote"
                | "pre"
                | "ul"
                | "ol"
                | "li"
                | "dl"
                | "dt"
                | "dd"
                | "figure"
                | "figcaption"
                | "table"
                | "caption"
                | "thead"
                | "tbody"
                | "tfoot"
                | "tr"
        ) || current.table_cell;
        if let Some(inline) = element.attr("style") {
            current.apply_css(inline, self);
        }
        // Remember container colors only to recognize the same fill repeated
        // on descendants. They must never become character highlights.
        if let Background::Inline { rgb, .. } = current.inline.background {
            if name == "mark" || matches!(self.inline.background, Background::Highlight(_)) {
                current.inline.background = Background::Highlight(rgb);
            } else if current.block || current.block_fill == Some(rgb) {
                current.block_fill = Some(rgb);
                current.inline.background = Background::Unspecified;
            } else if let Background::Inline { base, .. } = self.inline.background {
                current.inline.background = Background::Inline { rgb, base };
            }
        } else if current.block && current.inline.background == Background::Clear {
            current.inline.background = Background::Unspecified;
        }
        // An ancestor's decoration continues across descendant text, even when
        // a descendant's declaration disables its own decoration.
        let propagated = |local: Option<bool>, parent| {
            if parent == Some(true) {
                parent
            } else {
                local.or(parent)
            }
        };
        current.inline.underline = propagated(current.inline.underline, self.inline.underline);
        current.inline.strike = propagated(current.inline.strike, self.inline.strike);
        current
    }

    fn apply_css(&mut self, declarations: &str, parent: Self) {
        use cssparser::{parse_important, Delimiter, ParseError, Parser, ParserInput, Token};

        let default_display_suppressed = self.display_suppressed;
        let default_block = self.block;
        let default_table_cell = self.table_cell;
        let mut priorities = [false; CssProperty::Visibility as usize + 1];
        let mut input = ParserInput::new(declarations);
        let mut parser = Parser::new(&mut input);
        while !parser.is_exhausted() {
            let declaration = parser.parse_until_after(Delimiter::Semicolon, |input| {
                let property = match input.expect_ident()?.to_ascii_lowercase().as_str() {
                    "font-weight" => CssProperty::Weight,
                    "font-style" => CssProperty::Italic,
                    "text-decoration" | "text-decoration-line" => CssProperty::Decoration,
                    "background-color" | "background" => CssProperty::Fill,
                    "font-family" => CssProperty::Family,
                    "display" => CssProperty::Display,
                    "visibility" => CssProperty::Visibility,
                    _ => return Err(input.new_custom_error(())),
                };
                input.expect_colon()?;
                let value = input.parse_until_before(Delimiter::Bang, |input| {
                    input.skip_whitespace();
                    let start = input.position();
                    let mut end = start;
                    while !input.is_exhausted() {
                        if matches!(
                            input.next()?,
                            Token::Function(_)
                                | Token::ParenthesisBlock
                                | Token::SquareBracketBlock
                                | Token::CurlyBracketBlock
                        ) {
                            input.parse_nested_block(|nested| {
                                while nested.next().is_ok() {}
                                Ok(())
                            })?;
                        }
                        end = input.position();
                    }
                    Ok(input.slice(start..end))
                })?;
                let important = !input.is_exhausted();
                if important {
                    parse_important(input)?;
                }
                Ok::<_, ParseError<'_, ()>>((property, value.to_ascii_lowercase(), important))
            });
            let Ok((property, value, important)) = declaration else {
                continue;
            };
            let prioritized = &mut priorities[property as usize];
            if (*prioritized && !important) || value.is_empty() {
                continue;
            }

            use CssProperty::*;
            match property {
                Weight => {
                    self.inline.weight = match value.as_str() {
                        "bold" | "bolder" => Some(700),
                        "normal" | "initial" => Some(400),
                        "lighter" => Some(300),
                        "inherit" | "unset" => parent.inline.weight,
                        _ => {
                            let Ok(weight @ 1..=1000) = value.parse::<u16>() else {
                                continue;
                            };
                            Some(weight)
                        }
                    };
                }
                Italic => {
                    self.inline.italic = match value.as_str() {
                        "normal" | "initial" => Some(false),
                        "italic" | "oblique" => Some(true),
                        "inherit" | "unset" => parent.inline.italic,
                        _ if value.starts_with("oblique ") => Some(true),
                        _ => continue,
                    };
                }
                Decoration => {
                    let names = || value.split_ascii_whitespace();
                    if !names().any(|name| {
                        matches!(
                            name,
                            "none"
                                | "underline"
                                | "line-through"
                                | "overline"
                                | "blink"
                                | "initial"
                                | "inherit"
                                | "unset"
                        )
                    }) {
                        continue;
                    }
                    self.inline.underline = Some(names().any(|name| name == "underline"));
                    self.inline.strike = Some(names().any(|name| name == "line-through"));
                }
                Fill => {
                    let underlying = parent.inline.background.or(Background::Clear);
                    self.inline.background = match value.as_str() {
                        "transparent" | "none" | "initial" | "inherit" | "unset" => underlying,
                        _ => {
                            let Some(rgba) = css_rgba(&value) else {
                                continue;
                            };
                            match rgba.alpha {
                                0. => underlying,
                                1. => {
                                    Background::inline(packed_rgb(rgba.red, rgba.green, rgba.blue))
                                }
                                _ => continue,
                            }
                        }
                    };
                }
                Family => {
                    self.inline.monospace = Some(match value.as_str() {
                        "inherit" | "unset" => parent.inline.monospace.unwrap_or(false),
                        _ => monospace_family(&value),
                    });
                }
                Display => match value.as_str() {
                    "none" => self.display_suppressed = true,
                    "revert" | "revert-layer" => {
                        self.display_suppressed = default_display_suppressed;
                        self.block = default_block;
                        self.table_cell = default_table_cell;
                    }
                    "inherit" => {
                        self.display_suppressed = parent.display_suppressed;
                        self.block = parent.block;
                        self.table_cell = parent.table_cell;
                    }
                    "inline" | "block" | "inline-block" | "flow-root" | "list-item"
                    | "contents" | "flex" | "inline-flex" | "grid" | "inline-grid" | "table"
                    | "inline-table" | "table-row" | "table-cell" | "table-caption"
                    | "table-column" | "table-column-group" | "table-row-group"
                    | "table-header-group" | "table-footer-group" | "ruby" | "ruby-base"
                    | "ruby-text" | "initial" | "unset" => {
                        self.display_suppressed = false;
                        self.table_cell = value == "table-cell";
                        self.block = matches!(
                            value.as_str(),
                            "block" | "flow-root" | "list-item" | "flex" | "grid"
                        ) || value.starts_with("table");
                    }
                    _ => continue,
                },
                Visibility => {
                    self.visibility_hidden = match value.as_str() {
                        "visible" | "initial" => false,
                        "hidden" | "collapse" => true,
                        "inherit" | "unset" | "revert" | "revert-layer" => parent.visibility_hidden,
                        _ => continue,
                    };
                }
            }
            *prioritized = important;
        }
    }
}

fn html_styles(bytes: &[u8], original: &str) -> Option<AlignedStyles> {
    let source = std::str::from_utf8(bytes).ok()?.trim_end_matches('\0');
    let source = if source.starts_with("Version:") {
        use crate::clipboard_text::{windows_html_display_context, windows_html_fragment};
        // Keep the enclosing elements while matching only the selected text.
        if let Some(marked) = windows_html_display_context(source) {
            if let Some(spans) = html_document_styles(
                &marked.document,
                original,
                Some((&marked.start, &marked.end)),
            ) {
                return Some(spans);
            }
        }
        windows_html_fragment(source)?
    } else {
        source
    };
    html_document_styles(&Html::parse_document(source), original, None)
}

fn html_document_styles(
    document: &Html,
    original: &str,
    boundaries: Option<(&str, &str)>,
) -> Option<AlignedStyles> {
    align_html_document(document, boundaries, TextAlignment::strict(original)).or_else(|| {
        align_html_document(
            document,
            boundaries,
            TextAlignment::with_list_markers(original),
        )
    })
}

fn align_html_document(
    document: &Html,
    boundaries: Option<(&str, &str)>,
    mut aligned: TextAlignment<'_>,
) -> Option<AlignedStyles> {
    let body = document
        .root_element()
        .child_elements()
        .find(|child| child.value().name() == "body")?;
    let (start, end) = boundaries.unzip();
    let mut included = start.is_none();
    let mut complete = end.is_none();
    let mut next_link = 0;
    let mut stack = vec![(
        HtmlTextStyle::default(),
        false,
        document.tree.root().children(),
        None,
    )];
    while let Some((style, in_body, children, list_item)) = stack.last_mut() {
        let style = *style;
        let in_body = *in_body;
        let Some(node) = children.next() else {
            aligned.end_list_item(*list_item);
            stack.pop();
            continue;
        };
        match node.value() {
            Node::Comment(comment) if start == Some(&**comment) => included = true,
            Node::Comment(comment) if included && end == Some(&**comment) => {
                complete = true;
                break;
            }
            Node::Text(text)
                if in_body && included && !style.display_suppressed && !style.visibility_hidden =>
            {
                aligned.push(text.chars(), style.inline)?;
            }
            _ => {
                if let Some(element) = ElementRef::wrap(node) {
                    let mut style = style.for_element(element);
                    if included && in_body && style.table_cell && !style.display_suppressed {
                        aligned.cell_boundary();
                    }
                    if element.value().name() == "a"
                        && element
                            .attr("href")
                            .is_some_and(|href| !href.trim().is_empty())
                    {
                        style.inline.link = Some(next_link);
                        next_link += 1;
                    }
                    let is_body = element.id() == body.id();
                    let mut list_item = None;
                    if aligned.allows_list_markers()
                        && included
                        && in_body
                        && !style.display_suppressed
                        && !style.visibility_hidden
                        && element.value().name() == "li"
                    {
                        let marker =
                            node.parent().and_then(ElementRef::wrap).and_then(
                                |parent| match parent.value().name() {
                                    "ol" => Some(ListMarker::Ordered),
                                    "ul" | "menu" => Some(ListMarker::Unordered),
                                    _ => None,
                                },
                            );
                        if let Some(marker) = marker {
                            list_item = aligned.start_list_item(marker);
                        }
                    }
                    stack.push((style, in_body || is_body, node.children(), list_item));
                }
            }
        }
    }
    if !complete {
        return None;
    }
    for (_, _, _, list_item) in stack.into_iter().rev() {
        aligned.end_list_item(list_item);
    }
    aligned.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_anchor_uses_record_marker_without_implicit_underline() {
        let html = b"Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000246\r\nStartFragment:0000000141\r\nEndFragment:0000000214\r\n<html>\r\n<body>\r\n<!--StartFragment--><a href=\"https://example.org/docs/one-two-3456777\">Example Link Title</a><!--EndFragment--></body></html>\0";
        let body = "Example Link Title";
        assert!(standalone_link(body, html));
        assert!(combined_styles(body, Some(html), None).is_empty());
    }

    #[test]
    fn standalone_link_ignores_highlighted_trailing_whitespace() {
        let html = br#"<mark><a href="https://example.org">Title</a> </mark>"#;
        assert!(standalone_link("Title ", html));
        let styles = combined_styles("Title ", Some(html), None);
        assert!(style_at(&styles, 5).background.is_some());
        assert!(styles.iter().all(|span| span.style.link.is_none()));
        assert!(!standalone_link(
            "Title x",
            br#"<mark><a href="x">Title</a> x</mark>"#
        ));
    }

    #[test]
    fn standalone_link_keeps_source_formatting_and_excludes_mixed_text() {
        let html = br#"<a href="https://example.org"><u>A</u> <b>B</b></a>"#;
        let body = "  A B\r\n";
        assert!(standalone_link(body, html));
        let styles = combined_styles(body, Some(html), None);
        assert!(style_at(&styles, 2).underline);
        assert_eq!(style_at(&styles, 4).weight, Some(700));
        assert!(styles.iter().all(|span| span.style.link.is_none()));
        assert!(!standalone_link("AB", br#"<a href="a">A</a>B"#));
        assert!(!standalone_link(
            "AB",
            br#"<a href="a">A</a><a href="b">B</a>"#
        ));
    }

    #[test]
    fn anchors_keep_explicit_underlines() {
        let html = br#"<a href="one">A <b>B</b></a><a href="two"><u>C</u></a><u>D</u>"#;
        let parsed = combined_styles("A BCD", Some(html), None);
        let styles = (0..5).map(|i| style_at(&parsed, i)).collect::<Vec<_>>();
        assert_eq!(
            styles.iter().map(|s| s.link).collect::<Vec<_>>(),
            [Some(0), Some(0), Some(0), Some(1), None]
        );
        assert_eq!(
            styles.iter().map(|s| s.underline).collect::<Vec<_>>(),
            [false, false, false, true, true]
        );
    }

    fn html_display_styles(html: &[u8], body: &str) -> Vec<StyledSpan> {
        let spans = html_styles(html, body).unwrap();
        merge_styles(body.len(), [local_highlights(body, spans)])
    }

    fn style_at(spans: &[StyledSpan], offset: usize) -> InlineStyle {
        spans
            .iter()
            .find(|span| span.range.contains(&offset))
            .map(|span| span.style)
            .unwrap_or_default()
    }

    #[test]
    fn web_headings_and_paragraphs_use_theme_colors_even_with_repeated_inline_fills() {
        let body = "标题\r\n这是一段正文。";
        let html = r#"<h2 style="color:rgb(26,54,93);background-color:rgb(254,253,251)">标题</h2>
            <p style="color:rgb(100,116,139);background-color:rgb(254,253,251)">这是一段正文。</p>"#;
        let spans = combined_styles(body, Some(html.as_bytes()), None);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 0.."标题".len());
        assert_eq!(
            spans[0].style,
            InlineStyle {
                weight: Some(700),
                ..Default::default()
            }
        );

        let dark = "<span style='background:#222;color:white'>标题</span>\
            <span style='background:#333'>这是一段</span><span style='background:#333'>正文。</span>";
        assert!(html_display_styles(dark.as_bytes(), body).is_empty());
        let single = b"<span style='color:white;background:black'>all</span>";
        assert!(html_display_styles(single, " all \r\n").is_empty());
    }

    #[test]
    fn preview_keeps_opaque_local_backgrounds_without_source_ink() {
        for white in ["rgba(255,255,255,1)", "rgb(255 255 255 / 100%)"] {
            let html = format!("a <span style='color:#323a45;background:{white}'>sample</span>");
            let spans = html_display_styles(html.as_bytes(), "a sample");
            assert_eq!(spans[0].range, 2..8);
            assert_eq!(spans[0].style.background, Some(0xffffff));
        }
        for html in [
            "a <span style='background:rgba(255,255,255,0.5)'>sample</span>",
            "<div style='background:lime'>a <span style='background:blue;background:rgba(0,0,0,0)'>sample</span></div>",
            "<p style='background:#abc'>a <span style='background:#abc'>sample</span></p>",
            "a <span style='display:block;background:#abc'>sample</span>",
        ] {
            assert!(html_display_styles(html.as_bytes(), "a sample").is_empty(), "{html}");
        }
    }

    #[test]
    fn inline_wrappers_drop_the_outer_fill_and_keep_the_local_emphasis() {
        let html =
            b"<span style='background:white'>A<span style='background:yellow'>B</span>C</span>";
        let spans = html_display_styles(html, "ABC");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 1..2);
        assert_eq!(spans[0].style.background, Some(0xffff00));
        let nested = b"<span style='background:white'><b style='background:yellow'>all</b></span>";
        let spans = html_display_styles(nested, "all");
        assert_eq!(spans[0].style.background, None);
        assert_eq!(spans[0].style.weight, Some(700));
        let display = b"x<span style='display:block;display:inline;background:yellow'>y</span>";
        assert_eq!(
            style_at(&html_display_styles(display, "xy"), 1).background,
            Some(0xffff00)
        );
    }

    #[test]
    fn uniform_visible_fill_is_ignored_across_different_inline_wrappers() {
        let html = b"<span style='background:white'>A</span>\
            <span style='background:black'><b style='background:white'>B</b></span>";
        let spans = html_display_styles(html, "AB");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 1..2);
        assert_eq!(spans[0].style.background, None);
        assert_eq!(spans[0].style.weight, Some(700));

        let mixed =
            b"<span style='background:white'>A</span><span style='background:lime'>B</span>";
        let spans = html_display_styles(mixed, "AB");
        assert_eq!(style_at(&spans, 0).background, Some(0xffffff));
        assert_eq!(style_at(&spans, 1).background, Some(0x00ff00));
    }

    #[test]
    fn display_inline_overrides_default_block_fill_until_reverted() {
        let html = b"A<div style='display:inline;background:yellow'>B</div>C";
        let spans = html_display_styles(html, "ABC");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 1..2);
        assert_eq!(spans[0].style.background, Some(0xffff00));
        let reverted = b"A<div style='display:inline;display:revert;background:yellow'>B</div>C";
        assert!(html_display_styles(reverted, "ABC").is_empty());
        let inherited = b"<p>A<span style='display:inherit;background:yellow'>B</span>C</p>";
        assert!(html_display_styles(inherited, "ABC").is_empty());
    }

    #[test]
    fn generated_list_labels_do_not_turn_an_entire_item_into_a_highlight() {
        let html = b"<ul><li><span style='background:#eee'>A</span></li></ul>\
            <ol><li><span style='background:#fff'>B</span></li>\
            <li>C <span style='background:lime'>D</span></li></ol>";
        let body = "• A\r\n1. B\r\n2. C D";
        let spans = html_display_styles(html, body);
        assert_eq!(spans.len(), 1);
        assert_eq!(&body[spans[0].range.clone()], "D");
        assert_eq!(spans[0].style.background, Some(0x00ff00));
    }

    #[test]
    fn only_generated_list_labels_are_excluded_from_fill_coverage() {
        let body = "A. Smith";
        let literal_html = b"A. <b style='background:yellow'>Smith</b>";
        let numbered_html = b"<ol><li><b style='background:yellow'>Smith</b></li></ol>";
        let literal_rtf = br"{\rtf1\ansi{\colortbl;\red255\green255\blue0;}A. {\cb1\b Smith}}";
        let numbered_rtf =
            br"{\rtf1\ansi{\colortbl;\red255\green255\blue0;}{\listtext A.\tab}{\cb1\b Smith}}";
        for (html, rtf, expected) in [
            (Some(literal_html.as_slice()), None, Some(0xffff00)),
            (None, Some(literal_rtf.as_slice()), Some(0xffff00)),
            (Some(numbered_html.as_slice()), None, None),
            (None, Some(numbered_rtf.as_slice()), None),
        ] {
            let spans = combined_styles(body, html, rtf);
            assert_eq!(spans.len(), 1);
            assert_eq!(&body[spans[0].range.clone()], "Smith");
            assert_eq!(spans[0].style.weight, Some(700));
            assert_eq!(spans[0].style.background, expected);
        }
    }

    #[test]
    fn inline_fill_is_evaluated_per_line_without_fragmenting_shared_typography() {
        let html = b"<strong style='background:blue'>A B C</strong> D";
        let body = "A\r\nB\nC D";
        let spans = html_display_styles(html, body);
        assert_eq!(spans.len(), 2);
        assert_eq!(&body[spans[0].range.clone()], "A\r\nB\n");
        assert_eq!(spans[0].style.background, None);
        assert_eq!(spans[0].style.weight, Some(700));
        assert_eq!(&body[spans[1].range.clone()], "C");
        assert_eq!(spans[1].style.background, Some(0x0000ff));
    }

    #[test]
    fn page_background_does_not_mask_rtf_highlights_or_html_character_styles() {
        let body = "A B C D";
        let rtf = br"{\rtf1\ansi{\colortbl;\red255\green255\blue0;}A {\highlight1 B C D}}";
        for page in [
            "<body bgcolor='white'>",
            "<html style='background:#fff'><body>",
            "<body style='background:transparent'>",
            "<div style='background:#fff'>",
        ] {
            let html = format!("{page}A B <span style='background:blue'>C</span> <span style='background:initial'>D</span></body>");
            let spans = combined_styles(body, Some(html.as_bytes()), Some(rtf));
            assert_eq!(style_at(&spans, 0).background, None);
            assert_eq!(style_at(&spans, 2).background, Some(0xffff00));
            assert_eq!(style_at(&spans, 4).background, Some(0x0000ff));
            assert_eq!(style_at(&spans, 6).background, None);
        }
        let mismatch = combined_styles(
            body,
            Some(b"<body bgcolor='red'>different</body>"),
            Some(rtf),
        );
        assert_eq!(style_at(&mismatch, 0).background, None);
        assert_eq!(style_at(&mismatch, 2).background, Some(0xffff00));
    }

    #[test]
    fn explicit_marks_survive_whole_selections_and_typography_changes() {
        let body = "A \u{a0}中\r\nC";
        let html = "<mark style='background:white'>A <b>中</b> C</mark>";
        let spans = html_display_styles(html.as_bytes(), body);
        for (offset, ch) in body.char_indices() {
            let style = style_at(&spans, offset);
            assert_eq!(style.background, Some(0xffffff), "at {offset}");
            assert_eq!(style.weight, (ch == '中').then_some(700));
        }
        let separate = b"<mark>A</mark> <mark>B</mark>";
        assert_eq!(
            style_at(&html_display_styles(separate, "A B"), 1).background,
            None
        );
        let nested = b"<span style='background:white'>A<mark>B</mark>C</span>";
        let spans = html_display_styles(nested, "ABC");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 1..2);
        assert_eq!(spans[0].style.background, Some(0xffff00));
    }

    #[test]
    fn legacy_page_and_font_colors_are_not_character_highlights() {
        let html = b"<body text=' FFFFFF ' bgcolor='112233'>A<font color='abc'>B</font><span style='background:#112233'>C</span></body>";
        assert!(html_display_styles(html, "ABC").is_empty());
    }

    #[test]
    fn legacy_colors_normalize_digits_and_bound_long_inputs() {
        for (value, expected) in [
            ("", None),
            (" Transparent ", None),
            ("#", Some(0)),
            ("#aBc", Some(0xaabbcc)),
            ("chucknorris", Some(0xc00000)),
            ("0abc0def0000", Some(0xabde00)),
            ("😀112233", Some(0x001233)),
        ] {
            assert_eq!(legacy_html_color(value), expected, "{value}");
        }
        let long = "010203".repeat(24);
        assert_eq!(legacy_html_color(&long), Some(0x300110));
    }

    #[test]
    fn legacy_table_row_group_and_cell_backgrounds_are_ignored() {
        let html = b"<table bgcolor='black'><thead bgcolor='red'><tr><th>A</th></tr></thead>\
            <tbody bgcolor='#112233'><tr><td>B</td><td bgcolor='lime'>C</td></tr></tbody>\
            <tfoot bgcolor='blue'><tr><td>D</td></tr><tr bgcolor='white'><td>E</td></tr></tfoot></table>";
        assert!(html_display_styles(html, "ABCDE").is_empty());
    }

    #[test]
    fn cf_html_display_uses_the_selection_and_keeps_its_ancestor_style() {
        let selected = "selected";
        let leading = "<p style='font-weight:bold'>before ";
        let fragment = format!("{leading}{selected} after</p>");
        for context in [
            Some(("<html><body bgcolor='112233'>", "</body></html>")),
            Some((
                "<html><body bgcolor='112233'><!--StartFragment-->",
                "<!--EndFragment--></body></html>",
            )),
            None,
        ] {
            let (before, after) = context.unwrap_or_default();
            let header = |start: usize| {
                let fragment_start = start + before.len();
                let fragment_end = fragment_start + fragment.len();
                let selection_start = fragment_start + leading.len();
                let selection_end = selection_start + selected.len();
                let (html_start, html_end) = context.map_or(("-1".into(), "-1".into()), |_| {
                    (
                        format!("{start:010}"),
                        format!("{:010}", fragment_end + after.len()),
                    )
                });
                format!(
                    "Version:1.0\r\nStartHTML:{html_start}\r\nEndHTML:{html_end}\r\nStartFragment:{fragment_start:010}\r\nEndFragment:{fragment_end:010}\r\nStartSelection:{selection_start:010}\r\nEndSelection:{selection_end:010}\r\n"
                )
            };
            let source = format!("{}{before}{fragment}{after}", header(header(0).len()));
            let spans = combined_styles(selected, Some(source.as_bytes()), None);
            assert_eq!(spans.len(), 1, "{context:?}");
            assert_eq!(spans[0].range, 0..selected.len());
            assert_eq!(spans[0].style.weight, Some(700));
            assert_eq!(spans[0].style.background, None);

            let malformed = source.replace("EndSelection:0", "EndSelection:-");
            let body = "before selected after";
            let spans = combined_styles(body, Some(malformed.as_bytes()), None);
            assert_eq!(spans.len(), 1, "{context:?}");
            assert_eq!(spans[0].range, 0..body.len());
            assert_eq!(spans[0].style.weight, Some(700));
        }
    }

    #[test]
    fn html_styles_follow_original_unicode_offsets_and_inherit_fragment_context() {
        let before = "<html><body>outside <strong><!--StartFragment-->";
        let fragment = "中<i style=\"color:rgb(12, 34, 56)\"> 文</i> <del>gone</del>";
        let after = "<!--EndFragment--></strong> ignored</body></html>";
        let header = |html, start, end, fragment_end| {
            format!(
            "Version:1.0\r\nStartHTML:{html:010}\r\nEndHTML:{end:010}\r\nStartFragment:{start:010}\r\nEndFragment:{fragment_end:010}\r\n"
        )
        };
        let html_start = header(0, 0, 0, 0).len();
        let start = html_start + before.len();
        let fragment_end = start + fragment.len();
        let source = format!(
            "{}{before}{fragment}{after}",
            header(html_start, start, fragment_end + after.len(), fragment_end)
        );
        let original = "中\r\n文 gone ";
        let spans = html_display_styles(source.as_bytes(), original);
        assert_eq!(
            spans
                .iter()
                .map(|span| &original[span.range.clone()])
                .collect::<Vec<_>>(),
            ["中", "文", "gone"]
        );
        assert!(spans.iter().all(|span| span.style.weight == Some(700)));
        assert_eq!(spans[1].style.italic, Some(true));
        assert!(spans[2].style.strike);
        assert!(html_styles(source.as_bytes(), "different text").is_none());
    }

    #[test]
    fn rtf_only_records_use_theme_ink_and_combined_inline_styles() {
        let rtf = br"{\rtf1\ansi{\colortbl;\red255\green0\blue0;}plain {\b\i\ul\cf1 \u20013? text}{\strike done}}";
        let original = "plain 中 text done";
        let spans = combined_styles(original, None, Some(rtf));
        assert_eq!(&original[spans[0].range.clone()], "中 text");
        assert_eq!(
            spans[0].style,
            InlineStyle {
                weight: Some(700),
                italic: Some(true),
                underline: true,
                ..Default::default()
            }
        );
        assert_eq!(&original[spans[1].range.clone()], "done");
        assert!(spans[1].style.strike);
    }

    #[test]
    fn html_list_markers_preserve_item_styles_and_original_offsets() {
        let html = "<ol><li><b>1. Bold</b></li><li><b>中</b></li></ol>";
        for (body, ranges) in [
            ("1.\t1. Bold\r\n2.\t中", [3..10, 15..18]),
            ("1. Bold\r\n2.\t中", [0..7, 12..15]),
        ] {
            let spans = combined_styles(body, Some(html.as_bytes()), None);
            assert_eq!(spans.len(), 2);
            for (span, range) in spans.iter().zip(ranges) {
                assert_eq!(span.range, range);
                assert_eq!(span.style.weight, Some(700));
            }
        }
        let spans = combined_styles("1. Bold\r\n中", Some(html.as_bytes()), None);
        assert_eq!(spans[0].range, 0..12);

        let bullet = "<ul><li><i>Italic</i></li></ul>";
        let spans = combined_styles("  •\u{a0}Italic", Some(bullet.as_bytes()), None);
        assert_eq!(spans[0].range, 7..13);
        assert_eq!(spans[0].style.italic, Some(true));
        assert!(html_styles(b"<b>Bold</b>", "1.\tBold").is_none());
        assert!(html_styles(b"<ol><li><b>Bold</b></li></ol>", "1.Bold").is_none());
        assert!(html_styles(b"<ol><li hidden>hidden</li></ol><b>Bold</b>", "1.\tBold").is_none());
    }

    #[test]
    fn html_empty_list_items_preserve_styles_and_literal_labels() {
        let html = b"<ol><li>First</li><li><br></li><li><b>Third</b></li></ol>";
        let spans = combined_styles("1.\tFirst\r\n2.\t\r\n3.\tThird", Some(html), None);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 18..23);
        assert_eq!(spans[0].style.weight, Some(700));

        let html = b"<ol><li><b>1.</b></li><li><br></li><li><i>Third</i></li></ol>";
        let spans = combined_styles("1.\t\r\n3.\tThird", Some(html), None);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].range, 0..2);
        assert_eq!(spans[0].style.weight, Some(700));
        assert_eq!(spans[1].range, 8..13);
        assert_eq!(spans[1].style.italic, Some(true));
    }

    #[test]
    fn empty_list_items_are_matched_independently_of_the_next_paragraph() {
        let html = b"<ol><li><b>First</b></li><li><br></li></ol><p><i>After</i></p>";
        let rtf = br"{\rtf1\ansi{\listtext 1.\tab}\b First\b0\par
            {\listtext 2.\tab}\par\i After\i0}";
        for (html, rtf) in [(Some(html.as_slice()), None), (None, Some(rtf.as_slice()))] {
            let body = "1.\tFirst\r\n2.\t\r\n  After";
            let spans = combined_styles(body, html, rtf);
            assert_eq!(spans.len(), 2);
            assert_eq!(&body[spans[0].range.clone()], "First");
            assert_eq!(spans[0].style.weight, Some(700));
            assert_eq!(&body[spans[1].range.clone()], "After");
            assert_eq!(spans[1].style.italic, Some(true));
        }

        let html = b"<ol><li><b>First</b></li><li><br></li><li><i>Third</i></li></ol>";
        let body = "1.\tFirst\r\n2.\t\r\n  Third";
        let spans = combined_styles(body, Some(html), None);
        assert_eq!(spans.len(), 2);
        assert_eq!(&body[spans[1].range.clone()], "Third");
        assert_eq!(spans[1].style.italic, Some(true));

        let html = b"<ol><li><b>First</b></li><li><br></li></ol>";
        let body = "1.\tFirst\r\n2.";
        let spans = combined_styles(body, Some(html), None);
        assert_eq!(spans.len(), 1);
        assert_eq!(&body[spans[0].range.clone()], "First");
        assert_eq!(spans[0].style.weight, Some(700));
    }

    #[test]
    fn lists_keep_a_parent_marker_on_its_own_line_before_nested_items() {
        let html = b"<ol><li><ol><li><b>Nested</b></li></ol></li></ol>";
        let body = "1.\t\r\n  1.\tNested";
        let spans = combined_styles(body, Some(html), None);
        assert_eq!(spans.len(), 1);
        assert_eq!(&body[spans[0].range.clone()], "Nested");
        assert_eq!(spans[0].style.weight, Some(700));
    }

    #[test]
    fn rtf_list_markers_preserve_item_styles_and_original_offsets() {
        let rtf = br"{\rtf1\ansi
            {\*\listtable{\list\listtemplateid1{\listlevel\levelnfc0\levelstartat1
            {\leveltext\'02\'00.;}{\levelnumbers\'01;}}\listid1}}
            {\*\listoverridetable{\listoverride\listid1\listoverridecount0\ls1}}
            \pard\plain\ls1\ilvl0{\listtext 1.\tab}\b 1. Bold\b0\par
            \pard\plain\ls1\ilvl0{\listtext 2.\tab}\i\u20013?\i0\par}";
        for (body, ranges) in [
            ("1.\t1. Bold\r\n2.\t中", [3..10, 15..18]),
            ("1. Bold\r\n2.\t中", [0..7, 12..15]),
            ("1. Bold\r\n中", [0..7, 9..12]),
        ] {
            let spans = combined_styles(body, None, Some(rtf));
            assert_eq!(spans.len(), 2);
            assert_eq!(spans[0].range, ranges[0]);
            assert_eq!(spans[0].style.weight, Some(700));
            assert_eq!(spans[1].range, ranges[1]);
            assert_eq!(spans[1].style.italic, Some(true));
        }

        let bullet = br"{\rtf1\ansi{\*\pntext\bullet\tab}\b Bold}";
        assert_eq!(
            combined_styles("•\tBold", None, Some(bullet))[0].range,
            4..8
        );
        assert!(rtf_styles(bullet, "2.\tBold").is_none());
        let hidden = br"{\rtf1\ansi{\*\unknown{\listtext 1.\tab}}\b Bold}";
        assert!(rtf_styles(hidden, "1.\tBold").is_none());
    }

    #[test]
    fn rtf_empty_list_items_preserve_styles_with_or_without_a_final_break() {
        let rtf = br"{\rtf1\ansi{\listtext 1.\tab}First\par
            {\listtext 2.\tab}\par{\listtext 3.\tab}\b Third\b0\par}";
        let spans = combined_styles("1.\tFirst\r\n2.\t\r\n3.\tThird", None, Some(rtf));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 18..23);
        assert_eq!(spans[0].style.weight, Some(700));

        let rtf = br"{\rtf1\ansi{\listtext 1.\tab}\i First\i0\par{\listtext 2.\tab}}";
        let spans = combined_styles("1.\tFirst\r\n2.\t", None, Some(rtf));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 3..8);
        assert_eq!(spans[0].style.italic, Some(true));
    }

    #[test]
    fn rtf_only_records_decode_codepage_1251_and_keep_bold() {
        let rtf = br"{\rtf1\ansi\ansicpg1251 Plain {\b \'cf\'f0\'e8\'e2\'e5\'f2}!}";
        let body = "Plain Привет!";
        let spans = combined_styles(body, None, Some(rtf));
        assert_eq!(spans.len(), 1);
        assert_eq!(&body[spans[0].range.clone()], "Привет");
        assert_eq!(spans[0].style.weight, Some(700));
    }

    #[test]
    fn rtf_double_byte_codepages_keep_character_styles_and_utf8_offsets() {
        let japanese = br"{\rtf1\ansi\ansicpg932 before {\b \'93\'fa\'96\'7b} {\i \'83|} after}";
        let body = "before 日本 ポ after";
        let spans = combined_styles(body, None, Some(japanese));
        assert_eq!(spans.len(), 2);
        assert_eq!(&body[spans[0].range.clone()], "日本");
        assert_eq!(spans[0].style.weight, Some(700));
        assert_eq!(&body[spans[1].range.clone()], "ポ");
        assert_eq!(spans[1].style.italic, Some(true));

        for (rtf, word) in [
            (
                &b"{\\rtf1\\ansi\\ansicpg936 before {\\b \xd6\xd0\\'ce\\'c4} after}"[..],
                "中文",
            ),
            (
                br"{\rtf1\ansi\ansicpg949 before {\b \'c7\'d1\'b1\'db} after}",
                "한글",
            ),
            (
                br"{\rtf1\ansi\ansicpg950 before {\b \'a4\'a4\'a4\'e5} after}",
                "中文",
            ),
        ] {
            let body = format!("before {word} after");
            let spans = combined_styles(&body, None, Some(rtf));
            assert_eq!(spans.len(), 1);
            assert_eq!(&body[spans[0].range.clone()], word);
            assert_eq!(spans[0].style.weight, Some(700));
        }
    }

    #[test]
    fn rtf_double_byte_recovery_respects_groups_and_unicode_fallback() {
        let split = br"{\rtf1\ansi\ansicpg936 {\b \'d6}{\b \'d0}}";
        assert!(rtf_styles(split, "中").is_none());

        let rtf = br"{\rtf1\ansi\ansicpg936 {\b\uc2\u20013\'d6\'d0\'ce\'c4}}";
        let spans = combined_styles("中文", None, Some(rtf));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 0.."中文".len());
        assert_eq!(spans[0].style.weight, Some(700));
        assert!(rtf_styles(rtf, "文字").is_none());
    }

    #[test]
    fn rtf_double_byte_sequences_can_cross_physical_line_breaks() {
        let rtf = b"{\\rtf1\\ansi\\ansicpg936 {\\b \\'d6\r\n\\'d0}}";
        let spans = combined_styles("中", None, Some(rtf));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 0.."中".len());
        assert_eq!(spans[0].style.weight, Some(700));

        let split = b"{\\rtf1\\ansi\\ansicpg936 {\\b \\'d6\r\n\\b1 \\'d0}}";
        assert!(rtf_styles(split, "中").is_none());
    }

    #[test]
    fn rtf_thai_codepage_keeps_styles_from_the_document_and_font() {
        let body = "ก";
        for rtf in [
            &br"{\rtf1\ansi\ansicpg874\b \'a1}"[..],
            br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f1\cpg874 Thai;}}\f1\b \'a1}",
            br"{\rtf1\ansi\ansicpg1252\deff1{\fonttbl{\f1\fcharset222 Thai;}}\b \'a1}",
        ] {
            let spans = combined_styles(body, None, Some(rtf));
            assert_eq!(spans.len(), 1, "{}", String::from_utf8_lossy(rtf));
            assert_eq!(spans[0].range, 0..body.len());
            assert_eq!(spans[0].style.weight, Some(700));
        }
    }

    #[test]
    fn rtf_font_codepages_override_the_document_and_follow_font_changes() {
        let rtf = br"{\rtf1\ansi\ansicpg1252\deff1
            {\*\generator {\fonttbl{\f1\cpg1251 bogus;}}}
            {\fonttbl{\f1\fcharset128{\*\falt \cpg1251 ignored}\bin8 \cpg1251 Mincho\cpg1251;}
            {\f2\fcharset128\cpg936 Song;}{\f3\fcharset204 Arial;}}
            {\b \'82\'a0} {\b\f2 \'d6\'d0} {\b\f3 \'cf\'f0} {\i \'82\'a0}}";
        let body = "あ 中 Пр あ";
        let spans = combined_styles(body, None, Some(rtf));
        assert_eq!(spans.len(), 2);
        assert_eq!(&body[spans[0].range.clone()], "あ 中 Пр");
        assert_eq!(spans[0].style.weight, Some(700));
        assert_eq!(&body[spans[1].range.clone()], "あ");
        assert_eq!(spans[1].style.italic, Some(true));

        let flat = br"{\rtf1\ansi\ansicpg1252{\fonttbl\f7\cpg949 Gulim;\f9\fcharset136 Ming;}\f7\b \'c7\'d1 \f9\'a4\'a4}";
        let spans = combined_styles("한 中", None, Some(flat));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 0..7);
        assert_eq!(spans[0].style.weight, Some(700));
    }

    #[test]
    fn rtf_double_byte_trails_can_use_literal_escapes() {
        let rtf = br"{\rtf1\ansi\ansicpg932 before {\b \'83\\\'83\{\'83\} \'b6\\\{\}} after}";
        let body = "before ソボマ ｶ\\{} after";
        let spans = combined_styles(body, None, Some(rtf));
        assert_eq!(spans.len(), 1);
        assert_eq!(&body[spans[0].range.clone()], "ソボマ ｶ\\{}");
        assert_eq!(spans[0].style.weight, Some(700));

        let split = br"{\rtf1\ansi\ansicpg932 {\b \'83}{\b \\}}";
        assert!(rtf_styles(split, "ソ").is_none());
    }

    #[test]
    fn rich_formats_complement_each_other_alongside_raw_markdown_code() {
        let body = "left `code` right";
        let html = b"<b style='color:blue;font-style:normal'>left `code`</b> right";
        let rtf =
            br"{\rtf1{\colortbl;\red255\green0\blue0;}{\i\ul\cf1 left `code`} {\strike right}}";
        let spans = combined_styles(body, Some(html), Some(rtf));
        assert_eq!(
            spans
                .iter()
                .map(|span| &body[span.range.clone()])
                .collect::<Vec<_>>(),
            ["left `", "code", "`", "right"]
        );
        for span in &spans[..3] {
            assert_eq!(span.style.weight, Some(700));
            assert_eq!(span.style.italic, Some(false));
            assert!(span.style.underline);
        }
        assert!(!spans[0].style.monospace);
        assert!(spans[1].style.monospace);
        assert!(!spans[2].style.monospace);
        assert!(spans[3].style.strike);
    }

    #[test]
    fn explicit_html_decoration_and_family_take_priority_over_rtf() {
        let body = "off/under/both/`code`";
        let html = b"<u style='text-decoration:none;font-family:Arial'><span>off/</span>\
            <span style='text-decoration-line:underline'>under/</span></u>\
            both<span style='font-family:Arial'>/`code`</span>";
        let rtf = br"{\rtf1\ansi{\fonttbl{\f0\fswiss Arial;}{\f1\fmodern Consolas;}}{\f1\ul\strike off/under/both}{\f1 /`code`}}";
        let spans = combined_styles(body, Some(html), Some(rtf));
        assert_eq!(
            spans
                .iter()
                .map(|span| (&body[span.range.clone()], span.style))
                .collect::<Vec<_>>(),
            [
                (
                    "under/",
                    InlineStyle {
                        underline: true,
                        ..Default::default()
                    }
                ),
                (
                    "both",
                    InlineStyle {
                        underline: true,
                        strike: true,
                        monospace: true,
                        ..Default::default()
                    }
                ),
                (
                    "code",
                    InlineStyle {
                        monospace: true,
                        ..Default::default()
                    }
                ),
            ]
        );
    }

    #[test]
    fn explicit_html_color_resets_take_priority_over_rtf() {
        let body = "before reset transparent inside after";
        let html = b"before <span style='color:initial !important;color:yellow;background:initial'>reset</span> \
            <span style='background:transparent'>transparent</span> \
            <span style='background:blue'><span style='background-color:initial'>inside</span></span> after";
        let rtf = br"{\rtf1\ansi{\colortbl;\red255\green0\blue0;\red0\green255\blue0;}\cf1\highlight2 before reset transparent inside after}";
        let spans = combined_styles(body, Some(html), Some(rtf));
        let style_at = |word| {
            let offset = body.find(word).unwrap();
            spans
                .iter()
                .find(|span| span.range.contains(&offset))
                .map(|span| span.style)
                .unwrap_or_default()
        };
        for word in ["before", "after"] {
            assert_eq!(style_at(word).background, Some(0x00ff00));
        }
        assert_eq!(style_at("reset"), InlineStyle::default());
        assert_eq!(style_at("transparent").background, None);
        assert_eq!(style_at("inside").background, Some(0x0000ff));
    }

    #[test]
    fn html_hidden_descendants_do_not_participate_in_alignment() {
        let html = b"<body><span hidden>visible</span><b>visible</b> \
            <div style='DISPLAY: NoNe ! IMPORTANT; display: block'><span>extra</span></div>\
            <i style='display:none; display:inline'>second</i></body>";
        let body = "visible second";
        let spans = html_display_styles(html, body);
        assert_eq!(spans[0].range, 0..7);
        assert_eq!(spans[0].style.weight, Some(700));
        assert_eq!(spans[1].range, 8..14);
        assert_eq!(spans[1].style.italic, Some(true));
    }

    #[test]
    fn html_display_can_override_the_hidden_attribute_on_the_same_element() {
        let html = b"<body><div hidden style='display:block'><b>first</b></div>\
            <div hidden><b style='display:block'>hidden</b></div>\
            <span hidden style='display:inline !important;display:none'><i>second</i></span>\
            <span hidden style='display:block;display:revert'>hidden</span>\
            <noscript style='display:block'>hidden</noscript></body>";
        let body = "first second";
        let spans = html_display_styles(html, body);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].range, 0..5);
        assert_eq!(spans[0].style.weight, Some(700));
        assert_eq!(spans[1].range, 6..12);
        assert_eq!(spans[1].style.italic, Some(true));
    }

    #[test]
    fn html_visibility_can_be_restored_inside_hidden_ancestors() {
        let html = b"<body style='font-style:italic'>\
            <div style='visibility:hidden !important;visibility:visible'>hidden\
            <b style='visibility:visible'>one</b><i>hidden</i>\
            <span style='display:none'><u style='visibility:visible'>hidden</u></span>\
            <u style='visibility:visible !important;visibility:collapse'>two</u></div>\
            <del>three</del></body>";
        let body = "one two three";
        let spans = html_display_styles(html, body);
        assert_eq!(
            spans
                .iter()
                .map(|span| &body[span.range.clone()])
                .collect::<Vec<_>>(),
            ["one", "two", "three"]
        );
        assert!(spans.iter().all(|span| span.style.italic == Some(true)));
        assert_eq!(spans[0].style.weight, Some(700));
        assert!(spans[1].style.underline);
        assert!(spans[2].style.strike);
    }

    #[test]
    fn html_inline_style_uses_cascade_order_for_supported_properties() {
        let html = b"<code><b style='font-weight:200 !important; font-weight:900; \
            font-weight:500 ! /* priority */ IMPORTANT; font-weight:bad !important; \
            font-style:normal !important; font-style:italic; \
            text-decoration:underline line-through !important; text-decoration-line:none; \
            color:rgb(12, 34, 56) /* color */ !important; color:blue; \
            background-color:lime !important; background:red; \
            font-family:Arial !important; font-family:Consolas'>one</b> \
            <span style='font-family:Arial'>two</span> three</code>";
        let body = "one two three";
        let spans = html_display_styles(html, body);
        assert_eq!(spans.len(), 2);
        assert_eq!(&body[spans[0].range.clone()], "one");
        assert_eq!(
            spans[0].style,
            InlineStyle {
                weight: Some(500),
                italic: Some(false),
                underline: true,
                strike: true,
                background: Some(0x00ff00),
                ..Default::default()
            }
        );
        assert_eq!(&body[spans[1].range.clone()], " three");
        assert!(spans[1].style.monospace);
    }

    #[test]
    fn inline_highlights_preserve_character_formatting_and_code_uses_theme_fill() {
        let html = b"<body style='background:#fafafa'><b style='background-color:rgb(255,255,255)'>Bold</b> <code><i>call()</i></code><pre>  next()</pre><mark>Marked</mark></body>";
        let original = "Bold call()\r\n  next() Marked";
        let spans = html_display_styles(html, original);
        let at = |text: &str| style_at(&spans, original.find(text).unwrap());
        assert_eq!(at("Bold").background, Some(0xffffff));
        assert_eq!(at("Bold").weight, Some(700));
        assert_eq!(at(" call").background, None);
        assert!(at("call()").monospace);
        assert_eq!(at("call()").italic, Some(true));
        assert_eq!(at("call()").background, None);
        assert!(at("  next()").monospace);
        assert_eq!(at("  next()"), at("next()"));
        assert_eq!(at("next()").background, None);
        assert_eq!(at("Marked").background, Some(0xffff00));
    }

    #[test]
    fn html_tabs_only_separate_fills_at_cell_boundaries() {
        let body = "key\tvalue\r\nkey\tvalue\tother";
        let html = b"<pre>key&#9;<span style='background:yellow'>value</span></pre>\
            <table><tr><th>key&#9;<span style='background:lime'>value</span></th>\
            <td><span style='background:red'>other</span></td></tr></table>";
        let spans = html_display_styles(html, body);
        let first = style_at(&spans, 4);
        assert_eq!(first.background, Some(0xffff00));
        assert!(first.monospace);
        assert_eq!(
            style_at(&spans, body.rfind("value").unwrap()).background,
            Some(0x00ff00)
        );
        assert_eq!(
            style_at(&spans, body.find("other").unwrap()).background,
            None
        );

        let cells = b"<div style='display:table-cell'><ol><li>key</li></ol></div>\
            <div style='display:table-cell'><span style='background:red'>value</span></div>";
        assert!(html_display_styles(cells, "1.\tkey\tvalue").is_empty());
    }

    #[test]
    fn rtf_tabs_only_separate_fills_at_cell_boundaries() {
        let body = "key\tvalue";
        let ordinary = br"{\rtf1\ansi{\colortbl;\red255\green255\blue0;}key\tab {\cb1 value}}";
        let table =
            br"{\rtf1\ansi{\colortbl;\red255\green255\blue0;}key\cell {\cb1 value}\cell\row}";
        let spans = combined_styles(body, None, Some(ordinary));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 4..9);
        assert_eq!(spans[0].style.background, Some(0xffff00));
        assert!(combined_styles(body, None, Some(table)).is_empty());
    }

    #[test]
    fn table_cells_separate_fills_even_without_a_tab_in_plain_text() {
        let html = b"<table><tr><td>A</td><td><b style='background:red'>B</b></td></tr></table>";
        let rtf = br"{\rtf1\ansi{\colortbl;\red255\green0\blue0;}A\cell {\cb1\b B}\cell\row}";
        for (html, rtf) in [(Some(html.as_slice()), None), (None, Some(rtf.as_slice()))] {
            for body in ["A\tB", "A B", "AB", "A\u{a0}B"] {
                let spans = combined_styles(body, html, rtf);
                assert_eq!(spans.len(), 1);
                assert_eq!(&body[spans[0].range.clone()], "B");
                assert_eq!(spans[0].style.weight, Some(700));
                assert_eq!(spans[0].style.background, None, "{body:?}");
            }
        }
    }

    #[test]
    fn table_shading_and_block_fills_are_ignored_but_local_highlights_survive() {
        let html = b"<html style='background:blue'><body style='background:gray'>\
            <p style='background:red'>one</p><div style='background-color:#abc'><em>two</em></div>\
            <table><tr><td style='background-color:lime'>th<mark>ree</mark></td>\
            <td><span style='background:red'>four</span></td><td>f<span style='background:blue'>ive</span></td></tr></table>\
            </body></html>";
        let body = "one two three\tfour\tfive";
        let spans = html_display_styles(html, body);
        assert_eq!(
            spans
                .iter()
                .map(|span| (&body[span.range.clone()], span.style.background))
                .collect::<Vec<_>>(),
            [
                ("two", None),
                ("ree", Some(0xffff00)),
                ("ive", Some(0x0000ff))
            ]
        );
        assert_eq!(
            style_at(&spans, body.find("two").unwrap()).italic,
            Some(true)
        );
    }

    #[test]
    fn rtf_explicit_highlights_survive_whole_lines_and_nested_resets() {
        let rtf = br"{\rtf1\ansi{\colortbl;\red255\green255\blue0;}\highlight1 A\par {\cb1 B}\par C\par {\plain\chcbpat1 D}\par E\par \highlight0 F}";
        let body = "A\r\nB\r\nC\r\nD\r\nE\r\nF";
        let spans = combined_styles(body, None, Some(rtf));
        for (index, ch) in body.match_indices(['A', 'B', 'C', 'D', 'E', 'F']) {
            let expected = matches!(ch, "A" | "C" | "E").then_some(0xffff00);
            assert_eq!(style_at(&spans, index).background, expected, "{ch}");
        }
        let rtf = br"{\rtf1\ansi{\colortbl;\red255\green255\blue0;}before {\cb1 local} after}";
        let spans = combined_styles("before local after", None, Some(rtf));
        assert_eq!(spans[0].range, 7..12);
        assert_eq!(spans[0].style.background, Some(0xffff00));
    }

    #[test]
    fn rtf_monospace_runs_keep_explicit_white_highlight() {
        let rtf = br"{\rtf1\ansi{\fonttbl{\f0\fswiss Arial;}{\f1\fmodern Consolas;}}{\colortbl;\red255\green255\blue255;}plain {\f1\highlight1 code}}";
        let spans = combined_styles("plain code", None, Some(rtf));
        assert_eq!(spans[0].range, 6..10);
        assert!(spans[0].style.monospace);
        assert_eq!(spans[0].style.background, Some(0xffffff));
    }

    #[test]
    fn markdown_code_uses_original_offsets_without_styling_delimiters() {
        let original = "例子 `` let `x` ``\r\n\r\n~~~rs\r\n  call();\r\n~~~";
        let spans = markdown_code_styles(original);
        assert_eq!(
            spans
                .iter()
                .map(|span| &original[span.range.clone()])
                .collect::<Vec<_>>(),
            [" let `x` ", "  call();"],
        );
        assert!(spans.iter().all(|span| span.style.monospace == Some(true)));
        assert!(markdown_code_styles("Unmatched ` marker").is_empty());
    }

    #[test]
    fn multiline_markdown_inline_code_excludes_continuation_prefixes() {
        for (body, expected) in [
            (
                "> - `a > b\r\n>   c > d\r\n>    e`",
                &["a > b", "c > d", " e"][..],
            ),
            ("> ` one\n> two `", &[" one", "two "]),
            ("> `\r中 > 文`", &["中 > 文"]),
            ("- `one\n\ttwo`", &["one", "two"]),
            ("`a\r\n    > b`", &["a", "    > b"]),
        ] {
            let spans = markdown_code_styles(body);
            assert_eq!(
                spans
                    .iter()
                    .map(|span| &body[span.range.clone()])
                    .collect::<Vec<_>>(),
                expected,
                "{body:?}"
            );
            assert!(spans.iter().all(|span| span.style.monospace == Some(true)));
        }
    }

    #[test]
    fn markdown_fences_keep_code_indentation_and_exclude_container_markers() {
        let body = "> - ```rs\r>     中\r>   b\r>   ``` \r>\r> end";
        let spans = markdown_code_styles(body);
        assert_eq!(
            spans
                .iter()
                .map(|span| &body[span.range.clone()])
                .collect::<Vec<_>>(),
            ["  中", "b"]
        );
        let body = "  ```\r\n   hi\n\tthere\r    ```";
        let spans = markdown_code_styles(body);
        assert_eq!(
            spans
                .iter()
                .map(|span| &body[span.range.clone()])
                .collect::<Vec<_>>(),
            [" hi", "there", "  ```"]
        );
        let body = "```\n\tthere\n```";
        let spans = markdown_code_styles(body);
        assert_eq!(&body[spans[0].range.clone()], "\tthere");
    }
}

fn rtf_styles(bytes: &[u8], original: &str) -> Option<AlignedStyles> {
    align_rtf(bytes, TextAlignment::strict(original), Vec::new()).or_else(|| {
        let (with_markers, markers) = expose_rtf_list_markers(bytes)?;
        align_rtf(
            &with_markers,
            TextAlignment::with_list_markers(original),
            markers,
        )
    })
}

// The RTF parser exposes \highlight, \cb and \chcbpat as one background
// property. Track only its source, leaving run offsets and colors to the parser.
fn rtf_backgrounds(bytes: &[u8]) -> impl FnMut(usize, u32) -> Background + '_ {
    use rclip_rtf::{Token, Tokenizer};
    let mut tokens = Tokenizer::new(bytes);
    let mut groups = Vec::new();
    let mut highlighted = false;
    move |offset, rgb| {
        while tokens.pos() < offset {
            match tokens.next() {
                Some(Ok(Token::GroupStart)) => groups.push(highlighted),
                Some(Ok(Token::GroupEnd)) => highlighted = groups.pop().unwrap_or(false),
                Some(Ok(Token::ControlWord {
                    name: "highlight",
                    param,
                })) => {
                    highlighted = param.is_some_and(|index| index > 0);
                }
                Some(Ok(Token::ControlWord {
                    name: "cb" | "chcbpat" | "plain",
                    ..
                })) => {
                    highlighted = false;
                }
                Some(Ok(_)) => {}
                _ => break,
            }
        }
        if highlighted {
            Background::Highlight(rgb)
        } else {
            Background::inline(rgb)
        }
    }
}

fn align_rtf(
    bytes: &[u8],
    mut aligned: TextAlignment<'_>,
    markers: Vec<std::ops::Range<usize>>,
) -> Option<AlignedStyles> {
    use encoding_rs::DecoderResult;
    use rclip_rtf::{colors, fonts, header, FontFamily, Parser, RunText};
    let header = header(bytes).ok()?;
    let font_table = rtf_font_table(bytes).unwrap_or_default();
    let font_codepages = rtf_font_codepages(font_table);
    let monospace_fonts: Vec<_> = fonts(font_table, header.codepage)
        .filter(|font| {
            font.family == FontFamily::Modern || font.name.as_str().is_some_and(monospace_family)
        })
        .map(|font| font.id)
        .collect();
    let palette = colors(bytes).collect::<Vec<_>>();
    let color = |index: Option<u16>| {
        let c = palette.get(usize::from(index?)).copied().flatten()?;
        Some(packed_rgb(c.red, c.green, c.blue))
    };
    let mut background = rtf_backgrounds(bytes);
    let mut parser = Parser::new(bytes).ok()?;
    let mut runs = std::iter::from_fn(|| {
        Some(parser.next()?.map(|run| {
            let font = run.props.font.or(header.default_font);
            let codepage = font
                .and_then(|font| font_codepages.get(&font).copied())
                .unwrap_or_else(|| parser.codepage());
            (run, font, codepage)
        }))
    })
    .peekable();
    let mut markers = markers.into_iter().peekable();
    let mut label = String::new();
    let mut paragraph_start = true;
    let mut list_item = None;
    loop {
        let next_run = runs.next().transpose().ok()?;
        let offset = next_run
            .as_ref()
            .map_or(bytes.len(), |(run, _, _)| run.offset);
        while markers.next_if(|range| range.end <= offset).is_some() {
            let trimmed = label.trim();
            if paragraph_start && (ordered_marker(trimmed) || unordered_marker(trimmed)) {
                aligned.end_list_item(list_item);
                list_item = aligned.start_list_item(ListMarker::Exact(trimmed.to_owned()));
            }
            label.clear();
        }
        let Some((run, font, codepage)) = next_run else {
            break;
        };
        if markers
            .peek()
            .is_some_and(|range| range.contains(&run.offset))
        {
            match run.text {
                RunText::Text(text) => label.push_str(text),
                RunText::Char(ch) => label.push(ch),
                RunText::LineBreak | RunText::ParagraphBreak => label.push('\n'),
            }
            continue;
        }
        match run.text {
            RunText::ParagraphBreak => {
                paragraph_start = true;
                aligned.end_list_item(list_item.take());
            }
            RunText::Text(text) if !text.chars().all(char::is_whitespace) => {
                paragraph_start = false
            }
            RunText::Char(ch) if !ch.is_whitespace() => paragraph_start = false,
            _ => {}
        }
        let props = run.props;
        let style = RichStyle {
            link: None,
            weight: props.bold.then_some(700),
            italic: props.italic.then_some(true),
            underline: props.underline.then_some(true),
            strike: props.strike.then_some(true),
            monospace: font
                .is_some_and(|font| monospace_fonts.contains(&font))
                .then_some(true),
            background: color(props.background)
                .map_or(Background::Unspecified, |rgb| background(run.offset, rgb)),
        };

        if let Some((byte, end)) = rtf_run_byte(bytes, &run, false) {
            // An orphaned Unicode surrogate is emitted at the same offset
            // as the following run. Let the parser's replacement stand.
            if matches!(runs.peek(), Some(Ok((next, _, _))) if next.offset == run.offset) {
                aligned.push(std::iter::once(char::REPLACEMENT_CHARACTER), style)?;
                continue;
            }
            let Some(encoding) = rtf_supplemental_encoding(codepage) else {
                aligned.push(std::iter::once(codepage.decode_lossy(byte)), style)?;
                continue;
            };

            // The parser emits one run per legacy byte. Read a second source
            // byte only when the decoder buffered a lead byte.
            let mut decoder = encoding.new_decoder_without_bom_handling();
            let mut decoded = [0; 8];
            let (result, _, mut written) =
                decoder.decode_to_utf8_without_replacement(&[byte], &mut decoded, false);
            if result != DecoderResult::InputEmpty {
                return None;
            }
            let mut remaining_text = "";
            if written == 0 {
                let (next, _, next_page) = runs.next()?.ok()?;
                // Physical line breaks are ignored by the tokenizer. Any other
                // bytes between the runs can affect how the pair is interpreted.
                let gap = bytes.get(end..next.offset)?;
                if !gap.iter().all(|byte| matches!(byte, b'\r' | b'\n'))
                    || next.props != props
                    || next_page != codepage
                {
                    return None;
                }
                let trail = if let RunText::Text(text) = next.text {
                    // The tokenizer guarantees that plain text runs are ASCII.
                    let trail = *text.as_bytes().first()?;
                    remaining_text = &text[1..];
                    trail
                } else {
                    rtf_run_byte(bytes, &next, true)?.0
                };
                let (result, _, count) =
                    decoder.decode_to_utf8_without_replacement(&[trail], &mut decoded, true);
                if result != DecoderResult::InputEmpty {
                    return None;
                }
                written = count;
            }
            let text = std::str::from_utf8(&decoded[..written]).ok()?;
            aligned.push(text.chars().chain(remaining_text.chars()), style)?;
            continue;
        }
        match run.text {
            RunText::Text(text) => aligned.push(text.chars(), style)?,
            RunText::Char(ch) => {
                // The parser emits a tab for both \tab and table cell boundaries.
                if ch == '\t'
                    && matches!(
                        rclip_rtf::Tokenizer::new(bytes.get(run.offset..)?)
                            .next()?
                            .ok()?,
                        rclip_rtf::Token::ControlWord {
                            name: "cell" | "nestcell",
                            ..
                        }
                    )
                {
                    aligned.cell_boundary();
                }
                aligned.push(std::iter::once(ch), style)?;
            }
            RunText::LineBreak | RunText::ParagraphBreak => {}
        }
    }
    aligned.end_list_item(list_item);
    aligned.finish()
}

fn expose_rtf_list_markers(bytes: &[u8]) -> Option<(Vec<u8>, Vec<std::ops::Range<usize>>)> {
    use rclip_rtf::{ControlSymbol, Token, Tokenizer};

    let mut source = None;
    let mut markers = Vec::new();
    let mut tokens = Tokenizer::new(bytes);
    let mut depth = 0usize;
    let mut at_group_start = false;
    let mut ignorable = None;
    let mut marker = None;
    while let Some(token) = tokens.next() {
        let offset = tokens.token_offset();
        match token.ok()? {
            Token::GroupStart => {
                depth += 1;
                at_group_start = true;
                ignorable = None;
                continue;
            }
            Token::GroupEnd => {
                if let Some((_, start)) = marker.filter(|(group, _)| *group == depth) {
                    markers.push(start..offset);
                    marker = None;
                }
                depth = depth.checked_sub(1)?;
            }
            Token::ControlSymbol(ControlSymbol::Ignorable)
                if at_group_start && ignorable.is_none() =>
            {
                ignorable = Some(offset);
                continue;
            }
            Token::ControlWord {
                name: name @ ("listtext" | "pntext"),
                param: None,
            } if at_group_start && marker.is_none() && depth > 1 => {
                // Keep offsets stable and let the RTF parser decode the label.
                // The replacement control words and symbol emit no text.
                let source = source.get_or_insert_with(|| bytes.to_vec());
                source[offset + 1..offset + 1 + name.len()].fill(b'z');
                if let Some(star) = ignorable {
                    source[star + 1] = b'!';
                }
                marker = Some((depth, tokens.pos()));
            }
            _ => {}
        }
        at_group_start = false;
        ignorable = None;
    }
    Some((source?, markers))
}

fn rtf_font_table(bytes: &[u8]) -> Option<&[u8]> {
    use rclip_rtf::{Token, Tokenizer};
    let mut tokens = Tokenizer::new(bytes);
    let mut depth = 0usize;
    let mut opening = None;
    let mut table_start = None;
    while let Some(token) = tokens.next() {
        match token.ok()? {
            Token::GroupStart => {
                depth += 1;
                opening = Some(tokens.token_offset());
                continue;
            }
            Token::GroupEnd => {
                if depth == 2 {
                    if let Some(start) = table_start {
                        return bytes.get(start..tokens.pos());
                    }
                }
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    break;
                }
            }
            Token::ControlWord {
                name: "fonttbl",
                param: None,
            } if depth == 2 && table_start.is_none() => table_start = opening,
            _ => {}
        }
        opening = None;
    }
    None
}

fn rtf_font_codepages(table: &[u8]) -> std::collections::HashMap<u16, rclip_rtf::Codepage> {
    use rclip_rtf::{Codepage, Token, Tokenizer};

    struct FontEntry {
        id: u16,
        depth: usize,
        charset: Option<u16>,
        codepage: Option<u16>,
        name_started: bool,
    }

    let mut codepages = std::collections::HashMap::new();
    let mut finish_entry = |entry: FontEntry| {
        if let Some(page) = entry
            .codepage
            .or_else(|| rtf_charset_codepage(entry.charset?))
        {
            codepages.insert(entry.id, Codepage::from_ansicpg(page));
        }
    };
    let mut depth = 0usize;
    let mut opening = false;
    let mut entry: Option<FontEntry> = None;
    for token in Tokenizer::new(table).map_while(Result::ok) {
        match token {
            Token::GroupStart => {
                depth += 1;
                opening = true;
                continue;
            }
            Token::GroupEnd => {
                if entry.as_ref().is_some_and(|font| font.depth == depth) {
                    finish_entry(entry.take().unwrap());
                }
                depth = depth.saturating_sub(1);
            }
            Token::ControlWord {
                name: "f",
                param: Some(id),
            } if entry.is_none() && (depth == 1 || depth == 2 && opening) => {
                if let Ok(id) = u16::try_from(id) {
                    entry = Some(FontEntry {
                        id,
                        depth,
                        charset: None,
                        codepage: None,
                        name_started: false,
                    });
                }
            }
            _ => {
                if let Some(font) = entry.as_mut().filter(|font| font.depth == depth) {
                    match token {
                        Token::Text(text) if text.contains(';') => {
                            finish_entry(entry.take().unwrap())
                        }
                        Token::Text(text) if text.trim_ascii().is_empty() => continue,
                        Token::ControlWord { name, param } if !font.name_started => {
                            let value = param.and_then(|n| u16::try_from(n).ok());
                            match name {
                                "fcharset" => font.charset = value,
                                "cpg" => font.codepage = value.filter(|&page| page != 0),
                                "u" => font.name_started = true,
                                _ => {}
                            }
                        }
                        Token::Text(_) | Token::RawByte(_) | Token::ControlSymbol(_) => {
                            font.name_started = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        opening = false;
    }
    codepages
}

fn rtf_charset_codepage(charset: u16) -> Option<u16> {
    Some(match charset {
        0 => 1252,
        77 => 10000,
        128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        254 => 437,
        _ => return None,
    })
}

fn rtf_supplemental_encoding(
    codepage: rclip_rtf::Codepage,
) -> Option<&'static encoding_rs::Encoding> {
    use rclip_rtf::Codepage::Unsupported;
    match codepage {
        Unsupported(874) => Some(encoding_rs::WINDOWS_874),
        Unsupported(932) => Some(encoding_rs::SHIFT_JIS),
        Unsupported(936) => Some(encoding_rs::GBK),
        Unsupported(949) => Some(encoding_rs::EUC_KR),
        Unsupported(950) => Some(encoding_rs::BIG5),
        _ => None,
    }
}

fn rtf_run_byte(
    bytes: &[u8],
    run: &rclip_rtf::StyledRun<'_>,
    allow_literal: bool,
) -> Option<(u8, usize)> {
    use rclip_rtf::{ControlSymbol, RunText, Token, Tokenizer};
    if !matches!(run.text, RunText::Char(_)) {
        return None;
    }
    let mut tokens = Tokenizer::new(bytes.get(run.offset..)?);
    let byte = match tokens.next()?.ok()? {
        Token::RawByte(byte) | Token::ControlSymbol(ControlSymbol::HexByte(byte)) => byte,
        Token::ControlSymbol(ControlSymbol::Literal(ch)) if allow_literal => ch as u8,
        _ => return None,
    };
    (tokens.token_offset() == 0).then_some((byte, run.offset + tokens.pos()))
}

fn markdown_code_styles(body: &str) -> Vec<RichSpan> {
    use markdown::mdast::Node;
    if !body.contains(['`', '~']) {
        return Vec::new();
    }
    let Ok(tree) = markdown::to_mdast(body, &markdown::ParseOptions::default()) else {
        return Vec::new();
    };
    let mut pending = vec![&tree];
    let mut spans = Vec::new();
    let mut push_code = |range: std::ops::Range<usize>| {
        if !range.is_empty() {
            spans.push(RichSpan {
                range,
                style: RichStyle {
                    monospace: Some(true),
                    ..Default::default()
                },
            });
        }
    };
    while let Some(node) = pending.pop() {
        if let Some(children) = node.children() {
            pending.extend(children.iter().rev());
        }
        let Some(pos) = node.position() else { continue };
        let source = &body[pos.start.offset..pos.end.offset];
        match node {
            Node::InlineCode(code) => {
                let ticks = source.bytes().take_while(|&byte| byte == b'`').count();
                let mut offset = pos.start.offset + ticks;
                let raw = &body[offset..pos.end.offset - ticks];
                if !raw.contains(['\r', '\n']) {
                    push_code(offset..offset + raw.len());
                    continue;
                }

                // Parsed code lines omit container prefixes but preserve literal
                // text and line endings. mdast can trim one space from each end.
                let mut code_lines = markdown_lines(&code.value).map(|(line, _)| line);
                let mut padded = false;
                for (index, (line, width)) in markdown_lines(raw).enumerate() {
                    let code_line = code_lines.next().unwrap_or_default();
                    if index == 0 {
                        padded = line.strip_prefix(' ') == Some(code_line);
                    }
                    let content = if padded && width == line.len() {
                        line.strip_suffix(' ').unwrap_or(line)
                    } else {
                        line
                    };
                    if let Some(prefix) = content.strip_suffix(code_line) {
                        let prefix_width = if index == 0 { 0 } else { prefix.len() };
                        push_code(offset + prefix_width..offset + line.len());
                    }
                    offset += width;
                }
            }
            Node::Code(code) => {
                let mut source_lines = markdown_lines(source);
                let Some((opening, width)) = source_lines.next() else {
                    continue;
                };
                if !opening.starts_with("```") && !opening.starts_with("~~~") {
                    continue;
                }
                let mut offset = pos.start.offset + width;
                // The parsed value omits the fences and container prefixes. Its
                // lines still end in the corresponding source text.
                for ((line, width), (code_line, _)) in source_lines.zip(markdown_lines(&code.value))
                {
                    if let Some(prefix) = line.strip_suffix(code_line) {
                        push_code(offset + prefix.len()..offset + line.len());
                    }
                    offset += width;
                }
            }
            _ => {}
        }
    }
    spans
}

fn markdown_lines(mut source: &str) -> impl Iterator<Item = (&str, usize)> {
    std::iter::from_fn(move || {
        if source.is_empty() {
            return None;
        }
        let end = source.find(['\r', '\n']).unwrap_or(source.len());
        let line = &source[..end];
        let width = end
            + if source[end..].starts_with("\r\n") {
                2
            } else {
                usize::from(end < source.len())
            };
        source = &source[width..];
        Some((line, width))
    })
}

enum ListMarker {
    Ordered,
    Unordered,
    Exact(String),
}

impl ListMarker {
    fn matches(&self, label: &str) -> bool {
        match self {
            Self::Ordered => ordered_marker(label),
            Self::Unordered => unordered_marker(label),
            Self::Exact(expected) => expected == label,
        }
    }
}

fn ordered_marker(label: &str) -> bool {
    let Some(number) = label.strip_suffix(['.', ')']) else {
        return false;
    };
    let number = number.strip_prefix('(').unwrap_or(number);
    !number.is_empty()
        && (number.bytes().all(|byte| byte.is_ascii_digit())
            || number.len() == 1 && number.as_bytes()[0].is_ascii_alphabetic()
            || number.len() <= 15 && number.bytes().all(|byte| b"ivxlcdmIVXLCDM".contains(&byte)))
}

fn unordered_marker(label: &str) -> bool {
    matches!(
        label,
        "•" | "◦" | "▪" | "▫" | "●" | "○" | "■" | "‣" | "·" | "-" | "*"
    )
}

fn preceding_list_marker(prefix: &str, separator_optional: bool) -> Option<(usize, &str)> {
    let horizontal_space = |ch: char| ch.is_whitespace() && !matches!(ch, '\r' | '\n');
    let marker_end = prefix.trim_end_matches(horizontal_space).len();
    if !separator_optional && marker_end == prefix.len() {
        return None;
    }
    let before_separator = &prefix[..marker_end];
    let label = before_separator.rsplit(char::is_whitespace).next()?;
    let label_start = marker_end - label.len();
    let indent = prefix[..label_start].trim_end_matches(horizontal_space);
    (indent.is_empty() || indent.ends_with(['\r', '\n'])).then_some((indent.len(), label))
}

enum TextAlignment<'a> {
    Strict(Alignment<'a>),
    WithListMarkers {
        original: &'a str,
        text: String,
        parts: Vec<AlignmentPart>,
        active_item: Option<usize>,
    },
}

enum AlignmentPart {
    Text(std::ops::Range<usize>, RichStyle),
    Marker { marker: ListMarker, empty: bool },
    CellBoundary,
}

impl<'a> TextAlignment<'a> {
    fn strict(original: &'a str) -> Self {
        Self::Strict(Alignment::new(original))
    }

    fn with_list_markers(original: &'a str) -> Self {
        Self::WithListMarkers {
            original,
            text: String::new(),
            parts: Vec::new(),
            active_item: None,
        }
    }

    fn allows_list_markers(&self) -> bool {
        matches!(self, Self::WithListMarkers { .. })
    }

    fn cell_boundary(&mut self) {
        match self {
            Self::Strict(aligned) => aligned.cell_boundary(),
            Self::WithListMarkers { parts, .. } => parts.push(AlignmentPart::CellBoundary),
        }
    }

    fn push(&mut self, chars: impl Iterator<Item = char>, style: RichStyle) -> Option<()> {
        match self {
            Self::Strict(aligned) => aligned.push(chars, style),
            Self::WithListMarkers {
                text,
                parts,
                active_item,
                ..
            } => {
                let start = text.len();
                text.extend(chars);
                if start < text.len() {
                    if let Some(index) = active_item {
                        if text[start..].chars().any(|ch| !ch.is_whitespace()) {
                            if let AlignmentPart::Marker { empty, .. } = &mut parts[*index] {
                                *empty = false;
                            }
                            *active_item = None;
                        }
                    }
                    parts.push(AlignmentPart::Text(start..text.len(), style));
                }
                Some(())
            }
        }
    }

    fn start_list_item(&mut self, marker: ListMarker) -> Option<usize> {
        let Self::WithListMarkers {
            parts, active_item, ..
        } = self
        else {
            return None;
        };
        let index = parts.len();
        // A nested item starts a new marker line even if its parent owns no
        // visible text before that line.
        *active_item = Some(index);
        parts.push(AlignmentPart::Marker {
            marker,
            empty: true,
        });
        Some(index)
    }

    fn end_list_item(&mut self, index: Option<usize>) {
        if let Self::WithListMarkers { active_item, .. } = self {
            if *active_item == index {
                *active_item = None;
            }
        }
    }

    fn finish(self) -> Option<AlignedStyles> {
        match self {
            Self::Strict(aligned) => aligned.finish(),
            Self::WithListMarkers {
                original,
                text,
                parts,
                ..
            } => align_with_list_markers(original, &text, &parts, false)
                .or_else(|| align_with_list_markers(original, &text, &parts, true)),
        }
    }
}

fn align_with_list_markers(
    original: &str,
    text: &str,
    parts: &[AlignmentPart],
    allow_empty_marker_lines: bool,
) -> Option<AlignedStyles> {
    // Match from the end so literal content at the beginning of an item is
    // matched before checking for an extra label immediately before it.
    let mut original_rev = original.chars();
    let mut markers = Vec::new();
    let mut cached_label = None;
    for (index, part) in parts.iter().enumerate().rev() {
        match part {
            AlignmentPart::CellBoundary => {}
            AlignmentPart::Text(range, _) => {
                for ch in text[range.clone()]
                    .chars()
                    .rev()
                    .filter(|ch| !ch.is_whitespace())
                {
                    if original_rev.rfind(|ch| !ch.is_whitespace()) != Some(ch) {
                        return None;
                    }
                }
            }
            AlignmentPart::Marker { marker, empty } => {
                let prefix = original_rev.as_str();
                let empty_item = allow_empty_marker_lines && *empty;
                let key = (prefix.len(), empty_item);
                let (_, candidate) = cached_label
                    .filter(|(cached_key, _)| *cached_key == key)
                    .unwrap_or_else(|| {
                        // An empty item can leave its label and separator on a line of its own.
                        let marker_prefix = if empty_item {
                            let content_end = prefix.trim_end().len();
                            prefix[content_end..]
                                .find(['\r', '\n'])
                                .map_or(prefix, |line_end| &prefix[..content_end + line_end])
                        } else {
                            prefix
                        };
                        let candidate = preceding_list_marker(marker_prefix, empty_item)
                            .map(|(start, label)| (start, marker_prefix.len(), label));
                        (key, candidate)
                    });
                cached_label = Some((key, candidate));
                if let Some((start, end, _)) =
                    candidate.filter(|(_, _, label)| marker.matches(label))
                {
                    markers.push((index, end));
                    original_rev = prefix[..start].chars();
                }
            }
        }
    }
    if markers.is_empty() || original_rev.any(|ch| !ch.is_whitespace()) {
        return None;
    }

    let mut aligned = Alignment::new(original);
    for (index, part) in parts.iter().enumerate() {
        match part {
            AlignmentPart::CellBoundary => aligned.cell_boundary(),
            AlignmentPart::Text(range, style) => {
                aligned.push(text[range.clone()].chars(), *style)?
            }
            AlignmentPart::Marker { .. } if markers.last().is_some_and(|&(at, _)| at == index) => {
                let (_, end) = markers.pop()?;
                while aligned.original.offset() < end {
                    aligned.original.next()?;
                }
                // Only labels actually skipped during alignment are outside the item text.
                aligned.fill_boundaries.push(end);
                aligned.previous = RichStyle::default();
                aligned.whitespace_background = None;
            }
            AlignmentPart::Marker { .. } => {}
        }
    }
    aligned.finish()
}

struct Alignment<'a> {
    original: std::str::CharIndices<'a>,
    spans: Vec<RichSpan>,
    fill_boundaries: Vec<usize>,
    previous: RichStyle,
    // The rich source can split a run of whitespace across several text nodes.
    whitespace_background: Option<Background>,
}

impl<'a> Alignment<'a> {
    fn new(original: &'a str) -> Self {
        Self {
            original: original.char_indices(),
            spans: Vec::new(),
            fill_boundaries: Vec::new(),
            previous: RichStyle::default(),
            whitespace_background: None,
        }
    }

    fn cell_boundary(&mut self) {
        // Empty cells can share one whitespace gap in the original.
        let start = self.original.offset();
        if self.fill_boundaries.last().is_some_and(|&end| end >= start) {
            return;
        }
        // Keep a separator with the preceding cell, even if it isn't a tab.
        let end = self
            .original
            .clone()
            .take_while(|(_, ch)| ch.is_whitespace() && !matches!(ch, '\r' | '\n'))
            .last()
            .map_or(start, |(at, ch)| at + ch.len_utf8());
        self.fill_boundaries.push(end);
    }

    // HTML and RTF can encode the same whitespace differently. Map the visible
    // characters and keep the original UTF-8 offsets, including its line breaks.
    fn push(&mut self, chars: impl Iterator<Item = char>, style: RichStyle) -> Option<()> {
        let mut chars = chars.peekable();
        let mut indented =
            style.monospace == Some(true) && chars.peek().is_some_and(|ch| ch.is_whitespace());
        for ch in chars {
            if ch.is_whitespace() {
                self.whitespace_background = Some(match self.whitespace_background {
                    Some(previous) if previous != style.background => Background::Unspecified,
                    _ => style.background,
                });
                continue;
            }
            let gap_start = self.original.offset();
            let (start, expected) = self.original.find(|(_, c)| !c.is_whitespace())?;
            if ch != expected {
                return None;
            }
            let whitespace_background = self.whitespace_background.take();
            if gap_start < start {
                let mut gap = if indented || self.previous == style {
                    style
                } else {
                    RichStyle::default()
                };
                // A change in emphasis inside an anchor must not split the link.
                gap.link = style.link.filter(|_| style.link == self.previous.link);
                // An original-only separator can keep a background shared on both sides.
                gap.background = whitespace_background.unwrap_or_else(|| {
                    if self.previous.background == style.background {
                        style.background
                    } else {
                        Background::Unspecified
                    }
                });
                push_span(&mut self.spans, gap_start..start, gap);
            }
            push_span(&mut self.spans, start..self.original.offset(), style);
            indented = false;
            self.previous = style;
        }
        Some(())
    }

    fn finish(mut self) -> Option<AlignedStyles> {
        let start = self.original.offset();
        if self.original.any(|(_, ch)| !ch.is_whitespace()) {
            return None;
        }
        if let Some(background) = self.whitespace_background {
            push_span(
                &mut self.spans,
                start..self.original.offset(),
                RichStyle {
                    background,
                    ..Default::default()
                },
            );
        }
        Some(AlignedStyles {
            spans: self.spans,
            fill_boundaries: self.fill_boundaries,
        })
    }
}
