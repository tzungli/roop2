//! The interface language for text that the page cannot translate: the tray menu and native windows.
//! The page chooses the language (i18n.js) and reports it at every start and change.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use tauri::menu::MenuItem;
use tauri::Wry;

static ENGLISH: AtomicBool = AtomicBool::new(false);
static TRAY_ITEMS: OnceLock<[MenuItem<Wry>; 2]> = OnceLock::new();

/// The text in the interface language.
pub fn pick(chinese: &'static str, english: &'static str) -> &'static str {
    match ENGLISH.load(Ordering::Relaxed) {
        true => english,
        false => chinese,
    }
}

/// "Show" and "quit" of the tray menu.
pub fn tray_texts() -> [&'static str; 2] {
    [pick("顯示 rooPlayer", "Show rooPlayer"), pick("結束 rooPlayer", "Quit rooPlayer")]
}

/// Keeps the tray menu items, in the order of `tray_texts`, to change them with the language.
pub fn keep_tray_items(items: [MenuItem<Wry>; 2]) {
    let _ = TRAY_ITEMS.set(items);
    update_tray();
}

fn update_tray() {
    for (item, text) in TRAY_ITEMS.get().into_iter().flatten().zip(tray_texts()) {
        if let Err(e) = item.set_text(text) {
            tracing::warn!("Tray menu text not changed: {e}");
        }
    }
}

#[tauri::command]
pub fn ui_language_set(language: String) {
    ENGLISH.store(language == "en", Ordering::Relaxed);
    update_tray();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_text_follows_the_interface_language() {
        assert_eq!(tray_texts(), ["顯示 rooPlayer", "結束 rooPlayer"]);
        ui_language_set("en".to_string());
        assert_eq!(tray_texts(), ["Show rooPlayer", "Quit rooPlayer"]);
        ui_language_set("zh-TW".to_string());
        assert_eq!(pick("選擇快取資料夾", "Choose the cache folder"), "選擇快取資料夾");
    }
}
