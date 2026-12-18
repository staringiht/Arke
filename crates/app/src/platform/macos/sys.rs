//! macOS answers for the system queries the UI and formatting layers make. The rest are the
//! portable stand-ins; in particular the language and font choices here replace the English,
//! Windows-font defaults with macOS's own.

pub(crate) use super::super::unported::sys::*;
pub(crate) use arke_platform::macos::{text_locale, ui_locale, user_locale_name};

/// The Chinese font macOS uses for the interface, matched to the script the interface is in.
fn chinese_ui_font(locale: &str, regional: &str) -> Option<&'static str> {
    match locale {
        "zh-CN" => Some("PingFang SC"),
        "zh-TW" => {
            let regional = regional.to_ascii_lowercase();
            if regional.starts_with("zh_hk") || regional.starts_with("zh_mo") {
                Some("PingFang HK")
            } else {
                Some("PingFang TC")
            }
        }
        _ => None,
    }
}

/// Fonts for characters the interface font doesn't carry, in order. A Latin interface uses
/// Helvetica Neue for its own text; Chinese in files, paths and search results falls through to
/// PingFang. Menlo (the monospace font) has no CJK glyphs at all, so previews and details need the
/// same fallbacks explicitly. CoreText uses the first installed family that has each glyph.
fn cjk_fallbacks(chinese: Option<&'static str>) -> Vec<String> {
    let mut families: Vec<&'static str> = Vec::new();
    if let Some(family) = chinese {
        families.push(family);
    }
    families.extend([
        "PingFang SC",
        "PingFang TC",
        "PingFang HK",
        "Hiragino Sans GB",
        "Heiti SC",
        "Apple Color Emoji",
    ]);
    let mut seen = std::collections::HashSet::new();
    families
        .into_iter()
        .filter(|family| seen.insert(*family))
        .map(str::to_owned)
        .collect()
}

/// Picks the interface and monospace fonts and their fallbacks before the first window is laid
/// out, and again when the interface language changes. Called at startup and from
/// [`apply_language`](crate::follow_settings::apply_language).
pub(crate) fn refresh_ui_settings() {
    let locale = ui_locale();
    let regional = user_locale_name();
    let chinese = chinese_ui_font(&locale, &regional);
    let ui = chinese.unwrap_or("Helvetica Neue");
    let mono = "Menlo";
    let fallbacks = cjk_fallbacks(chinese);
    let ui_changed = crate::theme::set_system_fonts(Some(ui), Some(mono));
    let fallbacks_changed = crate::theme::set_system_fallbacks(
        Some(gpui::FontFallbacks::from_fonts(fallbacks.clone())),
        Some(gpui::FontFallbacks::from_fonts(fallbacks)),
    );
    if ui_changed || fallbacks_changed {
        log::info!("macOS fonts: {ui}, {mono} (UI locale {locale}, regional locale {regional})");
    }
}

/// macOS has no system accessibility setting that Arke mirrors here (high contrast, animation
/// duration). A window gaining focus calls this, so it is deliberately free of idle work.
pub(crate) fn sync_ui_settings(_cx: &mut gpui::App) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_locales_get_their_regional_font() {
        assert_eq!(chinese_ui_font("zh-CN", "zh_CN"), Some("PingFang SC"));
        assert_eq!(chinese_ui_font("zh-TW", "zh_TW"), Some("PingFang TC"));
        assert_eq!(chinese_ui_font("zh-TW", "zh_HK"), Some("PingFang HK"));
        assert_eq!(chinese_ui_font("en", "zh_CN"), None);
        assert_eq!(chinese_ui_font("ja", "ja_JP"), None);
    }

    #[test]
    fn fallbacks_put_the_ui_script_first_without_duplicates() {
        let simplified = cjk_fallbacks(Some("PingFang SC"));
        assert_eq!(simplified[0], "PingFang SC");
        assert_eq!(
            simplified
                .iter()
                .filter(|name| *name == "PingFang SC")
                .count(),
            1
        );
        assert!(simplified.contains(&"Hiragino Sans GB".to_owned()));
        assert!(simplified.contains(&"Apple Color Emoji".to_owned()));
        let traditional = cjk_fallbacks(Some("PingFang TC"));
        assert_eq!(traditional[0], "PingFang TC");
        assert_eq!(cjk_fallbacks(None)[0], "PingFang SC");
    }
}
