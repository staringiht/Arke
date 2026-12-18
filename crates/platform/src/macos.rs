//! macOS system preferences the app follows: the language of its own menus and text, and the
//! user's regional formats (dates, numbers, currency).
//!
//! Read from CoreFoundation rather than the environment because a window launched from Finder or
//! `open` does not inherit a shell's `LANG`. CoreFoundation is already linked through Application
//! Services; this stays independent of AppKit so it can be used from any Arke process.

use core_foundation::array::CFArray;
use core_foundation::base::{CFRelease, TCFType};
use core_foundation::string::CFString;
use core_foundation_sys::locale::{
    CFLocaleCopyCurrent, CFLocaleCopyPreferredLanguages, CFLocaleGetIdentifier,
};

use crate::locale::display_locale_for;

/// The UI locale: the explicit `ARKE_LANG` override, otherwise the best match for the user's
/// preferred languages. Falls back to English when none of them has a translation.
pub fn ui_locale() -> String {
    if let Ok(explicit) = std::env::var("ARKE_LANG")
        && !explicit.is_empty()
    {
        return explicit;
    }
    preferred_languages()
        .iter()
        .find_map(|tag| display_locale_for(tag))
        .unwrap_or("en")
        .to_owned()
}

/// The user's preferred interface languages, most preferred first (System Settings › General ›
/// Language & Region).
fn preferred_languages() -> Vec<String> {
    // CFLocaleCopyPreferredLanguages returns an owned array of borrowed CFString references.
    let array = unsafe { CFLocaleCopyPreferredLanguages() };
    if array.is_null() {
        return Vec::new();
    }
    let languages = unsafe { CFArray::<CFString>::wrap_under_create_rule(array) };
    languages
        .iter()
        .map(|language| language.to_string())
        .collect()
}

/// The user's regional locale identifier, such as `zh_CN` or `en_US` (System Settings › General ›
/// Language & Region › Region). Empty if the system has no answer; callers then use their default.
pub fn user_locale_name() -> String {
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return String::new();
        }
        let identifier = CFLocaleGetIdentifier(locale);
        let name = if identifier.is_null() {
            String::new()
        } else {
            CFString::wrap_under_get_rule(identifier).to_string()
        };
        CFRelease(locale.cast());
        name
    }
}

pub use crate::locale::text_locale;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_system_language_and_region() {
        // These are the answers macOS gives; a locked-down test runner still has a locale.
        let languages = preferred_languages();
        assert!(
            !languages.is_empty(),
            "CoreFoundation returned no preferred languages"
        );
        assert!(languages.iter().all(|tag| !tag.is_empty()), "{languages:?}");
        assert!(
            !user_locale_name().is_empty(),
            "CoreFoundation returned no regional locale"
        );
    }
}
