//! Interface text in other languages. The English text is the key, so a
//! missing entry shows in English. Never used on user content, Luau or API
//! names. A new language is another table and a line in [`LANGUAGES`].

use std::sync::atomic::{AtomicUsize, Ordering};

type Table = &'static [(&'static str, &'static str)];

/// (code, name in that language, table)
pub const LANGUAGES: &[(&str, &str, Table)] = &[("en", "English", &[]), ("id", "Indonesia", ID)];

const ID: Table = &[
    ("Explorer", "Penjelajah"),
    ("Properties", "Properti"),
    ("Output", "Output"),
    ("Toolbox", "Kotak Alat"),
    ("Asset Manager", "Pengelola Aset"),
    ("Terrain Editor", "Editor Medan"),
    ("Avatar Settings", "Pengaturan Avatar"),
    ("File Sync", "Sinkron File"),
    ("Checking for updates…", "Memeriksa pembaruan…"),
    ("Verifying latest release & offline cache", "Memeriksa rilis terbaru dan cache offline"),
    ("Install the latest STUDIO MOBILE release now before opening.", "Pasang rilis STUDIO MOBILE terbaru sebelum membuka."),
    ("Update Now", "Perbarui"),
    ("Skip for Now", "Lewati Dulu"),
    ("Update ready to install", "Pembaruan siap dipasang"),
    ("Confirm the Android installer prompt to finish updating.", "Konfirmasi pemasang Android untuk menyelesaikan."),
    ("Open Installer", "Buka Pemasang"),
    ("Continue", "Lanjutkan"),
    ("Could not install update", "Pembaruan gagal dipasang"),
    ("Retry", "Ulangi"),
    ("Checking Roblox Studio assets…", "Memeriksa aset Roblox Studio…"),
    ("Preparing offline-ready Studio packages", "Menyiapkan paket untuk mode offline"),
    ("Home", "Beranda"),
    ("Model", "Model"),
    ("Avatar", "Avatar"),
    ("View", "Tampilan"),
    ("Test", "Uji"),
    ("Plugins", "Plugin"),
    ("Script", "Skrip"),
    ("Sign in", "Masuk"),
    ("Settings", "Pengaturan"),
    ("Search", "Cari"),
    ("Roblox account", "Akun Roblox"),
    ("New Experience", "Experience Baru"),
    ("Open from File...", "Buka dari File..."),
    ("Open Folder...", "Buka Folder..."),
    ("JUMP TO", "LOMPAT KE"),
    ("GROUPS", "GRUP"),
    ("Recent", "Terbaru"),
    ("Recent Files", "File Terbaru"),
    ("My Experiences", "Experience Saya"),
    ("Shared with Me", "Dibagikan ke Saya"),
    ("Refresh", "Muat Ulang"),
    ("Opening…", "Membuka…"),
    ("Open", "Buka"),
    ("Open by place ID or URL:", "Buka dengan ID place atau URL:"),
    ("Open a local copy", "Buka salinan lokal"),
    ("Copy place ID", "Salin ID place"),
    ("Remove from Recent", "Hapus dari Terbaru"),
    ("Places you open from Roblox show up here.", "Place yang kamu buka dari Roblox muncul di sini."),
    ("This account owns no experiences.", "Akun ini belum punya experience."),
    ("No experiences are shared with this account.", "Belum ada experience yang dibagikan ke akun ini."),
    ("This group has no experiences.", "Grup ini belum punya experience."),
    ("Open a Template", "Buka Template"),
    ("Reset", "Atur Ulang"),
    ("All", "Semua"),
    ("No Templates to display.", "Tidak ada template."),
    ("Rename", "Ganti Nama"),
    ("Hide", "Sembunyikan"),
    ("Show more", "Tampilkan lagi"),
    ("Checking with Roblox…", "Memeriksa ke Roblox…"),
    ("Offline", "Offline"),
    ("Not signed in", "Belum masuk"),
    ("Sign in to open your places", "Masuk untuk membuka place kamu"),
    ("Try again", "Coba lagi"),
    ("Add account", "Tambah akun"),
    ("Paste .ROBLOSECURITY cookie", "Tempel cookie .ROBLOSECURITY"),
    ("From a browser signed in to roblox.com", "Dari browser yang sudah masuk ke roblox.com"),
    ("Enter this code on Roblox", "Masukkan kode ini di Roblox"),
    ("Copy code", "Salin kode"),
    ("Open the page again", "Buka halaman lagi"),
    ("Sign in with your browser", "Masuk lewat browser"),
    ("Signing in…", "Sedang masuk…"),
    ("Signing in", "Sedang masuk"),
    ("Cancel", "Batal"),
    ("Remove", "Hapus"),
    ("Remove from this computer", "Hapus dari perangkat ini"),
    ("Sign out", "Keluar"),
    ("Check the session again", "Periksa sesi lagi"),
    ("Your Roblox session has expired. Sign in again.", "Sesi Roblox kamu sudah berakhir. Silakan masuk lagi."),
    ("Roblox refused this session. Sign in again from this device.", "Roblox menolak sesi ini. Masuk lagi dari perangkat ini."),
    ("Can't reach Roblox. Check your internet connection. Your session is kept.", "Tidak bisa terhubung ke Roblox. Periksa internet kamu. Sesi tetap disimpan."),
    ("Roblox is not responding properly right now. Your session is kept.", "Roblox sedang bermasalah. Sesi tetap disimpan."),
    ("Got an unreadable reply (a Wi-Fi login page?). Your session is kept.", "Balasan tidak terbaca (halaman login Wi-Fi?). Sesi tetap disimpan."),
    ("Roblox refused this session. Sign in again.", "Roblox menolak sesi ini. Silakan masuk lagi."),
];

static CURRENT: AtomicUsize = AtomicUsize::new(usize::MAX);

fn current() -> usize {
    let i = CURRENT.load(Ordering::Relaxed);
    if i != usize::MAX {
        return i;
    }
    let code = rustudio_core::rustudio_settings::language();
    let i = LANGUAGES.iter().position(|l| l.0 == code).unwrap_or(0);
    CURRENT.store(i, Ordering::Relaxed);
    i
}

fn lookup<'a>(table: Table, text: &'a str) -> &'a str {
    table.iter().find(|(en, _)| *en == text).map_or(text, |(_, t)| *t)
}

/// Strings extracted from the whole UI: "English<TAB>Indonesia" per line.
fn more_id() -> &'static std::collections::HashMap<&'static str, &'static str> {
    static MAP: std::sync::OnceLock<std::collections::HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        include_str!("i18n_id.tsv")
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .collect()
    })
}

/// The old project name in visible text becomes STUDIO MOBILE. Paths such as
/// `Download/Rustudio/...` and file names such as `rustudio.toml` are left alone.
fn rebrand(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("Rustudio") && !text.contains("rustudio") {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    let b = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let hit = rest.starts_with("Rustudio") || rest.starts_with("rustudio");
        if hit {
            let before = if i > 0 { b[i - 1] } else { b' ' };
            let after = b.get(i + 8).copied().unwrap_or(b' ');
            let in_path = before == b'/' || before == b'_' || after == b'/' || after == b'.' && b.get(i + 9).map_or(false, |c| c.is_ascii_lowercase()) || after == b'-' || after == b'_';
            if !in_path && !before.is_ascii_alphanumeric() {
                out.push_str("STUDIO MOBILE");
                i += 8;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    std::borrow::Cow::Owned(out)
}

/// Used by the UI toolkit for label, button and menu text. `None` = leave as is.
/// Never called for text boxes, so what people type (and scripts) stays untouched.
pub fn translate_widget_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.len() < 2 {
        return None;
    }
    let lead = &text[..text.len() - text.trim_start().len()];
    let trail = &text[text.trim_end().len()..];
    let branded = rebrand(trimmed);
    // Words that are also Roblox property or instance names (Explorer rows, the
    // Properties list). They must stay as Roblox spells them, so the automatic
    // pass skips them; interface labels with these words use `tr()` by hand.
    const KEEP: &[&str] = &[
        "Name", "Size", "Color", "Source", "Description", "Scale", "Mode", "Gravity", "Opacity", "Title",
        "Price", "Order", "Category", "Damping", "Stiffness", "Script", "Scripts", "Image", "Images",
        "Animations", "Audio", "Model", "Folder", "Service", "Server", "Tab", "Rig", "Info", "Error",
        "Default", "Group", "Tag", "Grid", "Value", "Result", "Target", "Filters", "Output", "Test",
        "Part", "Keyboard", "Pan", "Select", "Insert", "Find", "Strands", "Events", "Themes", "Template",
        "Camera", "Terrain", "Lighting", "Players", "Workspace", "Warn", "Auto", "Custom", "Required",
    ];
    let id = LANGUAGES[current()].0 == "id" && !KEEP.contains(&trimmed);
    let found = if id {
        let k: &str = &branded;
        more_id().get(k).copied().or_else(|| {
            let t = lookup(ID, k);
            (t != k).then_some(t)
        })
    } else {
        None
    };
    let body: &str = found.unwrap_or(&branded);
    if body == trimmed {
        return None;
    }
    Some(format!("{lead}{body}{trail}"))
}

/// `text` in the chosen language.
pub fn tr(text: &str) -> &str {
    let t = lookup(LANGUAGES[current()].2, text);
    if t != text {
        return t;
    }
    if LANGUAGES[current()].0 == "id" {
        return more_id().get(text).copied().unwrap_or(text);
    }
    text
}

pub fn language_name() -> &'static str {
    LANGUAGES[current()].1
}

/// Switches to the next language, at once, and remembers it.
pub fn next_language() {
    let i = (current() + 1) % LANGUAGES.len();
    CURRENT.store(i, Ordering::Relaxed);
    rustudio_core::rustudio_settings::set_language(LANGUAGES[i].0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_text_stays_english_and_entries_are_unique() {
        assert_eq!(lookup(ID, "Sign out"), "Keluar");
        assert_eq!(lookup(ID, "workspace.Part"), "workspace.Part");
        for (i, (en, t)) in ID.iter().enumerate() {
            assert!(!t.is_empty());
            assert!(!ID[i + 1..].iter().any(|(e, _)| e == en), "{en}");
        }
    }

    #[test]
    fn widget_text_translation_is_safe() {
        CURRENT.store(LANGUAGES.iter().position(|l| l.0 == "id").unwrap(), Ordering::Relaxed);
        // A sentence from the table is translated and keeps its spacing.
        assert_eq!(translate_widget_text(" Cancel ").as_deref(), Some(" Batal "));
        // Names that are also Roblox property / instance names stay as they are.
        assert_eq!(translate_widget_text("Name"), None);
        assert_eq!(translate_widget_text("Script"), None);
        // Unknown text (user content, Luau, API names) is untouched.
        assert_eq!(translate_widget_text("print('Cancel')"), None);
        assert_eq!(translate_widget_text("AnchorPoint"), None);
        // The old product name becomes STUDIO MOBILE, but paths and file names stay.
        assert_eq!(rebrand("Rustudio is ready"), "STUDIO MOBILE is ready");
        assert_eq!(rebrand("Download/Rustudio/Plugins/"), "Download/Rustudio/Plugins/");
        assert_eq!(rebrand("saved to rustudio.toml"), "saved to rustudio.toml");
        // English mode only rebrands.
        CURRENT.store(0, Ordering::Relaxed);
        assert_eq!(translate_widget_text("Cancel"), None);
        assert_eq!(translate_widget_text("Opening Rustudio…").as_deref(), Some("Opening STUDIO MOBILE…"));
        CURRENT.store(usize::MAX, Ordering::Relaxed);
    }

    #[test]
    fn translation_file_is_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for (n, l) in include_str!("i18n_id.tsv").lines().enumerate() {
            let (en, id) = l.split_once('\t').unwrap_or_else(|| panic!("line {} has no tab", n + 1));
            assert!(!en.is_empty() && !id.is_empty(), "line {} is empty", n + 1);
            assert!(seen.insert(en), "duplicate key on line {}: {en}", n + 1);
        }
        assert!(seen.len() > 800);
    }
}
