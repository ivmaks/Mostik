//! Session cookies are kept in the system password store via `keyring`: the Secret Service
//! (KWallet / GNOME Keyring) on Linux, the Credential Manager on Windows, the login keychain on macOS.
//!
//! The Credential Manager holds at most 1280 UTF-16 characters per credential, less than a typical
//! cookie jar. On Windows the root credential commits one of two sets of numbered parts.
//! On Linux and macOS the jar fits in one credential.

use mostik_yandex::session::CookieJar;

const SERVICE: &str = "dev.mostik.client";
#[cfg(debug_assertions)]
const STAND_SERVICE: &str = "dev.mostik.stand";
const ACCOUNT: &str = "yandex-session";

/// Lets a debug build keep its session under another service name, so that a test copy signs
/// in with its own account and never reads, rewrites or signs out the session of the copy the
/// user runs. Release builds ignore it.
const SERVICE_ENV: &str = "MOSTIK_KEYRING_SERVICE";

/// Longest part in UTF-16 code units: the Credential Manager keeps a password as UTF-16
/// in a blob of at most 2560 bytes.
#[cfg(any(windows, test))]
const PART_LEN: usize = 1280;

/// The keyring service. A stand uses `dev.mostik.stand` even when [`SERVICE_ENV`] is set.
/// Other debug sessions can select their service through [`SERVICE_ENV`].
fn service() -> String {
    #[cfg(debug_assertions)]
    if mostik_yandex::endpoints::stand_origin().is_some() {
        return STAND_SERVICE.to_owned();
    }
    std::env::var(SERVICE_ENV)
        .ok()
        .filter(|s| cfg!(debug_assertions) && !s.is_empty())
        .unwrap_or_else(|| SERVICE.to_owned())
}

#[derive(Debug)]
pub enum LoadError {
    Unavailable(String),
    Corrupt,
}

impl From<String> for LoadError {
    fn from(error: String) -> Self {
        Self::Unavailable(error)
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(error) => f.write_str(error),
            Self::Corrupt => f.write_str("the saved session is corrupt"),
        }
    }
}

impl std::error::Error for LoadError {}

/// Saved session, including an expired one so the connection can report expiry.
pub fn load() -> Result<Option<CookieJar>, LoadError> {
    let _turn = SESSION_STORE.lock().unwrap_or_else(|e| e.into_inner());
    load_from(&service())
}

/// Saves the session in the password store.
pub fn save(jar: &CookieJar) -> Result<(), String> {
    let _turn = SESSION_STORE.lock().unwrap_or_else(|e| e.into_inner());
    save_to(&service(), jar)
}

/// Forgets the saved session. An error means it is still there: a locked or unreachable
/// password store would hand it to the next start.
pub fn delete() -> Result<(), String> {
    let _turn = SESSION_STORE.lock().unwrap_or_else(|e| e.into_inner());
    delete_from(&service())
}

// A read cannot follow the old root into parts a concurrent save is removing.
static SESSION_STORE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The key the plugins' registry at `place` (a hash of its directory's path) is signed with
/// (hex), kept in the password store beside the session: whoever can write the app's data
/// directory cannot, without it, approve a plugin by editing the registry. Made on first use.
/// `None` when the password store cannot be had. Each place has its own, so two data directories
/// (a test copy beside the user's Mostik) do not sign each other's registries.
/// Waits at most `wait` (the password store may wait for the user to unlock it).
pub fn plugins_key(place: &str, wait: std::time::Duration) -> Option<String> {
    let place = place.to_owned();
    in_order(move || read_plugins_key(&place), Some(wait))?
}

fn read_plugins_key(place: &str) -> Option<String> {
    let entry = keyring::Entry::new(&service(), &format!("plugins-key-{place}")).ok()?;
    match entry.get_password() {
        Ok(key) if key.len() == 64 => Some(key),
        Ok(_) | Err(keyring::Error::NoEntry) => {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).ok()?;
            let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            entry.set_password(&key).ok()?;
            Some(key)
        }
        Err(e) => {
            eprintln!("password store: the plugins' key: {e}");
            None
        }
    }
}

/// Which signature of the plugins' registry at `place` Mostik wrote last: the one it committed,
/// and one it is writing now (set before the file is written, so a crash between leaves either
/// file one it knows). `None` when the password store cannot be had.
/// Waits at most `wait`.
pub fn plugins_marks(place: &str, wait: std::time::Duration) -> Option<PluginsMarks> {
    let place = place.to_owned();
    in_order(move || read_plugins_marks(&place), Some(wait))?
}

fn read_plugins_marks(place: &str) -> Option<PluginsMarks> {
    Some(PluginsMarks {
        committed: read_entry(&format!("{COMMITTED}-{place}"))?,
        pending: read_entry(&format!("{PENDING}-{place}"))?,
    })
}

/// The value of entry `name`: `Some(None)` when there is none, `None` when the store cannot be had.
fn read_entry(name: &str) -> Option<Option<String>> {
    let entry = keyring::Entry::new(&service(), name).ok()?;
    match entry.get_password() {
        Ok(value) => Some(Some(value)),
        Err(keyring::Error::NoEntry) => Some(None),
        Err(e) => {
            eprintln!("password store: {name}: {e}");
            None
        }
    }
}

/// Sets (`Some`) or removes entry `name`.
fn write_entry(name: &str, value: Option<&str>) -> Result<(), String> {
    let entry = keyring::Entry::new(&service(), name).map_err(|e| e.to_string())?;
    match value {
        Some(value) => entry.set_password(value).map_err(|e| e.to_string()),
        None => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        },
    }
}

/// Whose the plugins' data at `place` are (a hash of the account's ID), kept in the password store:
/// what can write the data directory cannot pass them off as another account's. `Some(None)` when
/// none is noted, `None` when the store cannot be had (or did not answer within `wait`).
pub fn plugins_owner(place: &str, wait: std::time::Duration) -> Option<Option<String>> {
    let name = format!("{OWNER}-{place}");
    in_order(move || read_entry(&name), Some(wait))?
}

/// Notes (`Some`) or forgets whose the plugins' data at `place` are (see [`plugins_owner`]).
pub fn set_plugins_owner(place: &str, owner: Option<&str>) -> Result<(), String> {
    let (name, owner) = (format!("{OWNER}-{place}"), owner.map(str::to_owned));
    in_order(move || write_entry(&name, owner.as_deref()), Some(MARK_WAIT))
        .unwrap_or_else(|| Err("the system's password store did not answer".into()))
}

/// The hash of the list of runners let in at `place`, as Mostik wrote it last: a list changed in the data
/// directory, or an older one put back, is not it. `Some(None)` when none was written, `None` when the store
/// cannot be had (or did not answer within `wait`).
pub fn plugins_runners(place: &str, wait: std::time::Duration) -> Option<Option<String>> {
    let name = format!("{RUNNERS}-{place}");
    in_order(move || read_entry(&name), Some(wait))?
}

/// Notes the hash of the list of runners let in at `place` (see [`plugins_runners`]).
pub fn set_plugins_runners(place: &str, hash: &str) -> Result<(), String> {
    let (name, hash) = (format!("{RUNNERS}-{place}"), hash.to_owned());
    in_order(move || write_entry(&name, Some(&hash)), Some(MARK_WAIT))
        .unwrap_or_else(|| Err("the system's password store did not answer".into()))
}

/// See [`plugins_marks`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginsMarks {
    pub committed: Option<String>,
    pub pending: Option<String>,
}

/// Notes `mark` as the signature of the plugins' registry at `place` being written (`pending`) or
/// written (not `pending`); `None` forgets the pending one. Waits at most [`MARK_WAIT`]: the
/// plugins' state is locked meanwhile, and a password store may wait for the user (to unlock it,
/// or to let this build of Mostik in). A write not waited for still happens, before any asked
/// after it.
pub fn set_plugins_mark(place: &str, pending: bool, mark: Option<&str>) -> Result<(), String> {
    let (place, mark) = (place.to_owned(), mark.map(str::to_owned));
    in_order(
        move || write_plugins_mark(&place, pending, mark.as_deref()),
        Some(MARK_WAIT),
    )
    .unwrap_or_else(|| Err("the system's password store did not answer".into()))
}

/// Forgets `mark` as the pending signature of the registry at `place` once the writes asked before
/// are done, if it still is the pending one: for a write of the registry given up on (the password
/// store did not answer in time, or the file was not written). Not waited for.
pub fn forget_pending_mark(place: &str, mark: &str) {
    let (place, mark) = (place.to_owned(), mark.to_owned());
    let _ = in_order(
        move || {
            if read_plugins_marks(&place).is_some_and(|m| m.pending.as_deref() == Some(mark.as_str())) {
                let _ = write_plugins_mark(&place, true, None);
            }
        },
        Some(std::time::Duration::ZERO),
    );
}

/// How long a write of [`set_plugins_mark`] is waited for, and a read outside the first load.
pub const MARK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// How long the first load of the plugins waits for the password store: long enough to unlock it.
pub const LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Runs `job` on the one thread that reads and writes the plugins' entries of the password store,
/// after every job asked before it: so the marks never go back, whatever a caller stopped waiting
/// for. `None` when the thread is not there, or after `wait`.
fn in_order<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
    wait: Option<std::time::Duration>,
) -> Option<T> {
    use std::sync::{OnceLock, mpsc};
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        // If the thread cannot start, the queue's end goes with it and every job is refused.
        let _ = std::thread::Builder::new()
            .name("password-store".into())
            .spawn(move || rx.into_iter().for_each(|job| job()));
        tx
    });
    let (tx, rx) = mpsc::sync_channel(1);
    queue
        .send(Box::new(move || {
            let _ = tx.send(job());
        }))
        .ok()?;
    match wait {
        Some(wait) => rx.recv_timeout(wait).ok(),
        None => rx.recv().ok(),
    }
}

fn write_plugins_mark(place: &str, pending: bool, mark: Option<&str>) -> Result<(), String> {
    let name = if pending { PENDING } else { COMMITTED };
    write_entry(&format!("{name}-{place}"), mark)
}

const COMMITTED: &str = "plugins-registry";
const PENDING: &str = "plugins-registry-pending";
const OWNER: &str = "plugins-owner";
const RUNNERS: &str = "plugins-runners";

struct Keyring<'a>(&'a str);

trait Credentials {
    fn get(&self, name: &str) -> Result<Option<String>, LoadError>;
    fn set(&self, name: &str, value: &str) -> Result<(), String>;
    fn remove(&self, name: &str) -> Result<(), String>;
}

impl Credentials for Keyring<'_> {
    fn get(&self, name: &str) -> Result<Option<String>, LoadError> {
        match keyring::Entry::new(self.0, name).and_then(|entry| entry.get_password()) {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(keyring::Error::BadEncoding(_)) => Err(LoadError::Corrupt),
            Err(e) => Err(LoadError::Unavailable(format!(
                "could not read the session from the password store: {e}"
            ))),
        }
    }

    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        keyring::Entry::new(self.0, name)
            .and_then(|entry| entry.set_password(value))
            .map_err(|e| format!("could not save the session to the password store: {e}"))
    }

    fn remove(&self, name: &str) -> Result<(), String> {
        match keyring::Entry::new(self.0, name).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("could not delete the session from the password store: {e}")),
        }
    }
}

fn load_from(service: &str) -> Result<Option<CookieJar>, LoadError> {
    let entries = Keyring(service);
    #[cfg(windows)]
    let secret = split_store::load(&entries)?;
    #[cfg(not(windows))]
    let secret = entries.get(ACCOUNT)?;
    decode_session(secret)
}

/// Keep an expired session distinct from a missing one. Startup and reconnect report expiry
/// through the same path as a refusal from Telemost.
fn decode_session(secret: Option<String>) -> Result<Option<CookieJar>, LoadError> {
    secret
        .map(|secret| serde_json::from_str::<CookieJar>(&secret).map_err(|_| LoadError::Corrupt))
        .transpose()
        .map(|jar| jar.filter(|jar| jar.cookies.iter().any(|c| c.is_session())))
}

fn save_to(service: &str, jar: &CookieJar) -> Result<(), String> {
    let entries = Keyring(service);
    let secret = serde_json::to_string(jar).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    return split_store::save(&entries, &secret);
    #[cfg(not(windows))]
    entries.set(ACCOUNT, &secret)
}

fn delete_from(service: &str) -> Result<(), String> {
    let entries = Keyring(service);
    #[cfg(windows)]
    return split_store::delete(&entries);
    #[cfg(not(windows))]
    entries.remove(ACCOUNT)
}

#[cfg(any(windows, test))]
mod split_store {
    use super::{ACCOUNT, Credentials, LoadError, PART_LEN, split};

    const PREFIX: &str = "mostik-session-v1:";
    const DELETED: &str = "mostik-session-v1:deleted";
    const MAX_PARTS: usize = 1024;

    /// A legacy jar starts with JSON. A committed root identifies a bank and its exact length.
    fn committed(root: &str) -> Result<Option<(usize, usize)>, LoadError> {
        let Some(tag) = root.strip_prefix(PREFIX) else {
            return Ok(None);
        };
        let found = tag.split_once(':').and_then(|(bank, count)| {
            let bank: usize = bank.parse().ok()?;
            let count: usize = count.parse().ok()?;
            (bank <= 1 && (1..=MAX_PARTS).contains(&count)).then_some((bank, count))
        });
        found.map(Some).ok_or(LoadError::Corrupt)
    }

    fn part(bank: usize, n: usize) -> String {
        format!("{ACCOUNT}.bank{bank}.{n}")
    }

    fn legacy(n: usize) -> String {
        format!("{ACCOUNT}.{n}")
    }

    pub(super) fn load(entries: &impl Credentials) -> Result<Option<String>, LoadError> {
        let Some(mut root) = entries.get(ACCOUNT)? else {
            return Ok(None);
        };
        if root == DELETED {
            return Ok(None);
        }
        if let Some((bank, count)) = committed(&root)? {
            let mut secret = String::new();
            for n in 0..count {
                let piece = entries.get(&part(bank, n))?.ok_or(LoadError::Corrupt)?;
                secret.push_str(&piece);
            }
            return Ok(Some(secret));
        }
        for n in 1..=MAX_PARTS {
            let Some(piece) = entries.get(&legacy(n))? else {
                return Ok(Some(root));
            };
            root.push_str(&piece);
        }
        Err(LoadError::Corrupt)
    }

    /// Remove from the end so an interrupted cleanup still leaves a contiguous set.
    fn clear(entries: &impl Credentials, start: usize, name: impl Fn(usize) -> String) -> Result<(), String> {
        let mut end = start;
        while end <= MAX_PARTS {
            match entries.get(&name(end)) {
                Ok(None) => break,
                Ok(Some(_)) | Err(LoadError::Corrupt) => end += 1,
                Err(e) => return Err(e.to_string()),
            }
        }
        for n in (start..end).rev() {
            entries.remove(&name(n))?;
        }
        Ok(())
    }

    pub(super) fn save(entries: &impl Credentials, secret: &str) -> Result<(), String> {
        let parts = split(secret, PART_LEN);
        if parts.len() > MAX_PARTS {
            return Err("the session has too many parts".into());
        }
        let active = match entries.get(ACCOUNT) {
            Ok(Some(root)) if root != DELETED => committed(&root).unwrap_or_default(),
            Ok(_) | Err(LoadError::Corrupt) => None,
            Err(e) => return Err(e.to_string()),
        };
        let bank = active.map_or(0, |(bank, _)| 1 - bank);
        clear(entries, 0, |n| part(bank, n))?;
        for (n, piece) in parts.iter().enumerate() {
            entries.set(&part(bank, n), piece)?;
        }
        entries.set(ACCOUNT, &format!("{PREFIX}{bank}:{}", parts.len()))?;
        // The new jar is already committed. A failed cleanup can be retried on the next save
        // or sign-out, and does not invalidate either the new credentials or this save.
        let cleaned = clear(entries, 0, |n| part(1 - bank, n)).and_then(|()| clear(entries, 1, legacy));
        if let Err(e) = cleaned {
            eprintln!("{e}");
        }
        Ok(())
    }

    pub(super) fn delete(entries: &impl Credentials) -> Result<(), String> {
        // Once the tombstone is written, even an interrupted sign-out cannot reload a jar.
        entries.set(ACCOUNT, DELETED)?;
        for bank in 0..=1 {
            clear(entries, 0, |n| part(bank, n))?;
        }
        clear(entries, 1, legacy)?;
        entries.remove(ACCOUNT)
    }
}

/// Splits `s` into pieces of at most `max` UTF-16 code units, never inside a character.
#[cfg(any(windows, test))]
fn split(s: &str, max: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut units) = (0, 0);
    for (i, c) in s.char_indices() {
        if units > 0 && units + c.len_utf16() > max {
            parts.push(&s[start..i]);
            (start, units) = (i, 0);
        }
        units += c.len_utf16();
    }
    parts.push(&s[start..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_saved_session_is_still_loaded() {
        let jar = decode_session(Some(
            r#"{"cookies":[{"name":"Session_id","value":"s","domain":"yandex.ru","expires":1}]}"#.into(),
        ))
        .unwrap()
        .unwrap();
        assert!(!jar.has_session());
        assert_eq!(jar.header_for("telemost.360.yandex.ru", "/"), "");
        for missing in [
            r#"{"cookies":[]}"#,
            r#"{"cookies":[{"name":"Session_id","value":"noauth:1","domain":"yandex.ru"}]}"#,
        ] {
            assert!(decode_session(Some(missing.into())).unwrap().is_none());
        }
    }

    #[test]
    fn split_keeps_parts_within_the_limit() {
        // `€` is one UTF-16 unit in three bytes, `𝄞` is two units in four bytes.
        let s = "ab€𝄞cd".repeat(100);
        for max in [2, 3, 5, 1280] {
            let parts = split(&s, max);
            assert_eq!(parts.concat(), s);
            assert!(parts.iter().all(|p| !p.is_empty() && p.encode_utf16().count() <= max));
        }
    }

    #[test]
    fn jobs_run_in_the_order_asked_even_when_not_waited_for() {
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let slow = Arc::clone(&seen);
        // Given up on: it still runs, and before the next one.
        let first = in_order(
            move || {
                std::thread::sleep(Duration::from_millis(200));
                slow.lock().unwrap().push(1);
            },
            Some(Duration::from_millis(10)),
        );
        assert!(first.is_none());
        let fast = Arc::clone(&seen);
        let second = in_order(move || fast.lock().unwrap().push(2), None);
        assert_eq!(second, Some(()));
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
        assert_eq!(in_order(|| 7, Some(Duration::from_secs(5))), Some(7));
    }

    #[test]
    fn short_secret_is_one_part() {
        assert_eq!(split("{}", PART_LEN), vec!["{}"]);
    }

    #[derive(Default)]
    struct Memory {
        entries: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
        fail_get: std::cell::Cell<Option<&'static str>>,
        fail_set: std::cell::Cell<Option<&'static str>>,
    }

    impl Credentials for Memory {
        fn get(&self, name: &str) -> Result<Option<String>, LoadError> {
            if self.fail_get.get() == Some(name) {
                return Err(LoadError::Unavailable("store unavailable".into()));
            }
            Ok(self.entries.borrow().get(name).cloned())
        }

        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            if self.fail_set.get() == Some(name) {
                return Err("store unavailable".into());
            }
            self.entries.borrow_mut().insert(name.into(), value.into());
            Ok(())
        }

        fn remove(&self, name: &str) -> Result<(), String> {
            self.entries.borrow_mut().remove(name);
            Ok(())
        }
    }

    #[test]
    fn split_save_keeps_the_old_jar_until_the_root_commits() {
        let store = Memory::default();
        store.set(ACCOUNT, "legacy-").unwrap();
        store.set("yandex-session.1", "jar").unwrap();
        let long = "x".repeat(PART_LEN + 1);
        store.fail_set.set(Some("yandex-session.bank0.1"));
        assert!(split_store::save(&store, &long).is_err());
        assert_eq!(split_store::load(&store).unwrap().as_deref(), Some("legacy-jar"));

        store.fail_set.set(Some(ACCOUNT));
        assert!(split_store::save(&store, &long).is_err());
        assert_eq!(split_store::load(&store).unwrap().as_deref(), Some("legacy-jar"));

        store.fail_set.set(None);
        split_store::save(&store, &long).unwrap();
        assert_eq!(split_store::load(&store).unwrap(), Some(long));
        assert_eq!(store.get("yandex-session.1").unwrap(), None);
        store.fail_set.set(Some("yandex-session.bank1.1"));
        assert!(split_store::save(&store, &"y".repeat(PART_LEN + 1)).is_err());
        assert_eq!(split_store::load(&store).unwrap(), Some("x".repeat(PART_LEN + 1)));
        split_store::delete(&store).unwrap();
        assert!(store.entries.borrow().is_empty());
    }

    #[test]
    fn split_load_distinguishes_store_errors_and_missing_parts_from_no_session() {
        let store = Memory::default();
        assert_eq!(split_store::load(&store).unwrap(), None);
        store.fail_get.set(Some(ACCOUNT));
        assert!(matches!(split_store::load(&store), Err(LoadError::Unavailable(_))));
        store.fail_get.set(None);
        store.set(ACCOUNT, "legacy").unwrap();
        store.fail_get.set(Some("yandex-session.1"));
        assert!(split_store::load(&store).is_err());
        store.fail_get.set(None);
        split_store::save(&store, &"x".repeat(PART_LEN + 1)).unwrap();
        store.remove("yandex-session.bank0.1").unwrap();
        assert!(matches!(split_store::load(&store), Err(LoadError::Corrupt)));
        store.set(ACCOUNT, "mostik-session-v1:invalid").unwrap();
        assert!(matches!(split_store::load(&store), Err(LoadError::Corrupt)));
        split_store::save(&store, "replacement").unwrap();
        assert_eq!(split_store::load(&store).unwrap().as_deref(), Some("replacement"));
    }

    #[test]
    fn malformed_session_json_is_corrupt() {
        assert!(matches!(decode_session(Some("{".into())), Err(LoadError::Corrupt)));
        assert!(decode_session(None).unwrap().is_none());
    }

    /// Round trip through the real Credential Manager with a jar several credentials long.
    #[cfg(windows)]
    #[test]
    fn long_session_round_trips_through_credential_manager() {
        use mostik_yandex::session::{SESSION_COOKIE, StoredCookie};

        let jar = |count: usize| CookieJar {
            cookies: (0..count)
                .map(|i| StoredCookie {
                    name: if i == 0 {
                        SESSION_COOKIE.into()
                    } else {
                        format!("cookie{i}")
                    },
                    value: "v".repeat(200),
                    domain: ".yandex.ru".into(),
                    host_only: false,
                    ..Default::default()
                })
                .collect(),
        };
        let service = format!("{SERVICE}.test.{}", std::process::id());

        let long = jar(30);
        save_to(&service, &long).unwrap();
        assert_eq!(load_from(&service).unwrap(), Some(long));

        // A shorter session must not pick up the leftover parts of the longer one.
        let short = jar(2);
        save_to(&service, &short).unwrap();
        assert_eq!(load_from(&service).unwrap(), Some(short));

        delete_from(&service).unwrap();
        assert_eq!(load_from(&service).unwrap(), None);
    }
}
