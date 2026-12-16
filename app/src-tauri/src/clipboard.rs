//! The system clipboard, written by Mostik itself rather than by the page: the page may write it
//! only while its window has the focus, and a click in the call window leaves the focus there
//! (#76).

use tauri::AppHandle;

#[cfg(target_os = "linux")]
use std::time::Duration;

/// How long the clipboard may take to give its text back.
#[cfg(target_os = "linux")]
const READ_WAIT: Duration = Duration::from_secs(1);

/// Puts `text` in the clipboard and checks that it is there: GTK reports no failure. An error where
/// it is not known to be there (#82), which on Wayland is always: the compositor takes a text only
/// from a window it has just given the focus or a click, drops any other without a word, and GTK
/// gives its own text back all the same. The UI then shows the link, to copy with a click there.
#[cfg(target_os = "linux")]
pub async fn write_text(app: &AppHandle, text: &str) -> Result<(), String> {
    let ours = text.to_owned();
    let confirms = on_main(app, move |done| {
        let _ = done.send(put(&ours));
    })
    .await?;
    if !confirms {
        return Err("Wayland does not say whether it took a text".into());
    }
    let read = tokio::time::timeout(READ_WAIT, on_main(app, give_back))
        .await
        .map_err(|_| "the clipboard does not answer".to_owned())??;
    if read.as_deref() != Some(text) {
        return Err("the clipboard did not take the text".into());
    }
    Ok(())
}

/// Writes `text` to the clipboard of X11, which [`give_back`] then confirms; on Wayland nothing is
/// written and this is `false`. On the main thread.
#[cfg(target_os = "linux")]
fn put(text: &str) -> bool {
    use gtk::gdk::prelude::DisplayExtManual;
    let x11 = gtk::gdk::Display::default().is_some_and(|d| !d.backend().is_wayland());
    if x11 {
        gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).set_text(text);
    }
    x11
}

/// Sends the text the clipboard has. On the main thread.
#[cfg(target_os = "linux")]
fn give_back(done: tokio::sync::oneshot::Sender<Option<String>>) {
    gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).request_text(move |_, text| {
        let _ = done.send(text.map(str::to_owned));
    });
}

/// Runs `f` on the main thread, where GTK lives, and waits for what it sends.
#[cfg(target_os = "linux")]
async fn on_main<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce(tokio::sync::oneshot::Sender<T>) + Send + 'static,
) -> Result<T, String> {
    let (done, wait) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || f(done)).map_err(|e| e.to_string())?;
    wait.await.map_err(|e| e.to_string())
}

/// Puts `text` in the clipboard, as UTF-16 text, owned by the main window: with no owner some
/// clipboard tools (UltraVNC) make `SetClipboardData` fail after the clipboard was emptied.
#[cfg(target_os = "windows")]
pub async fn write_text(app: &AppHandle, text: &str) -> Result<(), String> {
    use tauri::Manager;
    let window = app.get_webview_window("main").ok_or("no main window")?;
    let owner = window.hwnd().map_err(|e| e.to_string())?;
    windows_clipboard(windows::Win32::Foundation::HWND(owner.0), text).map_err(|e| e.to_string())
}

/// Elsewhere (macOS) the meeting page opens in the browser and never asks for this.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub async fn write_text(_app: &AppHandle, _text: &str) -> Result<(), String> {
    Err("no clipboard of the app here".into())
}

#[cfg(target_os = "windows")]
fn windows_clipboard(owner: windows::Win32::Foundation::HWND, text: &str) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    /// `CF_UNICODETEXT` of `Win32::System::Ole`, which is not worth its feature.
    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the memory is `wide.len()` UTF-16 units, written only while it is locked; once
    // `SetClipboardData` takes it, it is the system's and is not freed here.
    unsafe {
        OpenClipboard(Some(owner))?;
        let put = (|| {
            EmptyClipboard()?;
            let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * size_of::<u16>())?;
            let target = GlobalLock(memory).cast::<u16>();
            if target.is_null() {
                let _ = GlobalFree(Some(memory));
                return Err(windows::core::Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
            // Reports an error even when it unlocks: nothing to check.
            let _ = GlobalUnlock(memory);
            if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))) {
                let _ = GlobalFree(Some(memory));
                return Err(e);
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        put
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Only X11 confirms a text: it comes back through the X server. On Wayland, where GTK would give
    /// back its own one that the compositor dropped, nothing is taken for copied (#82). It writes the
    /// clipboard of the display it runs on, so give it one of its own:
    /// `GDK_BACKEND=x11 xvfb-run cargo test -- --ignored the_system_clipboard`, and the same with
    /// `GDK_BACKEND=wayland` in a headless compositor.
    #[test]
    #[ignore]
    fn the_system_clipboard_confirms_a_text_on_x11_only() {
        gtk::init().unwrap();
        let link = "https://telemost.360.yandex.ru/j/1";
        let wayland = std::env::var("GDK_BACKEND").is_ok_and(|b| b == "wayland");
        assert_eq!(put(link), !wayland);
        let (done, mut read) = tokio::sync::oneshot::channel();
        give_back(done);
        let deadline = std::time::Instant::now() + READ_WAIT;
        let read = loop {
            gtk::main_iteration_do(false);
            match read.try_recv() {
                Ok(text) => break text,
                Err(_) => assert!(std::time::Instant::now() < deadline, "no answer"),
            }
        };
        assert_eq!(read.as_deref(), (!wayland).then_some(link));
    }
}
