//! Browsing keeps the original record order supplied by storage.
use crate::records::{FileItem, Record};
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSession {
    pub view: String,
    pub kind_filter: String,
    pub search: String,
}

impl Default for PanelSession {
    fn default() -> Self {
        Self {
            view: "default".into(),
            kind_filter: "all".into(),
            search: String::new(),
        }
    }
}

impl PanelSession {
    /// Clear only the browsing fields whose retention options are disabled.
    pub fn clear_hidden(&mut self, retain_search: bool, retain_filter: bool) {
        if !retain_search {
            self.search.clear();
        }
        if !retain_filter {
            self.kind_filter = "all".into();
        }
    }
    pub fn filtered<'a>(&self, records: &'a [Record]) -> Vec<&'a Record> {
        let needle = self.search.to_lowercase();
        records
            .iter()
            .filter(|record| {
                if self.view == "favorite" && !record.favorite {
                    return false;
                }
                if let Some(group) = self.view.strip_prefix("group:") {
                    if group
                        .parse::<i64>()
                        .ok()
                        .is_none_or(|id| record.group_id != Some(id))
                    {
                        return false;
                    }
                }
                if self.view == "default"
                    && self.kind_filter != "all"
                    && record.kind != self.kind_filter
                {
                    return false;
                }
                let paths = record
                    .files
                    .iter()
                    .map(|file| file.original.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{} {} {}", record.title, record.body, paths)
                    .to_lowercase()
                    .contains(&needle)
            })
            .collect()
    }
}

/// Removes only trailing Unicode whitespace, without modifying persisted originals.
pub fn text_for_use(body: &str, remove_trailing: bool) -> &str {
    if remove_trailing {
        body.trim_end_matches(char::is_whitespace)
    } else {
        body
    }
}

pub fn first_line_text(body: &str) -> String {
    let mut lines = body.split(['\r', '\n']);
    let first = lines.next().unwrap_or_default();
    let has_more = lines.any(|line| !line.trim().is_empty());
    match (first.is_empty(), has_more) {
        (true, true) => "...".into(),
        (true, false) => crate::i18n::choose("空文本", "Empty text").into(),
        (false, true) => format!("{first} ..."),
        (false, false) => first.into(),
    }
}

/// List summaries never replace originals used by search or clipboard writeback.
pub fn record_list_text(record: &Record, search: &str, remove_trailing: bool) -> String {
    if !record.files.is_empty() {
        return file_list_text(&record.files, "").0;
    }
    let body = text_for_use(&record.body, remove_trailing);
    if !search.is_empty() && body.to_lowercase().contains(&search.to_lowercase()) {
        body.to_owned()
    } else {
        first_line_text(body)
    }
}

fn list_name(path: &str) -> &str {
    // A backslash is valid in a macOS filename. Imported paths may be Windows UNC.
    let separators: &[char] = if path.starts_with('/') && !path.starts_with("//") {
        &['/']
    } else {
        &['/', '\\']
    };
    let trimmed = path.trim_end_matches(separators);
    if trimmed.is_empty() || (trimmed.len() == 2 && trimmed.ends_with(':') && trimmed != path) {
        return path;
    }
    trimmed.rsplit(separators).next().unwrap_or(trimmed)
}

/// Only visible names contribute highlight offsets, even for directory searches.
pub fn file_list_text(files: &[FileItem], search: &str) -> (String, Vec<Range<usize>>) {
    let mut text = match files {
        [file] if file.original.is_empty() => crate::i18n::choose("文件", "File").into(),
        [] | [_] => String::new(),
        _ => crate::format_message!("{} 个文件 · ", "{} files · ", files.len()),
    };
    let mut matches = Vec::new();
    let separator = crate::i18n::choose("、", ", ");
    for (index, file) in files.iter().enumerate() {
        if index > 0 {
            text.push_str(separator);
        }
        let offset = text.len();
        let name = list_name(&file.original);
        text.push_str(name);
        matches.extend(
            crate::search_highlight::ranges(name, search)
                .into_iter()
                .map(|range| offset + range.start..offset + range.end),
        );
    }
    (text, matches)
}

#[cfg(test)]
mod tests {
    #[test]
    fn hidden_retention_choices_are_independent_and_preserve_the_view() {
        for search in [false, true] {
            for filter in [false, true] {
                let mut session = super::PanelSession {
                    view: "group:42".into(),
                    search: "query".into(),
                    kind_filter: "image".into(),
                };
                session.clear_hidden(search, filter);
                assert_eq!(session.search, if search { "query" } else { "" });
                assert_eq!(session.kind_filter, if filter { "image" } else { "all" });
                assert_eq!(session.view, "group:42");
                session.clear_hidden(search, filter);
                assert_eq!(session.search, if search { "query" } else { "" });
            }
        }
    }
    use super::*;
    use crate::records::FileItem;

    fn record(id: &str, kind: &str) -> Record {
        Record {
            rich_styles: None,
            id: id.into(),
            kind: kind.into(),
            body: "正文".into(),
            title: String::new(),
            files: vec![],
            favorite: false,
            pinned_at: None,
            group_id: None,
            used_at: 0,
            created_at: None,
            expires_at: None,
            storage_mode: String::new(),
            status: "ready".into(),
            preview: false,
            asset_path: None,
        }
    }

    #[test]
    fn type_filter_only_applies_to_default_view() {
        let mut image = record("image", "image");
        image.favorite = true;
        image.group_id = Some(7);
        let records = vec![record("text", "text"), image];
        let mut session = PanelSession {
            kind_filter: "text".into(),
            ..Default::default()
        };
        assert_eq!(session.filtered(&records)[0].id, "text");
        session.view = "favorite".into();
        assert_eq!(session.filtered(&records)[0].id, "image");
        session.view = "group:7".into();
        assert_eq!(session.filtered(&records)[0].id, "image");
        session.view = "group:invalid".into();
        assert!(session.filtered(&records).is_empty());
    }

    #[test]
    fn searches_original_title_body_and_paths_without_reordering() {
        let mut first = record("first", "file");
        first.title = "项目 Project".into();
        first.files.push(FileItem {
            original: "C:\\Work\\计划.PDF".into(),
            stored: None,
            is_directory: false,
        });
        let mut second = record("second", "text");
        second.body = "PROJECT 正文".into();
        let records = vec![first, second];
        let mut session = PanelSession {
            search: "project".into(),
            ..Default::default()
        };
        assert_eq!(
            session
                .filtered(&records)
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        session.search = "计划.pdf".into();
        assert_eq!(session.filtered(&records)[0].id, "first");
    }

    #[test]
    fn trailing_cleanup_preserves_indentation_internal_lines_and_zero_width_space() {
        let original = "  缩进\n正文\u{200b}\u{00a0}\t\r\n";
        assert_eq!(text_for_use(original, true), "  缩进\n正文\u{200b}");
        assert_eq!(text_for_use(original, false), original);
    }

    #[test]
    fn list_text_retains_first_line_rules_and_shows_only_names() {
        assert_eq!(first_line_text("  first\r\nsecond"), "  first ...");
        assert_eq!(first_line_text("first\r\n \n"), "first");
        assert_eq!(first_line_text("\nsecond"), "...");
        let mut item = record("file", "file");
        item.files.push(FileItem {
            original: "C:\\Projects\\计划.pdf".into(),
            stored: None,
            is_directory: false,
        });
        item.title = "项目".into();
        for query in ["", "PROJECTS", "项目"] {
            assert_eq!(record_list_text(&item, query, true), "计划.pdf");
        }
        assert!(file_list_text(&item.files, "PROJECTS").1.is_empty());
        item.files.push(FileItem {
            original: "/Users/me/计划资料/".into(),
            stored: None,
            is_directory: true,
        });
        let (text, hits) = file_list_text(&item.files, "计划");
        assert!(text.starts_with('2') && text.ends_with("计划资料"));
        assert!(!text.contains(['/', '\\']));
        assert_eq!(hits.len(), 2);
        for hit in hits {
            assert_eq!(&text[hit], "计划");
        }
    }
}
