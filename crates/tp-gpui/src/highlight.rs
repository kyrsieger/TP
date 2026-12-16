use crate::code_background::{self, CodeBackground, Padding, PaddingMap};
use crate::theme::Palette;
use gpui::{
    canvas, div, prelude::*, px, size, AvailableSpace, HighlightStyle, SharedString, StyledText,
    TextRun, TextStyle, Window,
};
use std::{ops::Range, rc::Rc};
use tp_core::records::{InlineStyle, StyledSpan};
use tp_core::search_excerpt::{fit_range_around_hit, format_range, largest_fitting};
use unicode_segmentation::UnicodeSegmentation;

pub fn record_line(
    body: &str,
    rich: &[StyledSpan],
    query: &str,
    remove_trailing: bool,
    palette: Palette,
    surface: TextSurface,
    font_size: f32,
    line_height: f32,
) -> gpui::AnyElement {
    let body = tp_core::browse::text_for_use(body, remove_trailing);
    let matches = tp_core::search_highlight::ranges(body, query);
    if matches.is_empty() {
        let (summary, source) = record_summary(body, rich);
        let source_len = source.len();
        let spans = merge_styles(source, rich, &[], surface);
        return summary_line(summary, source_len, spans, font_size, line_height);
    }

    let (single_line, rich, matches) = single_line_excerpt(body, rich, matches);
    let marks: Vec<_> = matches
        .into_iter()
        .map(|range| (range, highlight_style(palette)))
        .collect();
    if marks.is_empty() {
        let len = single_line.len();
        return summary_line(single_line, len, vec![], font_size, line_height);
    }
    fitted_text(font_size, line_height, move |width, window| {
        if width <= 0. {
            return StyledText::new("").into_any_element();
        }
        let style = window.text_style();
        let candidate = |range: Range<usize>, ellipses| {
            let offset = if ellipses && range.start > 0 {
                '…'.len_utf8()
            } else {
                0
            };
            let content = if ellipses {
                format_range(&single_line, range.clone())
            } else {
                single_line[range.clone()].to_owned()
            };
            let highlights = merge_styles(range, &rich, &marks, surface);
            (
                content,
                highlights
                    .into_iter()
                    .map(move |(range, style)| (range.start + offset..range.end + offset, style)),
            )
        };
        let boundaries = line_boundaries(&single_line);
        let fitted = fit_range_around_hit(&boundaries, &marks[0].0, width, |range, ellipses| {
            let (content, styles) = candidate(range, ellipses);
            measure_line(content, styles, &style, font_size, window)
        });
        let (content, highlights) = candidate(fitted, true);
        RichText::new(content, highlights).into_any_element()
    })
    .into_any_element()
}

fn summary_line(
    summary: String,
    source_len: usize,
    spans: StyledRanges,
    font_size: f32,
    line_height: f32,
) -> gpui::AnyElement {
    fitted_text(font_size, line_height, move |width, window| {
        let base = window.text_style();
        let (text, end) = fit_summary(&summary, source_len, width, |content, end| {
            measure_line(
                content,
                cropped_styles(&spans, end),
                &base,
                font_size,
                window,
            )
        });
        RichText::new(text, cropped_styles(&spans, end)).into_any_element()
    })
    .into_any_element()
}

fn fit_summary(
    summary: &str,
    source_len: usize,
    width: f32,
    measure: impl Fn(String, usize) -> f32,
) -> (String, usize) {
    // Only walk the visible prefix of very long clipboard entries.
    let mut boundaries = vec![0];
    let mut ends = summary[..source_len]
        .grapheme_indices(true)
        .map(|(i, g)| i + g.len());
    let fits = largest_fitting(source_len, |n| {
        while boundaries.len() <= n {
            let Some(end) = ends.next() else { return false };
            boundaries.push(end);
        }
        let end = boundaries[n];
        measure(summary[..end].to_owned(), end) <= width
    });
    if boundaries[fits] == source_len
        && (source_len == summary.len() || measure(summary.to_owned(), source_len) <= width)
    {
        return (summary.to_owned(), source_len);
    }
    if measure("…".into(), 0) > width {
        return (String::new(), 0);
    }
    let end = boundaries[largest_fitting(fits, |n| {
        let end = boundaries[n];
        measure(format!("{}…", &summary[..end]), end) <= width
    })];
    (format!("{}…", &summary[..end]), end)
}

fn record_summary(body: &str, rich: &[StyledSpan]) -> (String, Range<usize>) {
    let start = fenced_summary_start(body, rich).unwrap_or(0);
    let source = &body[start..];
    let line_len = source.split(['\r', '\n']).next().unwrap_or_default().len();
    (
        tp_core::browse::first_line_text(source),
        start..start + line_len,
    )
}

fn fenced_summary_start(body: &str, rich: &[StyledSpan]) -> Option<usize> {
    if rich.is_empty() {
        return None;
    }
    let mut offset = 0;
    let mut lines = body
        .split_inclusive(['\r', '\n'])
        .map(|line| {
            let start = offset;
            offset += line.len();
            (start, line.trim_end_matches(['\r', '\n']))
        })
        .filter(|(_, line)| !line.trim().is_empty());
    let (_, opening) = lines.next()?;
    let (marker, count, info) = fence(opening)?;
    if marker == b'`' && info.contains('`') {
        return None;
    }
    let (start, code) = lines.next()?;
    if fence(code).is_some_and(|(end_marker, end_count, tail)| {
        end_marker == marker && end_count >= count && tail.trim_matches([' ', '\t']).is_empty()
    }) {
        return None;
    }
    let first_code = start + code.len() - code.trim_start().len();
    rich.get(rich.partition_point(|span| span.range.end <= first_code))
        .filter(|span| span.style.monospace && span.range.contains(&first_code))
        .map(|_| start)
}

fn fence(line: &str) -> Option<(u8, usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = *trimmed.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let count = trimmed.bytes().take_while(|&byte| byte == marker).count();
    (count >= 3).then(|| (marker, count, &trimmed[count..]))
}

fn single_line_excerpt(
    body: &str,
    rich: &[StyledSpan],
    mut matches: Vec<Range<usize>>,
) -> (String, Vec<StyledSpan>, Vec<Range<usize>>) {
    // Only CRLF changes byte length. All other replacements are a single ASCII byte.
    let mut text = String::with_capacity(body.len());
    let mut removed = Vec::new();
    let mut start = 0;
    for (index, control) in body.match_indices(['\r', '\n', '\t']) {
        if index < start {
            continue;
        }
        text.push_str(&body[start..index]);
        text.push(' ');
        start = index + 1;
        if control == "\r" && body.as_bytes().get(start) == Some(&b'\n') {
            removed.push(index);
            start += 1;
        }
    }
    text.push_str(&body[start..]);
    let offset = |index: usize| index - removed.partition_point(|&removed| removed < index);
    let range = |range: Range<usize>| {
        offset(range.start.min(body.len()))..offset(range.end.min(body.len()))
    };
    let rich = rich
        .iter()
        .map(|span| StyledSpan {
            range: range(span.range.clone()),
            style: span.style,
        })
        .filter(|span| !span.range.is_empty())
        .collect();
    for hit in &mut matches {
        *hit = range(hit.clone());
    }
    matches.retain(|hit| !hit.is_empty());
    (text, rich, matches)
}

fn line_boundaries(text: &str) -> Vec<usize> {
    text.grapheme_indices(true)
        .map(|(index, _)| index)
        .chain([text.len()])
        .collect()
}

fn cropped_styles(spans: &StyledRanges, end: usize) -> StyledRanges {
    spans
        .iter()
        .take_while(|(range, _)| range.start < end)
        .map(|(range, style)| (range.start..range.end.min(end), *style))
        .collect()
}

fn measure_line(
    content: String,
    spans: impl IntoIterator<Item = (Range<usize>, SpanStyle)>,
    style: &TextStyle,
    font_size: f32,
    window: &Window,
) -> f32 {
    let (content, _, _, spans, _) = padded_text(content, spans, Padding::Inline);
    let runs = styled_runs(content.len(), style, spans);
    window
        .text_system()
        .shape_text(content.into(), px(font_size), &runs, None, None)
        .ok()
        .and_then(|lines| lines.first().map(|line| f32::from(line.width())))
        .unwrap_or(f32::INFINITY)
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct SpanStyle {
    link: Option<(usize, gpui::Hsla)>,
    highlight: HighlightStyle,
    monospace: bool,
    code_background: Option<gpui::Hsla>,
}

type StyledRanges = Vec<(Range<usize>, SpanStyle)>;

pub(crate) struct InlineLinkIcon {
    pub index: usize,
    pub color: Option<gpui::Hsla>,
}

fn padded_text(
    text: String,
    spans: impl IntoIterator<Item = (Range<usize>, SpanStyle)>,
    mode: Padding,
) -> (
    String,
    PaddingMap,
    Vec<CodeBackground>,
    StyledRanges,
    Vec<InlineLinkIcon>,
) {
    let spans = spans.into_iter().collect::<Vec<_>>();
    let (text, spans, mut icons) = decorate_links(text, spans);
    let (text, mut padding, backgrounds) = code_background::pad(
        text,
        spans
            .iter()
            .filter_map(|(range, style)| Some((range.clone(), style.code_background?))),
        mode,
    );
    let spans = spans
        .into_iter()
        .flat_map(|(range, style)| {
            padding
                .content_ranges(range)
                .into_iter()
                .map(move |range| (range, style))
        })
        .collect();
    for icon in &mut icons {
        icon.index = padding
            .display_range(icon.index..icon.index + ICON_SPACE.len())
            .start;
    }
    padding.include_icons(icons.iter().map(|icon| icon.index).collect());
    (text, padding, backgrounds, spans, icons)
}

// Reserve one em in the shaped text for the SVG painted alongside it.
const ICON_SPACE: &str = "\u{2003}";

// Reserve one icon slot per anchor, even when formatting or a search match splits its runs.
fn decorate_links(
    text: String,
    spans: StyledRanges,
) -> (String, StyledRanges, Vec<InlineLinkIcon>) {
    if !spans.iter().any(|(_, style)| style.link.is_some()) {
        return (text, spans, Vec::new());
    }
    let mut display = String::with_capacity(text.len());
    let mut styled = Vec::with_capacity(spans.len());
    let mut icons = Vec::new();
    let mut offset = 0;
    for (i, (range, style)) in spans.iter().enumerate() {
        let shift = icons.len() * ICON_SPACE.len();
        styled.push((range.start + shift..range.end + shift, *style));
        if style.link.is_none()
            || spans
                .get(i + 1)
                .is_some_and(|(next, s)| next.start == range.end && s.link == style.link)
        {
            continue;
        }
        display.push_str(&text[offset..range.end]);
        offset = range.end;
        icons.push(InlineLinkIcon {
            index: display.len(),
            color: style.link.map(|(_, color)| color),
        });
        display.push_str(ICON_SPACE);
    }
    display.push_str(&text[offset..]);
    (display, styled, icons)
}

/// Resolves font runs during layout, when the parent text style is available.
pub struct RichText {
    text: Option<StyledText>,
    len: usize,
    spans: Vec<(Range<usize>, SpanStyle)>,
    padding: Rc<PaddingMap>,
    backgrounds: Vec<CodeBackground>,
    link_icons: Vec<InlineLinkIcon>,
    paint_text: Option<SharedString>,
    paint_runs: Vec<TextRun>,
    mode: Padding,
}

impl RichText {
    pub fn new(text: String, spans: impl IntoIterator<Item = (Range<usize>, SpanStyle)>) -> Self {
        Self::with_padding(text, spans, Padding::Inline)
    }

    pub fn wrapped(
        text: String,
        spans: impl IntoIterator<Item = (Range<usize>, SpanStyle)>,
    ) -> Self {
        Self::with_padding(text, spans, Padding::Wrapped)
    }

    fn with_padding(
        text: String,
        spans: impl IntoIterator<Item = (Range<usize>, SpanStyle)>,
        mode: Padding,
    ) -> Self {
        let (text, padding, backgrounds, spans, link_icons) = padded_text(text, spans, mode);
        let text = SharedString::from(text);
        Self {
            len: text.len(),
            paint_text: (!backgrounds.is_empty() || (!spans.is_empty() && !text.is_ascii()))
                .then(|| text.clone()),
            paint_runs: Vec::new(),
            text: Some(StyledText::new(text)),
            spans,
            padding: Rc::new(padding),
            backgrounds,
            link_icons,
            mode,
        }
    }

    pub fn padding(&self) -> Rc<PaddingMap> {
        self.padding.clone()
    }

    pub fn layout(&self) -> gpui::TextLayout {
        self.text.as_ref().unwrap().layout().clone()
    }
}

impl gpui::IntoElement for RichText {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for RichText {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        let mut text = self.text.take().unwrap();
        let spans = std::mem::take(&mut self.spans);
        if !spans.is_empty() {
            let runs = styled_runs(self.len, &window.text_style(), spans);
            if self.backgrounds.is_empty() && self.link_icons.is_empty() && runs.len() <= 1 {
                self.paint_text = None;
            }
            if self.paint_text.is_some() {
                self.paint_runs = runs.clone();
            }
            text = text.with_runs(runs);
        }
        let layout = text.request_layout(id, inspector, window, cx);
        self.text = Some(text);
        layout
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<gpui::Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.text
            .as_mut()
            .unwrap()
            .prepaint(id, inspector, bounds, state, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<gpui::Pixels>,
        layout: &mut (),
        prepaint: &mut (),
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let painted = self.paint_text.as_ref().is_some_and(|text| {
            crate::rich_text_paint::paint(
                &self.backgrounds,
                &self.link_icons,
                text.clone(),
                &self.paint_runs,
                &self.layout(),
                self.mode,
                window,
                cx,
            )
        });
        if !painted {
            self.text
                .as_mut()
                .unwrap()
                .paint(id, inspector, bounds, layout, prepaint, window, cx);
        }
    }
}

pub fn styled_runs(
    len: usize,
    base: &TextStyle,
    spans: impl IntoIterator<Item = (Range<usize>, SpanStyle)>,
) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut offset = 0;
    for (range, span) in spans {
        if range.start > offset {
            runs.push(base.to_run(range.start - offset));
        }
        let mut style = base.clone().highlight(span.highlight);
        if span.monospace {
            style.font_family = if cfg!(target_os = "macos") {
                "Menlo"
            } else {
                "Consolas"
            }
            .into();
        }
        runs.push(style.to_run(range.len()));
        offset = range.end;
    }
    if offset < len {
        runs.push(base.to_run(len - offset));
    }
    runs
}

#[derive(Clone, Copy)]
pub struct TextSurface {
    link: gpui::Rgba,
    background: gpui::Rgba,
    preserve_source_colors: bool,
    inherited_ink: gpui::Rgba,
    primary_ink: gpui::Rgba,
}

impl TextSurface {
    pub fn row(palette: Palette, selected: bool, inherited_ink: gpui::Rgba) -> Self {
        Self {
            link: palette.link,
            background: if selected { palette.soft } else { palette.bg },
            preserve_source_colors: false,
            inherited_ink,
            primary_ink: if selected {
                palette.selected
            } else {
                palette.text
            },
        }
    }

    pub fn preview(palette: Palette) -> Self {
        Self {
            link: palette.link,
            background: palette.control,
            preserve_source_colors: true,
            inherited_ink: palette.text,
            primary_ink: palette.text,
        }
    }
}

pub fn merge_styles(
    source: Range<usize>,
    rich: &[StyledSpan],
    marks: &[(Range<usize>, HighlightStyle)],
    surface: TextSurface,
) -> Vec<(Range<usize>, SpanStyle)> {
    let rich = &rich[rich.partition_point(|r| r.range.end <= source.start)..];
    let marks = &marks[marks.partition_point(|(r, _)| r.end <= source.start)..];
    let mut boundaries = vec![source.start, source.end];
    let in_source = |range: &&Range<usize>| range.start < source.end;
    for range in rich
        .iter()
        .map(|span| &span.range)
        .take_while(in_source)
        .chain(marks.iter().map(|(range, _)| range).take_while(in_source))
    {
        boundaries.extend([range.start.max(source.start), range.end.min(source.end)]);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    boundaries
        .windows(2)
        .filter_map(|pair| {
            let start = pair[0];
            let inline = rich
                .get(rich.partition_point(|r| r.range.end <= start))
                .filter(|r| r.range.contains(&start))
                .map_or_else(InlineStyle::default, |r| r.style);
            let overlay = marks
                .get(marks.partition_point(|(r, _)| r.end <= start))
                .filter(|(r, _)| r.contains(&start))
                .map(|(_, mark)| *mark);
            let mut base = inline_style(inline, surface);
            let code_background = inline
                .monospace
                .then(|| base.background_color.take())
                .flatten();
            let style = SpanStyle {
                link: inline.link.map(|id| (id, surface.link.into())),
                highlight: overlay.map_or(base, |mark| base.highlight(mark)),
                monospace: inline.monospace,
                code_background,
            };
            (style != SpanStyle::default())
                .then_some((start - source.start..pair[1] - source.start, style))
        })
        .collect()
}

fn inline_style(style: InlineStyle, surface: TextSurface) -> HighlightStyle {
    let source_color = |color: Option<u32>| {
        color
            .filter(|_| surface.preserve_source_colors)
            .map(gpui::rgb)
    };
    let background = source_color(style.background).or_else(|| {
        style.monospace.then(|| {
            surface.background.blend(gpui::Rgba {
                a: 0.14,
                ..surface.primary_ink
            })
        })
    });
    let foreground = style
        .link
        .map(|_| {
            background
                .and_then(|bg| contrast_fallback(surface.link, surface.primary_ink, bg))
                .unwrap_or(surface.link)
        })
        .or_else(|| source_color(style.color))
        .or_else(|| {
            background
                .and_then(|bg| contrast_fallback(surface.inherited_ink, surface.primary_ink, bg))
        });
    HighlightStyle {
        color: foreground.map(Into::into),
        background_color: background.map(Into::into),
        font_weight: style
            .weight
            .map(|weight| gpui::FontWeight(f32::from(weight))),
        font_style: style.italic.map(|italic| {
            if italic {
                gpui::FontStyle::Italic
            } else {
                gpui::FontStyle::Normal
            }
        }),
        underline: style.underline.then_some(gpui::UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        strikethrough: style.strike.then_some(gpui::StrikethroughStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Keep the inherited ink when readable, then try the primary theme ink.
fn contrast_fallback(
    inherited: gpui::Rgba,
    primary: gpui::Rgba,
    background: gpui::Rgba,
) -> Option<gpui::Rgba> {
    let bg = crate::theme::relative_luminance(background) + 0.05;
    let readable = |ink| {
        let ink = crate::theme::relative_luminance(ink) + 0.05;
        ink.max(bg) / ink.min(bg) >= 4.5
    };
    if readable(inherited) {
        return None;
    }
    if inherited != primary && readable(primary) {
        return Some(primary);
    }
    let black_contrast = bg / 0.05;
    let white_contrast = 1.05 / bg;
    Some(gpui::rgb(if black_contrast >= white_contrast {
        0
    } else {
        0xffffff
    }))
}

pub fn path(
    files: &[tp_core::records::FileItem],
    query: &str,
    palette: Palette,
    font_size: f32,
    line_height: f32,
) -> impl gpui::IntoElement {
    let (body, mut matches) = tp_core::browse::file_list_text(files, query);
    let body = single_line_path(body, &mut matches);
    // A backslash can be part of a POSIX filename. Two leading slashes
    // can introduce a Windows UNC path.
    let separators: &[char] = if files
        .last()
        .is_some_and(|file| file.original.starts_with('/') && !file.original.starts_with("//"))
    {
        &['/']
    } else {
        &['/', '\\']
    };
    let tail_start = body
        .trim_end_matches(separators)
        .rfind(separators)
        .map_or(0, |index| index + 1);
    fitted_text(font_size, line_height, move |width, window| {
        if width <= 0. {
            return StyledText::new(String::new()).into_any_element();
        }
        let mut boundaries: Vec<_> = body
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .collect();
        boundaries.push(body.len());
        let style = window.text_style();
        let highlighted = style.clone().highlight(highlight_style(palette));
        let runs = |candidate: &FittedPath| candidate.runs(&matches, &style, &highlighted);
        let measure = |candidate: &FittedPath| {
            // Highlight boundaries can change shaping, including ligatures.
            // Use the same runs and no-wrap shaping as the displayed StyledText.
            window
                .text_system()
                .shape_text(
                    candidate.text.clone(),
                    px(font_size),
                    &runs(candidate),
                    None,
                    None,
                )
                .ok()
                .and_then(|lines| lines.first().map(|line| f32::from(line.width())))
                .unwrap_or(f32::INFINITY)
        };
        let ordinary = fit_path(&body, &boundaries, tail_start, width, &measure);
        let fitted = if matches.is_empty() || ordinary.contains_hit(&matches) {
            ordinary
        } else {
            let fit_hit = |hit, allow_clipped| {
                fit_path_hit(&body, &boundaries, hit, allow_clipped, width, &measure)
            };
            matches
                .iter()
                .find_map(|hit| fit_hit(hit, false))
                .or_else(|| {
                    if ordinary.intersects_hits(&matches) {
                        None
                    } else {
                        matches.iter().find_map(|hit| fit_hit(hit, true))
                    }
                })
                .unwrap_or(ordinary)
        };
        let runs = runs(&fitted);
        StyledText::new(fitted.text)
            .with_runs(runs)
            .into_any_element()
    })
}

fn single_line_path(body: String, matches: &mut [Range<usize>]) -> String {
    let controls = ['\r', '\n', '\t'];
    if !body.contains(controls) {
        return body;
    }
    let mut controls = body.match_indices(controls).peekable();
    let mut extra_bytes = 0;
    // Control pictures each replace one ASCII byte with three UTF-8 bytes.
    for offset in matches
        .iter_mut()
        .flat_map(|hit| [&mut hit.start, &mut hit.end])
    {
        while controls.next_if(|(index, _)| *index < *offset).is_some() {
            extra_bytes += '␍'.len_utf8() - '\r'.len_utf8();
        }
        *offset += extra_bytes;
    }
    body.replace('\r', "␍")
        .replace('\n', "␊")
        .replace('\t', "␉")
}

struct FittedPath {
    text: SharedString,
    // Each span maps a byte range in the source to its start in the displayed text.
    spans: [(Range<usize>, usize); 2],
}

impl FittedPath {
    fn single(text: impl Into<SharedString>, source: Range<usize>, offset: usize) -> Self {
        Self {
            text: text.into(),
            spans: [(source, offset), (0..0, 0)],
        }
    }

    fn from_range(path: &str, source: Range<usize>, ellipses: bool) -> Self {
        if ellipses {
            let offset = if source.start > 0 {
                '…'.len_utf8()
            } else {
                0
            };
            Self::single(format_range(path, source.clone()), source, offset)
        } else {
            Self::single(SharedString::new(&path[source.clone()]), source, 0)
        }
    }

    fn contains_hit(&self, matches: &[Range<usize>]) -> bool {
        self.spans.iter().any(|(source, _)| {
            intersecting_hits(source, matches)
                .iter()
                .any(|hit| source.start <= hit.start && hit.end <= source.end)
        })
    }

    fn intersects_hits(&self, matches: &[Range<usize>]) -> bool {
        self.spans
            .iter()
            .any(|(source, _)| !intersecting_hits(source, matches).is_empty())
    }

    fn runs(
        &self,
        matches: &[Range<usize>],
        style: &TextStyle,
        highlighted: &TextStyle,
    ) -> Vec<TextRun> {
        let highlights = self.spans.iter().flat_map(|(source, offset)| {
            intersecting_hits(source, matches).iter().map(move |hit| {
                let start = hit.start.max(source.start) - source.start + offset;
                let end = hit.end.min(source.end) - source.start + offset;
                start..end
            })
        });
        let mut runs = Vec::new();
        let mut offset = 0;
        for highlight in highlights {
            if offset < highlight.start {
                runs.push(style.to_run(highlight.start - offset));
            }
            runs.push(highlighted.to_run(highlight.len()));
            offset = highlight.end;
        }
        if offset < self.text.len() {
            runs.push(style.to_run(self.text.len() - offset));
        }
        runs
    }
}

fn intersecting_hits<'a>(source: &Range<usize>, matches: &'a [Range<usize>]) -> &'a [Range<usize>] {
    if source.is_empty() {
        return &[];
    }
    let first = matches.partition_point(|hit| hit.end <= source.start);
    let rest = &matches[first..];
    &rest[..rest.partition_point(|hit| hit.start < source.end)]
}

fn fit_path_hit(
    path: &str,
    boundaries: &[usize],
    hit: &Range<usize>,
    allow_clipped: bool,
    width: f32,
    measure: &dyn Fn(&FittedPath) -> f32,
) -> Option<FittedPath> {
    let first = boundaries.partition_point(|&offset| offset <= hit.start) - 1;
    let last = boundaries.partition_point(|&offset| offset < hit.end);
    let fit_unmarked = |start| {
        largest_fitting(last - start, |count| {
            let visible = boundaries[start]..boundaries[start + count];
            measure(&FittedPath::from_range(path, visible, false)) <= width
        })
    };
    let fitting_count = fit_unmarked(first);
    if fitting_count == last - first {
        let centered = fit_range_around_hit(boundaries, hit, width, |visible, ellipses| {
            measure(&FittedPath::from_range(path, visible, ellipses))
        });
        let centered = FittedPath::from_range(path, centered, true);
        if measure(&centered) <= width {
            return Some(centered);
        }
        return Some(FittedPath::from_range(
            path,
            boundaries[first]..boundaries[last],
            false,
        ));
    }
    if !allow_clipped {
        return None;
    }

    // The first grapheme can be too wide by itself, even when later ones fit.
    let (start, count) = std::iter::once((first, fitting_count))
        .chain((first + 1..last).map(|start| (start, fit_unmarked(start))))
        .find(|&(_, count)| count > 0)?;
    let clip = |count, ellipses| {
        FittedPath::from_range(path, boundaries[start]..boundaries[start + count], ellipses)
    };
    let marked_count = largest_fitting(count, |count| measure(&clip(count, true)) <= width);
    Some(if marked_count > 0 {
        clip(marked_count, true)
    } else {
        clip(count, false)
    })
}

fn fit_path(
    path: &str,
    boundaries: &[usize],
    tail_start: usize,
    width: f32,
    measure: &dyn Fn(&FittedPath) -> f32,
) -> FittedPath {
    let last = boundaries.len() - 1;
    let prefix = |end| FittedPath::from_range(path, 0..boundaries[end], false);
    if largest_fitting(last, |end| measure(&prefix(end)) <= width) == last {
        return prefix(last);
    }
    let ellipsis = FittedPath::single("…", 0..0, 0);
    if measure(&ellipsis) > width {
        return FittedPath::single("", 0..0, 0);
    }

    // Give the final component first claim on the row. Use at most a quarter
    // of the space for the start, then fill the rest with the end of the path.
    let tail_ends = &boundaries[boundaries.partition_point(|&offset| offset <= tail_start)..];
    let tail = |end| {
        FittedPath::single(
            format!("…{}", &path[tail_start..end]),
            tail_start..end,
            '…'.len_utf8(),
        )
    };
    let tail_fits = largest_fitting(tail_ends.len(), |count| {
        measure(&tail(tail_ends[count - 1])) <= width
    }) == tail_ends.len();
    let prefix_budget = if tail_fits {
        let tail_width = measure(&tail(path.len()));
        (width - tail_width).max(0.).min(width / 4.)
    } else {
        0.
    };
    let prefix_count = largest_fitting(last - 1, |end| measure(&prefix(end)) <= prefix_budget);
    let prefix_end = boundaries[prefix_count];
    let prefix = &path[..prefix_end];
    let candidate = |count| {
        let suffix_start = boundaries[last - count];
        FittedPath {
            text: format!("{prefix}…{}", &path[suffix_start..]).into(),
            spans: [
                (0..prefix_end, 0),
                (suffix_start..path.len(), prefix_end + '…'.len_utf8()),
            ],
        }
    };
    let suffix_count = largest_fitting(last - prefix_count - 1, |count| {
        measure(&candidate(count)) <= width
    });
    let fitted = candidate(suffix_count);
    if measure(&fitted) <= width {
        fitted
    } else {
        ellipsis
    }
}

/// Fit text after flex layout determines the available width.
fn fitted_text(
    font_size: f32,
    line_height: f32,
    fit: impl FnOnce(f32, &Window) -> gpui::AnyElement + 'static,
) -> impl gpui::IntoElement {
    canvas(
        move |bounds, window, cx| {
            let fitted = fit(f32::from(bounds.size.width), window);
            let mut element = div()
                .w(bounds.size.width)
                .h(px(line_height))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(font_size))
                .line_height(px(line_height))
                .child(fitted)
                .into_any_element();
            element.prepaint_as_root(
                bounds.origin,
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(bounds.size.height),
                ),
                window,
                cx,
            );
            element
        },
        |_, mut element, window, cx| {
            element.paint(window, cx);
        },
    )
    .w_full()
    .h(px(line_height))
}

pub fn text(text: String, query: &str, palette: Palette) -> StyledText {
    let ranges = tp_core::search_highlight::ranges(&text, query);
    let highlight = highlight_style(palette);
    StyledText::new(text).with_highlights(ranges.into_iter().map(|range| (range, highlight)))
}

fn highlight_style(palette: Palette) -> HighlightStyle {
    HighlightStyle {
        color: Some(palette.button_text.into()),
        background_color: Some(palette.accent.into()),
        ..Default::default()
    }
}

#[cfg(test)]
mod rich_style_tests {
    use super::*;

    #[test]
    fn multiline_suffix_is_replaced_when_only_one_mark_fits() {
        let (summary, source) = record_summary("首行\n后文", &[]);
        let fitted = fit_summary(&summary, source.len(), 3., |s, _| s.chars().count() as f32);
        assert_eq!(fitted, ("首行…".into(), "首行".len()));
    }

    #[test]
    fn summary_reserves_ellipsis_width_without_splitting_graphemes() {
        let text = "中👩‍💻abcd";
        let fit = |width| {
            fit_summary(text, text.len(), width, |s, _| {
                s.graphemes(true).count() as f32
            })
        };
        assert_eq!(fit(6.), (text.into(), text.len()));
        assert_eq!(fit(3.), ("中👩‍💻…".into(), "中👩‍💻".len()));
        assert_eq!(fit(1.), ("…".into(), 0));
        assert_eq!(fit(0.), (String::new(), 0));
    }

    #[test]
    fn preview_link_keeps_contrast_on_matching_background() {
        let mut surface = TextSurface::preview(Palette::for_id("indigo"));
        surface.link = gpui::rgb(0x059669);
        let style = inline_style(
            InlineStyle {
                link: Some(0),
                background: Some(0x059669),
                ..Default::default()
            },
            surface,
        );
        assert_ne!(style.color, style.background_color);
    }

    #[test]
    fn link_marker_is_display_only_and_survives_split_runs() {
        let palette = Palette::for_id("indigo");
        let rich = [StyledSpan {
            range: 0..4,
            style: InlineStyle {
                link: Some(0),
                ..Default::default()
            },
        }];
        let spans = merge_styles(
            0..5,
            &rich,
            &[(0..1, highlight_style(palette))],
            TextSurface::preview(palette),
        );
        let (text, map, _, runs, icons) = padded_text("A中!".into(), spans, Padding::Wrapped);
        assert_eq!(text, format!("A中{ICON_SPACE}!"));
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0].index, 4);
        assert_eq!(icons[0].color, Some(palette.link.into()));
        assert_eq!(runs[1].1.highlight.color, Some(palette.link.into()));
        assert_eq!(map.source_index(7), 4);
        assert_eq!(map.display_range(4..5), 7..8);
        assert_eq!(map.source_index(text.len()), 5);
    }

    #[test]
    fn crop_rebases_styles_and_search_highlight_preserves_weight() {
        let palette = Palette::for_id("indigo");
        let rich = [StyledSpan {
            range: 3..10,
            style: InlineStyle {
                weight: Some(700),
                italic: Some(true),
                monospace: true,
                ..Default::default()
            },
        }];
        let search = highlight_style(palette);
        let spans = merge_styles(
            4..12,
            &rich,
            &[(6..8, search)],
            TextSurface::row(palette, false, palette.text),
        );
        assert_eq!(
            spans
                .iter()
                .map(|(range, _)| range.clone())
                .collect::<Vec<_>>(),
            [0..2, 2..4, 4..6]
        );
        assert!(spans.iter().all(|(_, style)| style.monospace
            && style.highlight.font_weight == Some(gpui::FontWeight::BOLD)));
        assert_eq!(
            spans[1].1.highlight.font_style,
            Some(gpui::FontStyle::Italic)
        );
        assert_eq!(
            spans[1].1.highlight.background_color,
            search.background_color
        );
        assert_eq!(spans[0].1.highlight.background_color, None);
        assert!(spans[0].1.code_background.is_some());
        assert_eq!(spans[0].1.code_background, spans[1].1.code_background);
        let runs = styled_runs(8, &TextStyle::default(), spans);
        assert_eq!(
            runs[0].font.family.as_ref(),
            if cfg!(target_os = "macos") {
                "Menlo"
            } else {
                "Consolas"
            }
        );
    }

    #[test]
    fn fenced_summary_uses_first_code_line_and_keeps_generated_dots_unstyled() {
        let body = "\r\n```rust\r\n\r\n  \r\n  代码();\r\n  more();\r\n```";
        let start = body.find("rust\r\n").unwrap() + "rust\r\n".len();
        let rich = [StyledSpan {
            range: start..body.rfind("```").unwrap(),
            style: InlineStyle {
                monospace: true,
                ..Default::default()
            },
        }];
        let (summary, source) = record_summary(body, &rich);
        assert_eq!(&body[source.clone()], "  代码();");
        assert_eq!(summary, "  代码(); ...");
        let palette = Palette::for_id("indigo");
        let spans = merge_styles(
            source,
            &rich,
            &[],
            TextSurface::row(palette, false, palette.text),
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(&summary[spans[0].0.clone()], "  代码();");
    }

    #[test]
    fn fenced_summary_accepts_cr_and_separate_code_line_spans() {
        let body = "~~~rust\r\r  first();\r  second();\r~~~";
        let monospace = InlineStyle {
            monospace: true,
            color: Some(0x335577),
            ..Default::default()
        };
        let mut rich = vec![StyledSpan {
            range: 0..body.find("first();").unwrap(),
            style: InlineStyle {
                color: monospace.color,
                ..Default::default()
            },
        }];
        rich.extend(["first();", "second();"].map(|line| {
            let start = body.find(line).unwrap();
            StyledSpan {
                range: start..start + line.len(),
                style: monospace,
            }
        }));
        let (summary, source) = record_summary(body, &rich);
        assert_eq!(&body[source], "  first();");
        assert_eq!(summary, "  first(); ...");
    }

    #[test]
    fn fenced_summary_skips_a_monospace_opening_fence_and_blank_lines() {
        let body = "  ````rust\r\n\r\n\t\r\n    代码();\r\n````";
        let rich = [StyledSpan {
            range: 0..body.len(),
            style: InlineStyle {
                monospace: true,
                ..Default::default()
            },
        }];
        let (summary, source) = record_summary(body, &rich);
        assert_eq!(&body[source], "    代码();");
        assert_eq!(summary, "    代码(); ...");
    }

    #[test]
    fn fenced_summary_rejects_a_closing_fence_and_an_invalid_opener() {
        for body in ["```rust\n\t \n   ```` \t\ntext", "```bad`info\ncode"] {
            let rich = [StyledSpan {
                range: 0..body.len(),
                style: InlineStyle {
                    monospace: true,
                    ..Default::default()
                },
            }];
            let (_, source) = record_summary(body, &rich);
            assert_eq!(source.start, 0);
        }
    }

    #[test]
    fn flattened_excerpt_remaps_search_and_styles_after_crlf() {
        let body = "前\r\n\tİ码\r\n后";
        let start = body.find('İ').unwrap();
        let rich = [StyledSpan {
            range: start..start + "İ码".len(),
            style: InlineStyle {
                monospace: true,
                ..Default::default()
            },
        }];
        let (text, spans, hits) =
            single_line_excerpt(body, &rich, vec![start..start + 'İ'.len_utf8()]);
        assert_eq!(text, "前  İ码 后");
        assert_eq!(&text[spans[0].range.clone()], "İ码");
        assert_eq!(&text[hits[0].clone()], "İ");
    }

    #[test]
    fn row_uses_theme_colors_and_preserves_source_typography() {
        let source = InlineStyle {
            color: Some(0xffffff),
            background: Some(0x123456),
            weight: Some(700),
            italic: Some(true),
            underline: true,
            strike: true,
            ..Default::default()
        };
        for theme in ["indigo", "graphite"] {
            let palette = Palette::for_id(theme);
            for selected in [false, true] {
                let ink = if selected {
                    palette.selected
                } else {
                    palette.text
                };
                let surface = TextSurface::row(palette, selected, ink);
                let style = inline_style(source, surface);
                assert_eq!(style.color, None);
                assert_eq!(style.background_color, None);
                assert_eq!(style.font_weight, Some(gpui::FontWeight::BOLD));
                assert_eq!(style.font_style, Some(gpui::FontStyle::Italic));
                assert!(style.underline.is_some());
                assert!(style.strikethrough.is_some());

                let code = InlineStyle {
                    monospace: true,
                    ..source
                };
                let theme_code = InlineStyle {
                    monospace: true,
                    ..Default::default()
                };
                assert_eq!(
                    inline_style(code, surface).background_color,
                    inline_style(theme_code, surface).background_color
                );
            }
        }
    }

    #[test]
    fn titled_row_code_uses_readable_theme_ink_in_each_selection_state() {
        let themes: std::collections::BTreeMap<String, Vec<String>> =
            serde_json::from_str(include_str!("../resources/themes.json")).unwrap();
        let code = [StyledSpan {
            range: 0..4,
            style: InlineStyle {
                monospace: true,
                ..Default::default()
            },
        }];
        for theme in themes.keys() {
            let p = Palette::for_id(theme);
            let body = TextStyle {
                color: p.muted.into(),
                ..Default::default()
            };
            for selected in [false, true] {
                let spans = merge_styles(0..4, &code, &[], TextSurface::row(p, selected, p.muted));
                let background = spans[0].1.code_background.unwrap().into();
                let ink = styled_runs(4, &body, spans)[0].color;
                let contrast = |ink| {
                    let a = crate::theme::relative_luminance(ink) + 0.05;
                    let b = crate::theme::relative_luminance(background) + 0.05;
                    a.max(b) / a.min(b)
                };
                assert!(contrast(ink.into()) >= 4.5, "{theme}, selected={selected}");
                let expected = if contrast(p.muted) >= 4.5 {
                    p.muted
                } else if selected {
                    p.selected
                } else {
                    p.text
                };
                assert_eq!(ink, expected.into());
            }
        }
    }

    #[test]
    fn preview_preserves_authored_colors_even_at_low_contrast() {
        for theme in ["indigo", "graphite"] {
            let surface = TextSurface::preview(Palette::for_id(theme));
            let color = Some(0xeeeeee);
            for background in [None, Some(0xffffff)] {
                let style = inline_style(
                    InlineStyle {
                        color,
                        background,
                        ..Default::default()
                    },
                    surface,
                );
                assert_eq!(style.color, color.map(|rgb| gpui::rgb(rgb).into()));
                assert_eq!(
                    style.background_color,
                    background.map(|rgb| gpui::rgb(rgb).into())
                );
            }
            let code = StyledSpan {
                range: 0..4,
                style: InlineStyle {
                    color: Some(0xeeeeee),
                    background: Some(0xffffff),
                    monospace: true,
                    ..Default::default()
                },
            };
            let spans = merge_styles(0..4, &[code], &[], surface);
            assert_eq!(spans[0].1.highlight.color, Some(gpui::rgb(0xeeeeee).into()));
            assert_eq!(spans[0].1.code_background, Some(gpui::rgb(0xffffff).into()));
        }
    }

    #[test]
    fn preview_background_without_authored_ink_uses_readable_theme_or_fallback() {
        for (theme, background, expected) in [
            ("graphite", 0xffffff, Some(0)),
            ("graphite", 0xffff00, Some(0)),
            ("indigo", 0, Some(0xffffff)),
            ("indigo", 0xffffff, None),
            ("graphite", 0, None),
        ] {
            let surface = TextSurface::preview(Palette::for_id(theme));
            for monospace in [false, true] {
                let style = inline_style(
                    InlineStyle {
                        background: Some(background),
                        monospace,
                        ..Default::default()
                    },
                    surface,
                );
                assert_eq!(style.color, expected.map(|rgb| gpui::rgb(rgb).into()));
                assert_eq!(style.background_color, Some(gpui::rgb(background).into()));
            }
            let plain = inline_style(InlineStyle::default(), surface);
            assert_eq!(plain.color, None);
            assert_eq!(plain.background_color, None);
        }
    }
}
