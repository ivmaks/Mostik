//! Service addresses as the `telemost.360.yandex.ru` web client uses them.

use std::borrow::Cow;

use reqwest::Url;

/// Web client on whose behalf requests are made: `Origin` and `Referer`.
pub const WEB_ORIGIN: &str = "https://telemost.360.yandex.ru";

/// HTTP RPC: `POST` with `multipart/form-data`, field `request`.
pub const API_URL: &str = "https://messenger.360.yandex.ru/api/";

/// Issues the CSRF token for the `X-CSRF-TOKEN` header.
pub const CSRF_URL: &str = "https://messenger.360.yandex.ru/csrf-token/";

/// Xiva realtime channel.
pub const XIVA_WS_URL: &str = "wss://ws.push.yandex.ru/v2/subscribe/websocket";

/// Xiva service the Messenger subscribes to.
pub const XIVA_SERVICE: &str = "messenger-prod";

/// Host of private files (uploads, previews, voice messages).
pub const FILES_HOST: &str = "files.messenger.yandex.ru";

/// Domains of Yandex: Telemost and Yandex ID live on `yandex.ru`, files and push on `yandex.net`,
/// and the international pages, sign-in included, on `yandex.com`.
pub const YANDEX_DOMAINS: [&str; 3] = ["yandex.ru", "yandex.com", "yandex.net"];

/// The local stand is selected once, before the first service request.
#[cfg(debug_assertions)]
fn stand() -> Option<&'static Url> {
    static STAND: std::sync::OnceLock<Option<Url>> = std::sync::OnceLock::new();
    STAND
        .get_or_init(|| match std::env::var("MOSTIK_STAND") {
            Err(std::env::VarError::NotPresent) => None,
            Ok(value) => Some(parse_stand(&value).expect("MOSTIK_STAND must be a loopback HTTP origin")),
            Err(error) => panic!("MOSTIK_STAND: {error}"),
        })
        .as_ref()
}

#[cfg(debug_assertions)]
fn parse_stand(value: &str) -> Option<Url> {
    let suffix = value
        .strip_prefix("http://127.0.0.1")
        .or_else(|| value.strip_prefix("http://[::1]"))?;
    let suffix = suffix.strip_suffix('/').unwrap_or(suffix);
    if !suffix.is_empty() {
        let port = suffix.strip_prefix(':')?;
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }
    Url::parse(value).ok()
}

/// The stand's origin, with no trailing slash.
pub fn stand_origin() -> Option<&'static str> {
    #[cfg(debug_assertions)]
    {
        stand().map(|url| url.as_str().trim_end_matches('/'))
    }
    #[cfg(not(debug_assertions))]
    None
}

/// Builds an HTTPS client, or a direct HTTP client for the loopback stand.
pub(crate) fn http_builder() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    #[cfg(debug_assertions)]
    if stand().is_some() {
        return builder.no_proxy();
    }
    builder.https_only(true)
}

/// Maps service addresses at the point where they are used for transport.
pub fn service_url(address: &str) -> Cow<'_, str> {
    #[cfg(debug_assertions)]
    if let Some(base) = stand_origin()
        && let Ok(url) = Url::parse(address)
        && matches!(url.scheme(), "https" | "wss")
        && url.host_str().is_some_and(is_public_yandex_host)
    {
        let base = if url.scheme() == "wss" {
            format!("ws://{}", &base["http://".len()..])
        } else {
            base.to_owned()
        };
        // Use the parsed path and query so URL normalization cannot affect the joining point.
        let mut mapped = format!("{base}{}", url.path());
        if let Some(query) = url.query() {
            mapped.push('?');
            mapped.push_str(query);
        }
        if let Some(fragment) = url.fragment() {
            mapped.push('#');
            mapped.push_str(fragment);
        }
        return Cow::Owned(mapped);
    }
    Cow::Borrowed(address)
}

/// Cookie host for a service configured by the client.
pub fn service_host(default: &str) -> &str {
    #[cfg(debug_assertions)]
    if let Some(host) = stand().and_then(Url::host_str) {
        return host;
    }
    default
}

/// Whether an HTTP or WS address points to the exact active stand origin.
pub fn is_stand_url(url: &Url) -> bool {
    #[cfg(debug_assertions)]
    if let Some(base) = stand() {
        return matches!(url.scheme(), "http" | "ws")
            && url.host() == base.host()
            && url.port_or_known_default() == base.port_or_known_default()
            && url.username().is_empty()
            && url.password().is_none();
    }
    let _ = url;
    false
}

/// The origin for web-client headers and the bootstrap page.
pub fn web_origin() -> &'static str {
    stand_origin().unwrap_or(WEB_ORIGIN)
}

/// Whether the session and call window trust this service host.
/// An active stand trusts only its loopback host.
pub fn is_yandex_host(host: &str) -> bool {
    #[cfg(debug_assertions)]
    if let Some(base) = stand() {
        return base.host_str() == Some(host);
    }
    is_public_yandex_host(host)
}

fn is_public_yandex_host(host: &str) -> bool {
    YANDEX_DOMAINS.iter().any(|d| {
        host.strip_suffix(d)
            .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    })
}

/// Yandex ID login page that returns to the web client.
pub fn passport_login_url() -> String {
    service_url(&format!("https://passport.yandex.ru/auth?retpath={}%2F", web_origin())).into_owned()
}

/// Xiva WebSocket address. `session` is a random client UUID, `user` is the puid.
pub fn xiva_ws_url(session: &str, user: &str) -> String {
    format!(
        "{}?service={XIVA_SERVICE}&session={session}&client=web&user={user}",
        service_url(XIVA_WS_URL)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn only_loopback_http_origins_are_accepted() {
        for origin in ["http://127.0.0.1:8123/", "http://[::1]:8123"] {
            assert!(parse_stand(origin).is_some(), "{origin}");
        }
        for origin in [
            "http://example.test:8123",
            "http://localhost.example.com:8123",
            "http://localhost:8123",
            "http://127.0.0.2:8123",
            "http://0x7f.1:8123",
            "http://[::ffff:127.0.0.1]:8123",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:8123//",
            "http://192.168.1.1:8123",
            "http://127.0.0.1/a",
            "http://127.0.0.1/?a",
            "http://127.0.0.1/#b",
            "http://alice@127.0.0.1",
            "ws://127.0.0.1",
        ] {
            assert!(parse_stand(origin).is_none(), "{origin}");
        }
    }

    // A child process tests the real configuration without changing the environment of other tests.
    #[test]
    fn stand_environment() {
        const CHILD: &str = "MOSTIK_ENDPOINT_TEST_CHILD";
        const BASE: &str = "http://127.0.0.1:8123";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "endpoints::tests::stand_environment", "--nocapture"])
                .env(CHILD, "1")
                .env("MOSTIK_STAND", BASE)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success()
                    && stdout
                        .lines()
                        .any(|line| line.starts_with("test result: ok. 1 passed;")),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let url = Url::parse(BASE).unwrap();
        #[cfg(debug_assertions)]
        {
            assert_eq!(stand_origin(), Some(BASE));
            assert_eq!(service_url(API_URL), format!("{BASE}/api/"));
            assert!(xiva_ws_url("s", "42").starts_with("ws://127.0.0.1:8123/"));
            assert!(is_stand_url(&url));
            assert!(!is_stand_url(&Url::parse("http://127.0.0.1:8124/").unwrap()));
            assert!(is_yandex_host("127.0.0.1"));
            assert!(!is_yandex_host("localhost"));
            assert!(!is_yandex_host("passport.yandex.ru"));
            let mut jar = crate::session::CookieJar::default();
            jar.set_cookie("passport.yandex.ru", "/", "Session_id=rejected; Path=/");
            assert!(!jar.has_session());
            jar.set_cookie("127.0.0.1", "/", "Session_id=fake; Path=/");
            assert!(jar.has_session());
            assert!(crate::web::is_disk_address(&format!("{BASE}/disk-upload/1")));
            assert!(!crate::web::is_disk_address("https://uploader1.disk.yandex.net/upload"));
        }
        #[cfg(not(debug_assertions))]
        {
            assert!(stand_origin().is_none());
            assert_eq!(service_url(API_URL), API_URL);
            assert!(xiva_ws_url("s", "42").starts_with(XIVA_WS_URL));
            assert!(!is_stand_url(&url));
            assert!(!is_yandex_host("127.0.0.1"));
            let mut jar = crate::session::CookieJar::default();
            jar.set_cookie("127.0.0.1", "/", "Session_id=fake; Path=/");
            assert!(!jar.has_session());
            assert!(!crate::web::is_disk_address(&format!("{BASE}/disk-upload/1")));
        }
    }

    #[test]
    fn tells_yandex_hosts() {
        for host in [
            "yandex.ru",
            "telemost.360.yandex.ru",
            "yandex.net",
            "passport.yandex.com",
        ] {
            assert!(is_yandex_host(host), "{host}");
        }
        for host in [
            "notyandex.ru",
            "yandex.ru.evil.example",
            "example.com",
            "yandex.org",
            "",
        ] {
            assert!(!is_yandex_host(host), "{host}");
        }
    }

    #[test]
    fn builds_xiva_url() {
        assert_eq!(
            xiva_ws_url("s-1", "42"),
            "wss://ws.push.yandex.ru/v2/subscribe/websocket?service=messenger-prod&session=s-1&client=web&user=42"
        );
    }
}
