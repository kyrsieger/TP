use crate::theme::Palette;
use gpui::{
    canvas, div, prelude::*, px, size, AvailableSpace, HighlightStyle, SharedString, StyledText,
    TextRun, TextStyle, Window,
};
use std::ops::Range;
use tp_core::search_excerpt::{fit_range_around_hit, format_range, largest_fitting};
use unicode_segmentation::UnicodeSegmentation;

pub fn excerpt(
    body: String,
    query: String,
    palette: Palette,
    font_size: f32,
    line_height: f32,
) -> impl gpui::IntoElement {
    let single_line = body.replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
    let prepared = tp_core::search_excerpt::PreparedExcerpt::new(single_line, &query);
    fitted_text(font_size, line_height, move |width, window| {
        let style = window.text_style();
        let fitted = prepared.fit(width, |candidate| {
            let run = style.to_run(candidate.len());
            f32::from(
                window
                    .text_system()
                    .shape_line(SharedString::new(candidate), px(font_size), &[run], None)
                    .width,
            )
        });
        text(fitted, &query, palette)
    })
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
            return StyledText::new(String::new());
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
        StyledText::new(fitted.text).with_runs(runs)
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
    fit: impl FnOnce(f32, &Window) -> StyledText + 'static,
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
