#[derive(Debug, PartialEq)]
pub(super) enum Style {
    Accent,
    Normal,
}

pub(super) fn style(pinned: bool, next_pinned: Option<bool>, hide_normal: bool) -> Option<Style> {
    match next_pinned {
        Some(false) if pinned => Some(Style::Accent),
        Some(_) if !hide_normal => Some(Style::Normal),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_boundary_survives_selection() {
        for hidden in [false, true] {
            assert_eq!(style(true, Some(false), hidden), Some(Style::Accent));
            for pinned in [false, true] {
                assert_eq!(style(pinned, None, hidden), None);
                assert_eq!(
                    style(pinned, Some(pinned), hidden),
                    (!hidden).then_some(Style::Normal)
                );
            }
        }
    }
}
