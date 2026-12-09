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

/// `text` in the chosen language.
pub fn tr(text: &str) -> &str {
    lookup(LANGUAGES[current()].2, text)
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
}
