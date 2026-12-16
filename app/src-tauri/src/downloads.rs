//! Attachments saved to "Downloads".
//!
//! The file name comes from someone else's message, so it is made into one plain file name that
//! every supported system accepts as is: no path separators or drive prefixes (on Windows
//! `C:x.dll` would leave "Downloads" for the current directory of drive C), no NTFS stream
//! (`a.txt:b`), no characters Windows refuses, no device names (`CON`, `NUL.txt`) and no dots or
//! spaces at the end, which Windows silently drops. The same rules apply everywhere, so a name
//! looks the same on every system.

use std::path::{Component, Path, PathBuf};

/// Characters Windows does not allow in file names, besides the control characters.
const FORBIDDEN: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Windows device names: with any extension (`NUL.txt`) they still mean the device.
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
    "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
    "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Longest name kept, in bytes: file systems allow 255, and a copy gets ` (n)` added.
const MAX_LEN: usize = 200;

/// The longest extension kept apart when a name is shortened or numbered.
const MAX_EXT: usize = 16;

/// The name to save an attachment under: one plain file name, see the module docs. Bidi controls
/// go too: `invoice<U+202E>fdp.exe` would show in the file manager as `invoiceexe.pdf` (#42).
pub fn safe_name(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if c.is_control() || FORBIDDEN.contains(&c) || mostik_core::is_bidi_control(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut safe = replaced.trim().trim_end_matches(['.', ' ']).to_owned();
    // A leading dot hides the file on Linux and macOS.
    if safe.is_empty() || safe.starts_with('.') {
        safe.insert_str(0, "file");
    }
    let device = safe.split('.').next().unwrap_or_default().trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(device)) {
        safe.insert(0, '_');
    }
    shorten(&safe)
}

/// Name and extension (with its dot): numbered copies go between them.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= MAX_EXT => name.split_at(i),
        _ => (name, ""),
    }
}

/// Cuts a long name down to [`MAX_LEN`] bytes, keeping the extension.
fn shorten(name: &str) -> String {
    if name.len() <= MAX_LEN {
        return name.to_owned();
    }
    let (stem, ext) = split_ext(name);
    let mut end = MAX_LEN - ext.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ext}", stem[..end].trim_end_matches(['.', ' ']))
}

pub struct Staged {
    path: tempfile::TempPath,
    #[cfg(unix)]
    _private: tempfile::TempDir,
}

/// Opens a temporary file on the same filesystem as its eventual name.
pub fn stage(dir: &Path) -> std::io::Result<(std::fs::File, Staged)> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".mostik-download-");
    // A private directory keeps the unfinished file private while the file itself receives
    // the same mode (including umask and inherited ACLs) as a normal saved attachment.
    #[cfg(unix)]
    let private = {
        use std::os::unix::fs::PermissionsExt;
        builder
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(dir)?
    };
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
        private.path()
    };
    let staged = builder.tempfile_in(dir)?;
    #[cfg(windows)]
    hide_staging_file(staged.path())?;
    let (file, path) = staged.into_parts();
    Ok((
        file,
        Staged {
            path,
            #[cfg(unix)]
            _private: private,
        },
    ))
}

#[cfg(windows)]
fn hide_staging_file(path: &Path) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_TEMPORARY, SetFileAttributesW};
    use windows::core::HSTRING;

    let path = HSTRING::from(path.as_os_str());
    // SAFETY: path is a NUL-terminated Windows string that lives through the call.
    unsafe { SetFileAttributesW(&path, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_TEMPORARY) }
        .map_err(std::io::Error::other)
}

/// Marks a complete attachment and publishes it without replacing anything already there.
pub fn publish(staged: Staged, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    mark_from_internet(&staged.path)?;
    publish_marked(staged, dir, name)
}

fn publish_marked(mut staged: Staged, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    inside(dir, name)?;
    let (stem, ext) = split_ext(name);
    for n in 0..10_000 {
        let candidate = if n == 0 {
            name.to_owned()
        } else {
            format!("{stem} ({n}){ext}")
        };
        let path = inside(dir, &candidate)?;
        match staged.path.persist_noclobber(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => staged.path = e.path,
            Err(e) => return Err(e.error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many files with this name",
    ))
}

/// `dir/name`, refused unless `name` is one plain component, so the file lands right in `dir`.
fn inside(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let mut parts = Path::new(name).components();
    let plain = matches!((parts.next(), parts.next()), (Some(Component::Normal(n)), None) if n == name);
    let path = dir.join(name);
    if plain && path.parent() == Some(dir) {
        Ok(path)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("not a plain file name: {name}"),
        ))
    }
}

/// Marks a saved file as downloaded from the internet (the `Zone.Identifier` stream browsers
/// write), so Windows warns before running a program or script from it and Office opens it in
/// Protected View. Volumes without named streams save the file without the mark.
#[cfg(windows)]
fn mark_from_internet(path: &Path) -> std::io::Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    match std::fs::write(&stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
        Err(_) if matches!(supports_named_streams(path), Ok(false)) => {
            eprintln!("download: the destination volume has no named streams");
            Ok(())
        }
        result => result,
    }
}

#[cfg(windows)]
fn supports_named_streams(path: &Path) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
    use windows::Win32::System::SystemServices::FILE_NAMED_STREAMS;

    let file = std::fs::File::open(path)?;
    let mut flags = 0;
    // SAFETY: the file handle and the writable flags variable live through the call.
    unsafe { GetVolumeInformationByHandleW(HANDLE(file.as_raw_handle()), None, None, None, Some(&mut flags), None) }
        .map_err(std::io::Error::other)?;
    Ok(flags & FILE_NAMED_STREAMS != 0)
}

/// Marks a saved file as downloaded from the internet (the `com.apple.quarantine` attribute
/// browsers set), so Gatekeeper checks a program or script before it runs from it.
#[cfg(target_os = "macos")]
fn mark_from_internet(path: &Path) -> std::io::Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let marked = std::process::Command::new("xattr")
        .args(["-w", "com.apple.quarantine", &format!("0081;{now:x};Mostik;")])
        .arg(path)
        .status()?;
    if marked.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("could not quarantine the downloaded file"))
    }
}

/// Linux has no common mark for downloaded files: what runs is up to its execute bit, which a
/// saved file does not get.
#[cfg(not(any(windows, target_os = "macos")))]
fn mark_from_internet(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Shows a saved file in its folder, selected, as Slack does, instead of opening it: an attachment
/// comes from someone else, and opening `invoice.pdf.exe` would run it.
#[cfg(windows)]
pub fn reveal(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // As one raw argument: explorer wants the quotes around the path only, after the comma.
    // The name has no quotes (see `safe_name`).
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn()
        .map(drop)
        .map_err(|e| format!("could not show the file: {e}"))
}

/// Shows a saved file in Finder, selected.
#[cfg(target_os = "macos")]
pub fn reveal(path: &Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map(crate::backend::files::reap)
        .map_err(|e| format!("could not show the file: {e}"))
}

/// Shows a saved file in the file manager, selected (`org.freedesktop.FileManager1`, which
/// Nautilus, Dolphin, Nemo and Thunar provide); without it, opens its folder.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn reveal(path: &Path) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut shown = Command::new("gdbus");
    shown
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("['{}']", file_uri(path)))
        .arg("")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::appimage::outside(&mut shown);
    if shown.status().is_ok_and(|s| s.success()) {
        return Ok(());
    }
    let mut folder = Command::new("xdg-open");
    folder.arg(path.parent().unwrap_or(path));
    crate::appimage::outside(&mut folder);
    folder
        .spawn()
        .map(crate::backend::files::reap)
        .map_err(|e| format!("could not show the file: {e}"))
}

/// `file://` URI of an absolute path, every byte but the unreserved ones and `/` escaped (so a
/// quote in a name cannot end the GVariant string it goes into).
#[cfg(not(any(windows, target_os = "macos")))]
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn file_uris_escape_all_but_plain_characters() {
        assert_eq!(
            file_uri(Path::new("/home/u/Загрузки/a b'c.pdf")),
            "file:///home/u/%D0%97%D0%B0%D0%B3%D1%80%D1%83%D0%B7%D0%BA%D0%B8/a%20b%27c.pdf"
        );
    }

    #[test]
    fn plain_names_stay() {
        assert_eq!(safe_name("report.pdf"), "report.pdf");
        assert_eq!(safe_name("Отчёт за май (итог).docx"), "Отчёт за май (итог).docx");
        assert_eq!(safe_name("archive.tar.gz"), "archive.tar.gz");
    }

    #[test]
    fn separators_drives_and_streams_go() {
        assert_eq!(safe_name("../../.bashrc"), "file.._.._.bashrc");
        assert_eq!(safe_name("..\\evil.exe"), "file.._evil.exe");
        assert_eq!(safe_name("C:x.dll"), "C_x.dll");
        assert_eq!(safe_name("C:\\Windows\\x.dll"), "C__Windows_x.dll");
        assert_eq!(safe_name("a.txt:Zone.Identifier"), "a.txt_Zone.Identifier");
        assert_eq!(safe_name("/etc/passwd"), "_etc_passwd");
    }

    #[test]
    fn characters_windows_refuses_go() {
        assert_eq!(safe_name("a<b>c\"d|e?f*g.txt"), "a_b_c_d_e_f_g.txt");
        assert_eq!(safe_name("tab\there\u{0}.txt"), "tab_here_.txt");
        assert_eq!(safe_name("invoice\u{202E}fdp.exe"), "invoice_fdp.exe");
        assert_eq!(safe_name("a\u{2066}b\u{2069}.txt"), "a_b_.txt");
    }

    #[test]
    fn device_names_are_not_devices() {
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("nul.txt"), "_nul.txt");
        assert_eq!(safe_name("Com1.tar.gz"), "_Com1.tar.gz");
        assert_eq!(safe_name("LPT9 .log"), "_LPT9 .log");
        assert_eq!(safe_name("conin$"), "_conin$");
        // Only the whole first part counts.
        assert_eq!(safe_name("console.log"), "console.log");
        assert_eq!(safe_name("COM10.txt"), "COM10.txt");
    }

    #[test]
    fn trailing_dots_and_spaces_and_empty_names() {
        assert_eq!(safe_name("notes.txt. . "), "notes.txt");
        assert_eq!(safe_name("  spaced  "), "spaced");
        assert_eq!(safe_name(""), "file");
        assert_eq!(safe_name("..."), "file");
        assert_eq!(safe_name(".env"), "file.env");
    }

    #[test]
    fn long_names_keep_the_extension() {
        let long = format!("{}.pdf", "я".repeat(300));
        let safe = safe_name(&long);
        assert!(safe.len() <= MAX_LEN, "{} bytes", safe.len());
        assert!(safe.ends_with("я.pdf"));
    }

    #[test]
    fn only_plain_names_go_into_the_dir() {
        let dir = Path::new("downloads");
        assert_eq!(inside(dir, "a.txt").unwrap(), dir.join("a.txt"));
        for bad in ["../a.txt", "sub/a.txt", "..", ".", "", "/abs"] {
            assert!(inside(dir, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn copies_are_numbered_and_nothing_is_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let save = |name: &str, body: &str| {
            let (mut file, staged) = stage(dir).unwrap();
            file.write_all(body.as_bytes()).unwrap();
            drop(file);
            publish_marked(staged, dir, name).unwrap()
        };
        let first = save("a.txt", "1");
        let second = save("a.txt", "2");
        let bare = save("README", "3");
        let bare2 = save("README", "4");
        assert_eq!(first, dir.join("a.txt"));
        assert_eq!(second, dir.join("a (1).txt"));
        assert_eq!(bare, dir.join("README"));
        assert_eq!(bare2, dir.join("README (1)"));
        assert_eq!(std::fs::read(&first).unwrap(), b"1");
        assert_eq!(std::fs::read(&second).unwrap(), b"2");
    }

    #[cfg(unix)]
    #[test]
    fn published_attachment_has_normal_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let plain = std::fs::File::create(dir.join("plain.txt")).unwrap();
        let mode = plain.metadata().unwrap().permissions().mode() & 0o777;
        let (file, staged) = stage(dir).unwrap();
        let private = staged.path.parent().unwrap().to_owned();
        assert_eq!(std::fs::metadata(&private).unwrap().permissions().mode() & 0o077, 0);
        drop(file);
        let path = publish_marked(staged, dir, "download.txt").unwrap();
        assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, mode);
        assert!(!private.exists());
    }

    #[test]
    fn a_staged_attachment_is_published_only_after_success() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let final_path = dir.join("attachment.txt");
        let (mut file, staged) = stage(dir).unwrap();
        let stage_path = staged.path.to_path_buf();
        file.write_all(b"partial").unwrap();
        assert!(!final_path.exists());
        drop((file, staged));
        assert!(!stage_path.exists());
        assert!(!final_path.exists());

        let (mut file, staged) = stage(dir).unwrap();
        file.write_all(b"complete").unwrap();
        drop(file);
        assert_eq!(publish(staged, dir, "attachment.txt").unwrap(), final_path);
        assert_eq!(std::fs::read(&final_path).unwrap(), b"complete");
        #[cfg(windows)]
        if supports_named_streams(&final_path).unwrap() {
            assert!(
                std::fs::read_to_string(final_path.with_file_name("attachment.txt:Zone.Identifier"))
                    .unwrap()
                    .contains("ZoneId=3")
            );
        }
        #[cfg(target_os = "macos")]
        assert!(
            std::process::Command::new("xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(final_path)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}
