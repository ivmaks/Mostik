//! Spelling commands: the UI asks whether the words of a message field are right, for corrections
//! of one and to add one to the user's own words (see `spelling.rs`, #99).

use std::sync::OnceLock;

use mostik_ipc::cmd::{self, Args, Out, WordArgs, WordsArgs};
use tauri::{AppHandle, Manager};

use crate::spelling::Speller;

/// How many words one call may ask about: a field sends only those it has no answer for yet.
const MAX_WORDS: usize = 5_000;

/// How many corrections the menu of a word shows.
const MAX_SUGGESTIONS: usize = 6;

static SPELLER: OnceLock<Speller> = OnceLock::new();

/// The checker, read from its dictionaries on first use, away from the window's thread: that takes
/// a few tens of milliseconds.
async fn speller(app: &AppHandle) -> Result<&'static Speller, String> {
    if let Some(speller) = SPELLER.get() {
        return Ok(speller);
    }
    let dir = app.path().app_data_dir().ok().map(|d| d.join("spelling"));
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        let extra =
            crate::spelling::system_dictionaries(&crate::webview::spelling_languages(&crate::webview::system_locale()));
        #[cfg(not(target_os = "linux"))]
        let extra: Vec<(String, String)> = Vec::new();
        SPELLER.get_or_init(|| Speller::load(dir.as_deref(), &extra))
    })
    .await
    .map_err(|e| e.to_string())
}

/// Whether each word is spelled right.
#[tauri::command]
pub async fn check_spelling(app: AppHandle, args: Args<cmd::CheckSpelling>) -> Result<Out<cmd::CheckSpelling>, String> {
    let WordsArgs { words } = args;
    if words.len() > MAX_WORDS {
        return Err("too many words".into());
    }
    let speller = speller(&app).await?;
    Ok(words.iter().map(|w| speller.check(w)).collect())
}

/// Corrections for a misspelled word, for its menu.
#[tauri::command]
pub async fn spelling_suggestions(
    app: AppHandle,
    args: Args<cmd::SpellingSuggestions>,
) -> Result<Out<cmd::SpellingSuggestions>, String> {
    let WordArgs { word } = args;
    let speller = speller(&app).await?;
    tauri::async_runtime::spawn_blocking(move || speller.suggest(&word, MAX_SUGGESTIONS))
        .await
        .map_err(|e| e.to_string())
}

/// "Add to dictionary" in the menu of a word.
#[tauri::command]
pub async fn learn_spelling(app: AppHandle, args: Args<cmd::LearnSpelling>) -> Result<Out<cmd::LearnSpelling>, String> {
    let WordArgs { word } = args;
    let speller = speller(&app).await?;
    tauri::async_runtime::spawn_blocking(move || speller.learn(&word))
        .await
        .map_err(|e| e.to_string())?
}
