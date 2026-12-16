use gpui::{px, Hsla, Pixels};
use std::ops::Range;

const PADDING: char = '\u{202f}';
const PADDING_BYTES: usize = PADDING.len_utf8();
pub const WRAP_MARGIN: Pixels = px(3.);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Padding {
    Inline,
    Wrapped,
}

#[derive(Default)]
pub struct PaddingMap {
    positions: Vec<usize>,
}

impl PaddingMap {
    /// Like code padding, each reserved icon space occupies three UTF-8 bytes.
    pub fn include_icons(&mut self, icons: Vec<usize>) {
        if icons.is_empty() {
            return;
        }
        self.positions.extend(icons);
        self.positions.sort_unstable();
    }

    pub fn source_index(&self, display: usize) -> usize {
        let count = self.positions.partition_point(|&index| index < display);
        if let Some(&last) = count.checked_sub(1).and_then(|i| self.positions.get(i)) {
            return display - (count - 1) * PADDING_BYTES - (display - last).min(PADDING_BYTES);
        }
        display
    }

    pub fn display_range(&self, source: Range<usize>) -> Range<usize> {
        let original_at = |slot: usize| self.positions[slot] - slot * PADDING_BYTES;
        let shifted = |index: usize, after: bool| {
            let mut low = 0;
            let mut high = self.positions.len();
            while low < high {
                let mid = (low + high) / 2;
                let at = original_at(mid);
                if at < index || (after && at == index) {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            index + low * PADDING_BYTES
        };
        shifted(source.start, true)..shifted(source.end, false)
    }

    pub fn content_ranges(&self, source: Range<usize>) -> Vec<Range<usize>> {
        let display = self.display_range(source);
        let mut start = display.start;
        let mut ranges = Vec::new();
        let first_pad = self.positions.partition_point(|&index| index < start);
        for &index in self.positions[first_pad..]
            .iter()
            .take_while(|&&index| index < display.end)
        {
            if start < index {
                ranges.push(start..index);
            }
            start = index + PADDING_BYTES;
        }
        if start < display.end {
            ranges.push(start..display.end);
        }
        ranges
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_search_segments_share_one_padded_background() {
        let color = gpui::rgb(0x334455).into();
        let (display, padding, backgrounds) = pad(
            "a中文z".into(),
            [(1..4, color), (4..7, color)],
            Padding::Inline,
        );
        assert_eq!(display, "a\u{202f}中文\u{202f}z");
        assert_eq!(backgrounds.len(), 1);
        assert_eq!(padding.display_range(1..4), 4..7);
        assert_eq!(padding.display_range(4..7), 7..10);
        assert_eq!(padding.source_index(2), 1);
        assert_eq!(padding.source_index(11), 7);
        assert_eq!(padding.source_index(14), 8);
    }

    #[test]
    fn code_block_has_padding_on_each_line_and_selection_uses_source_offsets() {
        let source = "ab\n  cd!";
        let (display, padding, backgrounds) = pad(
            source.into(),
            [(0..7, gpui::rgb(0x334455).into())],
            Padding::Inline,
        );
        assert_eq!(display, "\u{202f}ab\u{202f}\n\u{202f}  cd\u{202f}!");
        assert_eq!(backgrounds.len(), 2);
        let content = padding
            .content_ranges(0..7)
            .into_iter()
            .map(|range| &display[range])
            .collect::<String>();
        assert_eq!(content, "ab\n  cd");
        for (index, ch) in source.char_indices() {
            let displayed = padding.display_range(index..index + ch.len_utf8()).start;
            assert_eq!(padding.source_index(displayed), index);
        }
    }

    #[test]
    fn preview_leaves_full_code_lines_free_of_padding_glyphs() {
        let source = "אב\r\n中文!\r\nz";
        let normalized = crate::text_selection::DisplayText::new(source);
        let color = gpui::rgb(0x334455).into();
        let (display, padding, backgrounds) = pad(
            normalized.text.clone(),
            [(0..11, color), (13..14, color)],
            Padding::Wrapped,
        );
        assert_eq!(display, "אב\n中文\u{202f}!\nz");
        assert_eq!(
            backgrounds
                .iter()
                .map(|bg| bg.range.clone())
                .collect::<Vec<_>>(),
            [0..4, 5..14, 16..17]
        );
        assert!(!backgrounds[0].start_pad && !backgrounds[0].end_pad);
        assert!(!backgrounds[1].start_pad && backgrounds[1].end_pad);
        assert!(!backgrounds[2].start_pad && !backgrounds[2].end_pad);

        let first = padding.display_range(normalized.display_range(0..12)).start;
        let last = padding.display_range(normalized.display_range(0..12)).end;
        let first = normalized.source_index(padding.source_index(first));
        let last = normalized.source_index(padding.source_index(last));
        assert_eq!(&source[first..last], "אב\r\n中文");
    }

    #[test]
    fn wrapped_visual_segments_accept_descending_rtl_byte_offsets() {
        let color = gpui::rgb(0x334455).into();
        let backgrounds = [CodeBackground {
            range: 2..13,
            color,
            start_pad: false,
            end_pad: false,
        }];
        let mut painted = Vec::new();
        for row in [[14, 12, 10, 8], [6, 4, 2, 0]] {
            let glyphs = row.into_iter().zip([px(0.), px(8.), px(16.), px(24.)]);
            segments(
                glyphs,
                &backgrounds,
                px(32.),
                Padding::Wrapped,
                |left, right, _| {
                    painted.push((left, right));
                },
            );
        }
        assert_eq!(painted, [(px(8.), px(35.)), (px(-3.), px(24.))]);
    }

    #[test]
    fn wrapped_code_padding_stays_off_trailing_whitespace() {
        let color = gpui::rgb(0x334455).into();
        for source in ["abc", "abc\nnext", "abc \t\u{2003}", "abc \nnext"] {
            let (display, _, backgrounds) = pad(source.into(), [(0..3, color)], Padding::Wrapped);
            assert_eq!(display, source);
            assert!(!backgrounds[0].end_pad);
        }
        let (display, _, _) = pad("abc \tz".into(), [(0..3, color)], Padding::Wrapped);
        assert_eq!(display, "abc\u{202f} \tz");
    }

    #[test]
    fn wrapped_code_does_not_paint_detached_leading_or_trailing_padding() {
        let color = gpui::rgb(0x334455).into();
        let (_, _, backgrounds) = pad("xabz".into(), [(1..3, color)], Padding::Wrapped);
        let mut painted = Vec::new();
        for (row, end) in [
            (&[(0, px(0.)), (1, px(8.))][..], px(11.)),
            (&[(4, px(0.)), (5, px(8.))][..], px(16.)),
            (&[(6, px(0.)), (9, px(3.))][..], px(11.)),
        ] {
            segments(
                row.iter().copied(),
                &backgrounds,
                end,
                Padding::Wrapped,
                |left, right, _| {
                    painted.push((left, right));
                },
            );
        }
        assert_eq!(painted, [(px(-3.), px(19.))]);
    }
}

pub struct CodeBackground {
    pub(crate) range: Range<usize>,
    color: Hsla,
    start_pad: bool,
    end_pad: bool,
}

impl CodeBackground {
    fn is_padding(&self, index: usize) -> bool {
        (self.start_pad && index == self.range.start)
            || (self.end_pad && index == self.range.end - PADDING_BYTES)
    }
}

pub fn pad(
    source: String,
    code: impl IntoIterator<Item = (Range<usize>, Hsla)>,
    mode: Padding,
) -> (String, PaddingMap, Vec<CodeBackground>) {
    let mut joined: Vec<(Range<usize>, Hsla)> = Vec::new();
    for (range, color) in code {
        if let Some((previous, previous_color)) = joined.last_mut() {
            if previous.end == range.start && *previous_color == color {
                previous.end = range.end;
                continue;
            }
        }
        joined.push((range, color));
    }
    if joined.is_empty() {
        return (source, PaddingMap::default(), Vec::new());
    }
    let mut display = String::with_capacity(source.len());
    let mut padding = PaddingMap::default();
    let mut backgrounds = Vec::new();
    let mut offset = 0;
    for (range, color) in joined {
        display.push_str(&source[offset..range.start]);
        let mut source_start = range.start;
        for line in source[range.clone()].split_inclusive('\n') {
            let content = line.strip_suffix('\n').unwrap_or(line);
            if !content.is_empty() {
                let source_end = source_start + content.len();
                // A synthetic glyph at a hard edge can wrap onto a row by itself.
                // The preview reserves space for painting those margins instead.
                let start_pad = mode == Padding::Inline
                    || (source_start > 0 && source.as_bytes()[source_start - 1] != b'\n');
                let end_pad = mode == Padding::Inline
                    || source[source_end..]
                        .chars()
                        .take_while(|&ch| !matches!(ch, '\r' | '\n'))
                        .any(|ch| !ch.is_whitespace());
                let start = display.len();
                if start_pad {
                    padding.positions.push(start);
                    display.push(PADDING);
                }
                display.push_str(content);
                if end_pad {
                    padding.positions.push(display.len());
                    display.push(PADDING);
                }
                backgrounds.push(CodeBackground {
                    range: start..display.len(),
                    color,
                    start_pad,
                    end_pad,
                });
            }
            if content.len() != line.len() {
                display.push('\n');
            }
            source_start += line.len();
        }
        offset = range.end;
    }
    display.push_str(&source[offset..]);
    (display, padding, backgrounds)
}

pub(crate) fn segments(
    glyphs: impl IntoIterator<Item = (usize, Pixels)>,
    backgrounds: &[CodeBackground],
    row_end_x: Pixels,
    mode: Padding,
    mut paint: impl FnMut(Pixels, Pixels, Hsla),
) {
    let mut active: Option<(&CodeBackground, Pixels, bool, bool)> = None;
    for (visual_index, (index, x)) in glyphs.into_iter().enumerate() {
        if let Some((background, left, has_content, last_is_padding)) = active.as_mut() {
            if background.range.contains(&index) {
                *last_is_padding = background.is_padding(index);
                *has_content |= !*last_is_padding;
                continue;
            }
            if *has_content {
                paint(*left, x, background.color);
            }
        }
        // Glyph indexes can descend in a visually ordered RTL run.
        let candidate = backgrounds.partition_point(|background| background.range.end <= index);
        active = backgrounds
            .get(candidate)
            .filter(|bg| bg.range.contains(&index))
            .map(|bg| {
                let is_padding = bg.is_padding(index);
                let left = if mode == Padding::Wrapped && visual_index == 0 && !is_padding {
                    x - WRAP_MARGIN
                } else {
                    x
                };
                (bg, left, !is_padding, is_padding)
            });
    }
    if let Some((background, left, true, last_is_padding)) = active {
        let right = if mode == Padding::Wrapped && !last_is_padding {
            row_end_x + WRAP_MARGIN
        } else {
            row_end_x
        };
        paint(left, right, background.color);
    }
}
