//! Width-dependent excerpts around the first search hit, using the host's font measurements.
use std::ops::Range;

pub struct PreparedExcerpt {
    text: String,
    boundaries: Vec<usize>,
    hit: Option<Range<usize>>,
}

/// Find the largest fitting size by probing short candidates before larger ones.
/// The predicate must accept every smaller size when it accepts a given size.
pub fn largest_fitting(limit: usize, mut fits: impl FnMut(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, limit.min(1));
    while high < limit && fits(high) {
        low = high;
        high = high.saturating_mul(2).min(limit);
    }
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if fits(mid) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    low
}

impl PreparedExcerpt {
    pub fn new(text: String, query: &str) -> Self {
        let mut boundaries: Vec<_> = text.char_indices().map(|(offset, _)| offset).collect();
        boundaries.push(text.len());
        let hit = crate::search_highlight::ranges(&text, query)
            .into_iter()
            .next();
        Self {
            text,
            boundaries,
            hit,
        }
    }

    pub fn fit(&self, width: f32, mut measure: impl FnMut(&str) -> f32) -> String {
        let range = self.fit_range(width, |range, ellipses| {
            if ellipses {
                measure(&format_range(&self.text, range))
            } else {
                measure(&self.text[range])
            }
        });
        if width <= 0. && self.hit.is_some() {
            return String::new();
        }
        format_range(&self.text, range)
    }

    pub fn fit_range(
        &self,
        width: f32,
        measure: impl FnMut(Range<usize>, bool) -> f32,
    ) -> Range<usize> {
        let Some(hit) = &self.hit else {
            return 0..self.text.len();
        };
        if width <= 0. {
            return 0..0;
        }
        fit_range_around_hit(&self.boundaries, hit, width, measure)
    }
}

pub fn format_range(text: &str, range: Range<usize>) -> String {
    format!(
        "{}{}{}",
        if range.start > 0 { "…" } else { "" },
        &text[range.clone()],
        if range.end < text.len() { "…" } else { "" }
    )
}

/// Fit around a hit at character or grapheme boundaries, including room for ellipses.
/// The sorted boundaries include both zero and the byte length of the text. The
/// returned range always contains the hit, even when the hit itself is too wide.
/// The measurement callback receives a source byte range and whether to include
/// ellipses where it leaves out surrounding text.
pub fn fit_range_around_hit(
    boundaries: &[usize],
    hit: &Range<usize>,
    width: f32,
    mut measure: impl FnMut(Range<usize>, bool) -> f32,
) -> Range<usize> {
    let count = boundaries.len() - 1;
    let byte_range = |start, end| boundaries[start]..boundaries[end];
    // Probe short prefixes exponentially so narrow rows avoid shaping long text.
    if largest_fitting(count, |size| measure(0..boundaries[size], false) <= width) == count {
        return 0..boundaries[count];
    }

    let first = boundaries.partition_point(|&offset| offset <= hit.start) - 1;
    let last = boundaries.partition_point(|&offset| offset < hit.end);
    let preceding = largest_fitting(first, |size| {
        measure(byte_range(first - size, last), true) <= width
    });
    let mut start = if preceding == first {
        0
    } else {
        first
            - largest_fitting(first, |size| {
                measure(byte_range(first - size, first), false) <= width / 3.
            })
    };
    if measure(byte_range(start, last), true) > width {
        start = first - preceding;
    }
    let mut end = last
        + largest_fitting(count - last, |size| {
            measure(byte_range(start, last + size), true) <= width
        });
    start -= largest_fitting(start, |size| {
        measure(byte_range(start - size, end), true) <= width
    });
    end += largest_fitting(count - end, |size| {
        measure(byte_range(start, end + size), true) <= width
    });
    byte_range(start, end)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn width(text: &str) -> f32 {
        text.chars().count() as f32
    }
    #[test]
    fn fits_short_text_and_reveals_late_hit_without_splitting_unicode() {
        let short = PreparedExcerpt::new("中文😀hit".into(), "HIT");
        assert_eq!(short.fit(6., width), "中文😀hit");
        assert_eq!(short.fit(0., width), "");
        let long = PreparedExcerpt::new("abcdefghijklmnop😀TARGET后续文字".into(), "target");
        let result = long.fit(14., width);
        assert!(result.contains("TARGET"));
        assert!(width(&result) <= 14.);
        assert!(result.starts_with('…'));
        assert_eq!(
            PreparedExcerpt::new("İABC".into(), "i").fit(2., width),
            "İ…"
        );
        assert_eq!(
            PreparedExcerpt::new("unchanged".into(), "missing").fit(1., width),
            "unchanged"
        );
    }
    #[test]
    fn long_body_never_measures_a_large_candidate_for_a_narrow_row() {
        let text = format!("{}needle{}", "x".repeat(1_000_000), "z".repeat(1_000_000));
        let prepared = PreparedExcerpt::new(text, "needle");
        let mut largest_probe = 0;
        let result = prepared.fit(40., |s| {
            largest_probe = largest_probe.max(s.len());
            width(s)
        });
        assert!(result.contains("needle"));
        assert!(width(&result) <= 40.);
        assert!(largest_probe < 100);
    }
}
