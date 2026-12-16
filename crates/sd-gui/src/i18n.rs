//! Minimal UI localisation: English + Persian for menus, page tabs, key
//! buttons and Settings section headings. Unknown keys/languages fall back
//! to English. Persian strings are stored in logical order; egui has no
//! bidi shaping, so RTL labels display left-to-right (see About).

/// Translate `key` into `lang` ("fa" for Persian, anything else English).
pub fn tr(lang: &str, key: &str) -> &'static str {
    if lang == "fa" {
        if let Some(s) = fa(key) {
            return s;
        }
    }
    en(key)
}

fn en(key: &str) -> &'static str {
    match key {
        "file" => "File",
        "tools" => "Tools",
        "settings" => "Settings",
        "help" => "Help",
        "main" => "Main",
        "translate_tab" => "Translate / Convert",
        "editor_tab" => "Subtitle Editor",
        "encoding_tab" => "Encoding Converter",
        "encoding" => "Encoding",
        "add_files" => "Add Files…",
        "add_folder" => "Add Folder…",
        "convert_all" => "Convert All",
        "clear" => "Clear",
        "search" => "Search",
        "find_best" => "★ Find Best Match",
        "find_best_all" => "★ Find Best for All",
        "download_best" => "Download Best",
        "download_selected" => "Download Selected",
        "save" => "Save",
        "translate" => "Translate",
        "general" => "General",
        "sites" => "Sites",
        "providers" => "Providers",
        "network" => "Network / Proxy",
        "translation" => "Translation",
        "about" => "About / limits",
        _ => "",
    }
}

fn fa(key: &str) -> Option<&'static str> {
    Some(match key {
        "file" => "پرونده",
        "tools" => "ابزارها",
        "settings" => "تنظیمات",
        "help" => "راهنما",
        "main" => "اصلی",
        "translate_tab" => "ترجمه / تبدیل",
        "editor_tab" => "ویرایشگر زیرنویس",
        "encoding_tab" => "مبدل کدگذاری",
        "encoding" => "کدگذاری",
        "add_files" => "افزودن پرونده‌ها…",
        "add_folder" => "افزودن پوشه…",
        "convert_all" => "تبدیل همه",
        "clear" => "پاک کردن",
        "search" => "جستجو",
        "find_best" => "★ یافتن بهترین تطابق",
        "find_best_all" => "★ یافتن بهترین برای همه",
        "download_best" => "دانلود بهترین",
        "download_selected" => "دانلود انتخاب‌شده‌ها",
        "save" => "ذخیره",
        "translate" => "ترجمه",
        "general" => "عمومی",
        "sites" => "سایت‌ها",
        "providers" => "ارائه‌دهندگان",
        "network" => "شبکه / پروکسی",
        "translation" => "ترجمه",
        "about" => "درباره / محدودیت‌ها",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tr_falls_back_to_english() {
        assert_eq!(tr("en", "file"), "File");
        assert_eq!(tr("fa", "file"), "پرونده");
        assert_eq!(tr("de", "search"), "Search");
        assert_eq!(tr("fa", "no-such-key"), "");
    }
}
