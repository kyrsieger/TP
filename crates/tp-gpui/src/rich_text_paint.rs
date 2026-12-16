use crate::code_background::{self, CodeBackground, Padding};
use crate::highlight::InlineLinkIcon;
use gpui::{
    fill, point, px, size, App, Bounds, Pixels, ShapedGlyph, ShapedRun, SharedString, TextAlign,
    TextLayout, TextRun, Window, WrapBoundary, WrappedLineLayout,
};
use gpui_component::{IconName, IconNamed};

/// Returns whether the regular StyledText paint pass has been handled here.
pub fn paint(
    backgrounds: &[CodeBackground],
    icons: &[InlineLinkIcon],
    text: SharedString,
    runs: &[TextRun],
    layout: &TextLayout,
    mode: Padding,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(first) = layout.line_layout_for_index(0) else {
        return false;
    };
    let style = window.text_style();
    let bounds = layout.bounds();
    let line_height = layout.line_height();
    let mut painter = LinePainter {
        icons,
        bounds,
        line_height,
        align: style.text_align,
        mode,
        run_ends: Vec::new(),
        runs,
    };
    if first.len() == layout.len() {
        return painter.line(&first, backgrounds, 0, bounds.top(), window, cx);
    }

    // TextLayout exposes one logical line at a time and scans from the beginning
    // for every lookup. Batch through GPUI's shaping cache using the same width.
    let font_size = style.font_size.to_pixels(window.rem_size());
    let Ok(lines) =
        window
            .text_system()
            .shape_text(text, font_size, runs, first.wrap_width, style.line_clamp)
    else {
        return false;
    };
    let mut backgrounds = backgrounds;
    let mut y = bounds.top();
    let mut line_start = 0;
    let mask = window.content_mask().bounds;
    for line in &lines {
        if y >= mask.bottom() {
            break;
        }
        let bottom = y + line.size(line_height).height;
        let line_end = line_start + line.len();
        let count = backgrounds.partition_point(|background| background.range.start < line_end);
        if bottom > mask.top()
            && !painter.line(line, &backgrounds[..count], line_start, y, window, cx)
        {
            let origin = point(bounds.left(), y);
            if let Err(error) = line
                .paint_background(origin, line_height, painter.align, Some(bounds), window, cx)
                .and_then(|_| {
                    line.paint(origin, line_height, painter.align, Some(bounds), window, cx)
                })
            {
                eprintln!("Failed to paint rich text: {error:#}");
            }
        }
        backgrounds = &backgrounds[count..];
        line_start = line_end + 1;
        y = bottom;
    }
    true
}

struct LinePainter<'a> {
    icons: &'a [InlineLinkIcon],
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    align: TextAlign,
    mode: Padding,
    run_ends: Vec<usize>,
    runs: &'a [TextRun],
}

impl LinePainter<'_> {
    fn line(
        &mut self,
        line: &WrappedLineLayout,
        backgrounds: &[CodeBackground],
        line_start: usize,
        y: Pixels,
        window: &mut Window,
        cx: &App,
    ) -> bool {
        // GPUI's decoration iterator only advances. When the shaper gives us
        // descending byte indices, look up the source style independently for
        // each visual glyph while preserving GPUI's positions and font choices.
        let use_visual_styles = self.runs.len() > 1
            && !line
                .runs()
                .iter()
                .flat_map(|run| &run.glyphs)
                .map(|glyph| glyph.index)
                .is_sorted();
        let icons = &self.icons[self.icons.partition_point(|icon| icon.index < line_start)
            ..self
                .icons
                .partition_point(|icon| icon.index < line_start + line.len())];
        if backgrounds.is_empty() && !use_visual_styles && icons.is_empty() {
            return false;
        }
        if use_visual_styles && self.run_ends.is_empty() {
            self.run_ends = self
                .runs
                .iter()
                .scan(0, |end, run| {
                    *end += run.len;
                    Some(*end)
                })
                .collect();
        }
        let runs = line.runs();
        let boundaries = line.wrap_boundaries();
        let start_of_line = WrapBoundary {
            run_ix: 0,
            glyph_ix: 0,
        };
        let end_of_line = WrapBoundary {
            run_ix: runs.len(),
            glyph_ix: 0,
        };
        let mask = window.content_mask().bounds;
        let first_row = ((mask.top() - y) / self.line_height).max(0.) as usize;
        let boundary_x = |boundary: &WrapBoundary| {
            runs.get(boundary.run_ix)
                .map_or(line.unwrapped_layout.width, |run| {
                    run.glyphs[boundary.glyph_ix].position.x
                })
        };
        let rows = std::iter::once(&start_of_line)
            .chain(boundaries)
            .zip(boundaries.iter().chain([&end_of_line]))
            .enumerate()
            .skip(first_row);
        for (row, (start, end)) in rows {
            let row_y = y + self.line_height * row;
            if row_y >= mask.bottom() {
                break;
            }
            let start_x = if row == 0 { px(0.) } else { boundary_x(start) };
            let end_x = boundary_x(end);
            let spare_width = self.bounds.size.width - (end_x - start_x);
            let inset = match self.align {
                TextAlign::Left => px(0.),
                TextAlign::Center => spare_width / 2.,
                TextAlign::Right => spare_width,
            };
            let origin = point(self.bounds.left() + inset - start_x, row_y);
            let glyphs = row_glyphs(runs, start, end);
            if !backgrounds.is_empty() {
                code_background::segments(
                    glyphs
                        .clone()
                        .map(|(_, glyph)| (line_start + glyph.index, glyph.position.x)),
                    backgrounds,
                    end_x,
                    self.mode,
                    |left, right, color| {
                        if right > left {
                            let bounds = Bounds::new(
                                origin + point(left, px(1.)),
                                size(right - left, (self.line_height - px(2.)).max(px(0.))),
                            );
                            let mut quad = fill(bounds, color);
                            quad.corner_radii = px(4.).into();
                            window.paint_quad(quad);
                        }
                    },
                );
            }
            // Use the actual wrapped row and visual glyph order, including RTL runs.
            if !icons.is_empty() {
                let em = line.font_size();
                let side = em * 0.85;
                for (_, glyph) in glyphs.clone() {
                    let Ok(i) =
                        icons.binary_search_by_key(&(line_start + glyph.index), |icon| icon.index)
                    else {
                        continue;
                    };
                    let offset = point(
                        glyph.position.x + (em - side) / 2.,
                        (self.line_height - side) / 2.,
                    );
                    let color = icons[i].color.unwrap_or_else(|| window.text_style().color);
                    if let Err(error) = window.paint_svg(
                        Bounds::new(origin + offset, size(side, side)),
                        IconName::ExternalLink.path(),
                        gpui::TransformationMatrix::unit(),
                        color,
                        cx,
                    ) {
                        eprintln!("Failed to paint link icon: {error:#}");
                    }
                }
            }
            if use_visual_styles {
                let glyphs = glyphs.map(|(run, glyph)| {
                    let style =
                        style_for_index(self.runs, &self.run_ends, line_start + glyph.index);
                    (run, glyph, style)
                });
                // The baseline and decoration offsets match GPUI's normal line painter.
                let baseline = (self.line_height + line.ascent() - line.descent()) / 2.;
                let underline_y = baseline + line.descent() * 0.618;
                let strike_y = (line.ascent() * 0.5 + baseline) * 0.5;
                for_each_fragment(
                    glyphs
                        .clone()
                        .map(|(_, glyph, style)| (glyph.position.x, style.background_color)),
                    end_x,
                    |left, right, color| {
                        window.paint_quad(fill(
                            Bounds::new(
                                origin + point(left, px(0.)),
                                size(right - left, self.line_height),
                            ),
                            color,
                        ))
                    },
                );
                for_each_fragment(
                    glyphs.clone().map(|(_, glyph, style)| {
                        (
                            glyph.position.x,
                            style.underline.map(|mut underline| {
                                underline.color = Some(underline.color.unwrap_or(style.color));
                                underline
                            }),
                        )
                    }),
                    end_x,
                    |left, right, style| {
                        window.paint_underline(
                            origin + point(left, underline_y),
                            right - left,
                            &style,
                        )
                    },
                );
                for_each_fragment(
                    glyphs.clone().map(|(_, glyph, style)| {
                        (
                            glyph.position.x,
                            style.strikethrough.map(|mut strike| {
                                strike.color = Some(strike.color.unwrap_or(style.color));
                                strike
                            }),
                        )
                    }),
                    end_x,
                    |left, right, style| {
                        window.paint_strikethrough(
                            origin + point(left, strike_y),
                            right - left,
                            &style,
                        )
                    },
                );
                for (run, glyph, style) in glyphs {
                    let glyph_origin = origin + point(glyph.position.x, baseline);
                    let result = if glyph.is_emoji {
                        window.paint_emoji(glyph_origin, run.font_id, glyph.id, line.font_size())
                    } else {
                        window.paint_glyph(
                            glyph_origin,
                            run.font_id,
                            glyph.id,
                            line.font_size(),
                            style.color,
                        )
                    };
                    if let Err(error) = result {
                        eprintln!("Failed to paint rich text glyph: {error:#}");
                    }
                }
            }
        }
        use_visual_styles
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{rgb, TextStyle};

    #[test]
    fn descending_glyphs_use_source_styles_and_paint_separate_visual_fragments() {
        let plain = TextStyle::default().to_run(5);
        let code = TextRun {
            len: 2,
            color: rgb(0x66aaff).into(),
            ..plain.clone()
        };
        let selected = TextRun {
            len: 2,
            color: rgb(0xffffff).into(),
            background_color: Some(rgb(0x0078d7).into()),
            ..plain.clone()
        };
        // The paragraph starts at byte 5 in the full run list, after a preceding LF.
        let runs = [plain.clone(), code.clone(), selected.clone(), plain.clone()];
        let ends = [5, 7, 9, 14];
        let visual = [(9, px(0.)), (7, px(8.)), (5, px(16.))];
        let styles = visual.map(|(index, x)| (x, style_for_index(&runs, &ends, index)));
        assert_eq!(
            styles.map(|(_, run)| run.color),
            [plain.color, selected.color, code.color]
        );
        let mut painted = Vec::new();
        for_each_fragment(
            styles
                .into_iter()
                .map(|(x, style)| (x, style.background_color)),
            px(24.),
            |left, right, color| painted.push((left, right, color)),
        );
        assert_eq!(
            painted,
            [(px(8.), px(16.), selected.background_color.unwrap())]
        );
    }
}

fn row_glyphs<'a>(
    runs: &'a [ShapedRun],
    start: &WrapBoundary,
    end: &WrapBoundary,
) -> impl Iterator<Item = (&'a ShapedRun, &'a ShapedGlyph)> + Clone {
    let start = *start;
    let end = *end;
    runs.iter()
        .enumerate()
        .take(end.run_ix + 1)
        .skip(start.run_ix)
        .flat_map(move |(run_ix, run)| {
            let first = if run_ix == start.run_ix {
                start.glyph_ix
            } else {
                0
            };
            let last = if run_ix == end.run_ix {
                end.glyph_ix
            } else {
                run.glyphs.len()
            };
            run.glyphs[first..last]
                .iter()
                .map(move |glyph| (run, glyph))
        })
}

fn style_for_index<'a>(runs: &'a [TextRun], run_ends: &[usize], index: usize) -> &'a TextRun {
    let run = run_ends.partition_point(|&end| end <= index);
    &runs[run.min(runs.len() - 1)]
}

fn for_each_fragment<T: Copy + PartialEq>(
    glyphs: impl Iterator<Item = (Pixels, Option<T>)>,
    end_x: Pixels,
    mut paint: impl FnMut(Pixels, Pixels, T),
) {
    let mut active = None;
    let mut left = px(0.);
    for (x, style) in glyphs.chain([(end_x, None)]) {
        if active != style {
            if let Some(previous) = active.filter(|_| x > left) {
                paint(left, x, previous);
            }
            active = style;
            left = x;
        }
    }
}
