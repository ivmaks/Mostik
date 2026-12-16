//! Spelling dictionaries Mostik carries on Linux (#50). WebKitGTK checks spelling through enchant,
//! which finds hunspell dictionaries only where the system has put them, and many systems have none
//! for Russian or English. The Linux binary holds `ru_RU` and `en_US` (see `dictionaries/README.md`),
//! writes them to the app data folder at start and adds that folder in front of `XDG_DATA_DIRS`:
//! enchant looks for dictionaries in `<dir>/hunspell` of each of those, the system's included.
//! The user's own enchant folder (`~/.config/enchant`, with the words learned with "Learn
//! Spelling" and any dictionaries put there) stays in use: `ENCHANT_CONFIG_DIR` would replace it.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

/// The dictionaries with their licenses and the note on where they come from, by their path in the
/// enchant folder: the licenses ask for their notices to go with every copy.
const FILES: [(&str, &[u8]); 7] = [
    ("hunspell/en_US.aff", include_bytes!("../dictionaries/en_US.aff")),
    ("hunspell/en_US.dic", include_bytes!("../dictionaries/en_US.dic")),
    (
        "hunspell/LICENSE-en_US",
        include_bytes!("../dictionaries/LICENSE-en_US"),
    ),
    ("hunspell/ru_RU.aff", include_bytes!("../dictionaries/ru_RU.aff")),
    ("hunspell/ru_RU.dic", include_bytes!("../dictionaries/ru_RU.dic")),
    (
        "hunspell/LICENSE-ru_RU",
        include_bytes!("../dictionaries/LICENSE-ru_RU"),
    ),
    (
        "hunspell/README-dictionaries.md",
        include_bytes!("../dictionaries/README.md"),
    ),
];

/// `identifier` in tauri.conf.json: the app data folder is named after it. Tauri does not run yet
/// when the dictionaries are written.
const IDENTIFIER: &str = "dev.mostik.client";

const ENV: &str = "XDG_DATA_DIRS";

/// The dictionaries' folder in the app data folder, where Tauri keeps it: `$XDG_DATA_HOME` or
/// `~/.local/share`.
fn spelling_dir() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
    Some(data.join(IDENTIFIER).join("spelling"))
}

/// Writes the dictionaries and shows them to enchant. To be called first in `main`, while the
/// process has one thread: it sets an environment variable, before GLib reads it once for good.
pub fn install() {
    quiet_missing_providers();
    let Some(dir) = spelling_dir() else {
        return;
    };
    if let Err(e) = write_files(&dir) {
        eprintln!("spelling dictionaries not written to {}: {e}", dir.display());
        return;
    }
    let dirs = data_dirs(&dir, std::env::var_os(ENV).as_deref());
    // SAFETY: `main` calls this before it starts Tauri, so no other thread reads the environment.
    unsafe { std::env::set_var(ENV, dirs) };
}

/// Enchant loads every provider in its folder, and a distribution may ship one whose library is
/// not installed (Arch: aspell, hspell, nuspell, voikko). Each then warns on every start, though
/// hunspell checks spelling as before: those warnings are dropped, any other goes out as it was.
fn quiet_missing_providers() {
    use gtk::glib;
    glib::log_set_handler(
        Some("libenchant"),
        glib::LogLevels::LEVEL_WARNING,
        false,
        false,
        |domain, level, message| {
            if !message.contains("Error loading plugin") {
                glib::log_default_handler(domain, level, Some(message));
            }
        },
    );
}

/// `XDG_DATA_DIRS` with `ours` in front; unset or empty, it means `/usr/local/share:/usr/share`.
/// Already there (an AppImage restarted after an update inherits it), it stays as it is.
fn data_dirs(ours: &Path, current: Option<&OsStr>) -> OsString {
    let current = current
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| OsStr::new("/usr/local/share:/usr/share"));
    if std::env::split_paths(current).any(|dir| dir == ours) {
        return current.to_owned();
    }
    let mut dirs = ours.as_os_str().to_owned();
    dirs.push(":");
    dirs.push(current);
    dirs
}

/// Writes each file that is missing or differs from the one Mostik carries, through a temporary
/// file of this process's own, so neither a copy cut short nor two Mostiks starting at once leave
/// a broken file.
fn write_files(dir: &Path) -> io::Result<()> {
    for (name, bytes) in FILES {
        let path = dir.join(name);
        let same = std::fs::metadata(&path).is_ok_and(|m| m.len() == bytes.len() as u64)
            && std::fs::read(&path).is_ok_and(|have| have == bytes);
        if same {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let part = path.with_file_name(format!("{file}.{}.part", std::process::id()));
        std::fs::write(&part, bytes)?;
        std::fs::rename(&part, &path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_folder_is_tauris() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"], IDENTIFIER);
    }

    #[test]
    fn the_dictionaries_go_in_front_of_the_data_dirs() {
        let ours = Path::new("/home/u/.local/share/dev.mostik.client/spelling");
        let dirs = |current: Option<&str>| data_dirs(ours, current.map(OsStr::new)).into_string().unwrap();
        let mine = "/home/u/.local/share/dev.mostik.client/spelling";
        assert_eq!(dirs(None), format!("{mine}:/usr/local/share:/usr/share"));
        assert_eq!(dirs(Some("")), format!("{mine}:/usr/local/share:/usr/share"));
        assert_eq!(
            dirs(Some("/opt/share:/usr/share")),
            format!("{mine}:/opt/share:/usr/share")
        );
        let already = format!("/tmp/.mount_x/usr/share:{mine}:/usr/share");
        assert_eq!(dirs(Some(&already)), already);
    }

    #[test]
    fn dictionaries_are_written_once_and_put_right() {
        let dir = std::env::temp_dir().join(format!("mostik-spelling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_files(&dir).unwrap();
        let aff = dir.join("hunspell/ru_RU.aff");
        assert_eq!(std::fs::read(&aff).unwrap(), FILES[3].1);
        assert!(
            std::fs::read_to_string(dir.join("hunspell/en_US.aff"))
                .unwrap()
                .starts_with("SET UTF-8")
        );
        // A damaged copy is written again; an intact one stays as it is.
        std::fs::write(&aff, b"broken").unwrap();
        let dic = dir.join("hunspell/en_US.dic");
        let before = std::fs::metadata(&dic).unwrap().modified().unwrap();
        write_files(&dir).unwrap();
        assert_eq!(std::fs::read(&aff).unwrap(), FILES[3].1);
        assert_eq!(std::fs::metadata(&dic).unwrap().modified().unwrap(), before);
        let leftovers = std::fs::read_dir(dir.join("hunspell"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".part"))
            .count();
        assert_eq!(leftovers, 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
