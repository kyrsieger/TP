use super::*;

#[test]
fn ordinary_capacity_supports_import_headroom_above_500() {
    let mut config = Settings::default();
    for limit in [1, 500, 700, 65_636, u32::MAX] {
        config.max_ordinary = limit;
        config.validate().unwrap();
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.max_ordinary, limit);
    }
    config.max_ordinary = 0;
    assert!(config.validate().is_err());
}

#[test]
fn fonts_default_for_old_settings_and_validate_family_names() {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    value.as_object_mut().unwrap().remove("fontFamily");
    value.as_object_mut().unwrap().remove("fontStyle");
    value["maxOrdinary"] = 100.into();
    let mut config: Settings = serde_json::from_value(value).unwrap();
    assert!(config.font_family.is_empty());
    assert_eq!(config.font_style.name, "Regular");
    assert_eq!(config.font_style.weight, 400);
    assert_eq!(config.max_ordinary, 100);
    for family in [
        "",
        "Segoe UI",
        "微软雅黑",
        "PingFang SC",
        "Font with \"quotes\"",
    ] {
        config.font_family = family.into();
        assert!(config.validate().is_ok());
    }
    for family in ["bad\nfont".to_owned(), "a".repeat(257)] {
        config.font_family = family;
        assert!(config.validate().is_err());
    }
    config.font_family = "微软雅黑".into();
    config.font_style.name = "Light".into();
    config.font_style.family = "微软雅黑 Light".into();
    config.font_style.weight = 290;
    assert!(config.validate().is_ok());
    config.font_style.weight = 0;
    assert!(config.validate().is_err());
    config.font_style.weight = 400;
    config.font_style.style = "unexpected".into();
    assert!(config.validate().is_err());
}

#[test]
fn type_filter_retention_defaults_on_for_older_settings_and_round_trips() {
    let mut config = Settings::default();
    assert!(config.retain_type_filter);
    config.max_ordinary = 100;
    config.retain_search_input = false;
    let mut value = serde_json::to_value(&config).unwrap();
    value.as_object_mut().unwrap().remove("retainTypeFilter");
    let restored: Settings = serde_json::from_value(value).unwrap();
    assert!(restored.retain_type_filter);
    assert_eq!(restored.max_ordinary, 100);
    assert!(!restored.retain_search_input);
    for enabled in [true, false] {
        config.retain_type_filter = enabled;
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["retainTypeFilter"], enabled);
        let restored: Settings = serde_json::from_value(value).unwrap();
        assert_eq!(restored.retain_type_filter, enabled);
        assert!(restored.validate().is_ok());
    }
}

#[test]
fn plain_text_paste_defaults_off_for_old_settings_and_round_trips() {
    let mut config = Settings::default();
    assert!(!config.paste_as_plain_text);
    config.remove_trailing_newlines = false;
    let mut legacy = serde_json::to_value(&config).unwrap();
    legacy.as_object_mut().unwrap().remove("pasteAsPlainText");
    let restored: Settings = serde_json::from_value(legacy).unwrap();
    assert!(!restored.paste_as_plain_text);
    assert!(!restored.remove_trailing_newlines);

    for enabled in [true, false] {
        config.paste_as_plain_text = enabled;
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["pasteAsPlainText"], enabled);
        let restored: Settings = serde_json::from_value(value).unwrap();
        assert_eq!(restored.paste_as_plain_text, enabled);
        assert!(!restored.remove_trailing_newlines);
        assert!(restored.validate().is_ok());
    }
}

#[test]
fn old_background_residency_is_ignored_without_resetting_preferences() {
    let config = Settings {
        max_ordinary: 100,
        retain_search_input: false,
        ..Settings::default()
    };
    let current = serde_json::to_value(&config).unwrap();
    for enabled in [true, false] {
        let mut legacy = current.clone();
        legacy["backgroundResident"] = enabled.into();
        let restored: Settings = serde_json::from_value(legacy).unwrap();
        let saved = serde_json::to_value(restored).unwrap();
        assert!(saved.get("backgroundResident").is_none());
        assert_eq!(saved, current);
    }
}

#[test]
fn old_or_unknown_themes_keep_other_preferences_and_default_to_indigo() {
    let mut config = Settings::default();
    config.max_ordinary = 100;
    config.retain_search_input = false;
    let mut value = serde_json::to_value(&config).unwrap();
    value.as_object_mut().unwrap().remove("theme");
    let restored: Settings = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(restored.theme, "indigo");
    assert_eq!(restored.max_ordinary, 100);
    assert!(!restored.retain_search_input);
    value["theme"] = "future-theme".into();
    assert_eq!(
        serde_json::from_value::<Settings>(value).unwrap().theme,
        "indigo"
    );
    for theme in THEMES {
        config.theme = theme.into();
        assert!(config.validate().is_ok());
    }
    config.theme = "invalid".into();
    assert!(config.validate().is_err());
}

#[test]
fn rename_shortcut_defaults_and_rejects_invalid_or_conflicting_keys() {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    value.as_object_mut().unwrap().remove("renameShortcut");
    let restored: Settings = serde_json::from_value(value).unwrap();
    assert_eq!(restored.rename_shortcut, "F2");
    let mut config = Settings::default();
    for shortcut in ["", "F2", "F24", "Shift+F3", "Control+Shift+R", "Super+R"] {
        config.rename_shortcut = shortcut.into();
        assert!(config.validate().is_ok(), "{shortcut}");
    }
    for shortcut in [
        "F0",
        "F25",
        "F02",
        "A",
        "Enter",
        "Control+D",
        "Control+1",
        "Alt+Control+R",
        "Control+Control+R",
    ] {
        config.rename_shortcut = shortcut.into();
        assert!(config.validate().is_err(), "{shortcut}");
    }
    config.shortcut = "Control+Shift+R".into();
    config.rename_shortcut = config.shortcut.clone();
    assert!(config.validate().is_err());
}

#[test]
fn older_settings_show_taskbar_icon_without_resetting_preferences() {
    let mut config = Settings::default();
    config.max_ordinary = 100;
    config.shortcut = "Control+Shift+V".into();
    config.retain_search_input = false;
    let mut value = serde_json::to_value(config).unwrap();
    value.as_object_mut().unwrap().remove("showTaskbarIcon");
    let restored: Settings = serde_json::from_value(value).unwrap();
    assert!(restored.show_taskbar_icon);
    assert_eq!(restored.max_ordinary, 100);
    assert_eq!(restored.shortcut, "Control+Shift+V");
    assert!(!restored.retain_search_input);
}

#[test]
fn taskbar_icon_setting_round_trips_both_values() {
    assert!(Settings::default().show_taskbar_icon);
    for show in [true, false] {
        let mut config = Settings::default();
        config.show_taskbar_icon = show;
        let value = serde_json::to_value(config).unwrap();
        assert_eq!(value["showTaskbarIcon"], show);
        let restored: Settings = serde_json::from_value(value).unwrap();
        assert_eq!(restored.show_taskbar_icon, show);
        assert!(restored.validate().is_ok());
    }
}

#[test]
fn older_settings_default_to_not_pinned() {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    value.as_object_mut().unwrap().remove("alwaysOnTop");
    let restored: Settings = serde_json::from_value(value).unwrap();
    assert!(!restored.always_on_top);
}

#[test]
fn older_settings_default_to_retaining_search_without_resetting_preferences() {
    let mut config = Settings::default();
    config.max_ordinary = 100;
    config.shortcut = "Control+Shift+V".into();
    let mut value = serde_json::to_value(config).unwrap();
    value.as_object_mut().unwrap().remove("retainSearchInput");
    let restored: Settings = serde_json::from_value(value).unwrap();
    assert!(restored.retain_search_input);
    assert_eq!(restored.max_ordinary, 100);
    assert_eq!(restored.shortcut, "Control+Shift+V");
}

#[test]
fn search_retention_setting_round_trips_both_values() {
    assert!(Settings::default().retain_search_input);
    for retain in [true, false] {
        let mut config = Settings::default();
        config.retain_search_input = retain;
        let value = serde_json::to_value(config).unwrap();
        assert_eq!(value["retainSearchInput"], retain);
        let restored: Settings = serde_json::from_value(value).unwrap();
        assert_eq!(restored.retain_search_input, retain);
        assert!(restored.validate().is_ok());
    }
}

#[test]
fn font_size_defaults_validates_and_round_trips() {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    value.as_object_mut().unwrap().remove("fontSize");
    let mut config: Settings = serde_json::from_value(value).unwrap();
    assert_eq!(config.font_size, 14);
    for size in [10, 13, 14, 16, 20] {
        config.font_size = size;
        assert!(config.validate().is_ok());
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.font_size, size);
    }
    for size in [0, 9, 21] {
        config.font_size = size;
        assert!(config.validate().is_err());
    }
}

#[test]
fn language_defaults_to_system_and_validates_explicit_choices() {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    value.as_object_mut().unwrap().remove("language");
    let mut config: Settings = serde_json::from_value(value).unwrap();
    assert_eq!(config.language, "system");
    for language in ["system", "zh-CN", "en"] {
        config.language = language.into();
        assert!(config.validate().is_ok());
        let restored: Settings =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(restored.language, language);
    }
    for language in ["", "zh", "fr", "EN"] {
        config.language = language.into();
        assert!(config.validate().is_err());
    }
}
