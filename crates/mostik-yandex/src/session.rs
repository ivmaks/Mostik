//! Yandex ID session cookies taken from the login window.

use cookie::time::OffsetDateTime;
use serde::{Deserialize, Serialize};

/// Older jars kept only name, value and domain. Preserve their domain scope and let
/// Yandex decide when those sessions expire. New cookies carry their actual attributes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    #[serde(default)]
    pub host_only: bool,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
    #[serde(default = "legacy_same_site")]
    pub same_site: Option<String>,
    /// Unix seconds, or None for a session cookie.
    pub expires: Option<i64>,
}

fn legacy_same_site() -> Option<String> {
    Some("None".into())
}

impl Default for StoredCookie {
    fn default() -> Self {
        Self {
            name: String::new(),
            value: String::new(),
            domain: String::new(),
            host_only: true,
            path: "/".into(),
            http_only: true,
            secure: true,
            same_site: None,
            expires: None,
        }
    }
}

impl StoredCookie {
    /// After sign-out Yandex leaves Session_id with a noauth:<time> value.
    pub fn is_session(&self) -> bool {
        self.name == SESSION_COOKIE && !self.value.is_empty() && !self.value.starts_with("noauth")
    }

    pub fn expired(&self) -> bool {
        self.expires
            .is_some_and(|at| at <= OffsetDateTime::now_utc().unix_timestamp())
    }

    pub fn on_host_only(&self) -> bool {
        self.host_only || self.name.starts_with("__Host-")
    }

    fn matches(&self, host: &str, path: &str) -> bool {
        let domain = self.domain.trim_start_matches('.');
        (host == domain || (!self.on_host_only() && subdomain(host, domain)))
            && path
                .strip_prefix(&self.path)
                .is_some_and(|rest| rest.is_empty() || self.path.ends_with('/') || rest.starts_with('/'))
            && !self.expired()
    }

    /// The browser supplies a domain even for host-only cookies. The caller checks its scope.
    pub fn from_browser(c: &cookie::Cookie<'_>, host_only: bool) -> Self {
        Self {
            name: c.name().into(),
            value: c.value().into(),
            domain: c.domain().unwrap_or_default().to_ascii_lowercase(),
            host_only,
            path: c.path().unwrap_or("/").into(),
            http_only: c.http_only().unwrap_or(true),
            secure: c.secure().unwrap_or(true),
            same_site: c.same_site().map(|s| s.to_string()),
            expires: c.expires_datetime().map(|d| d.unix_timestamp()),
        }
    }
}

/// Session cookies of the Yandex domains.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieJar {
    pub cookies: Vec<StoredCookie>,
}

/// Without this cookie there is no Yandex ID session.
pub const SESSION_COOKIE: &str = "Session_id";

/// Whether the cookie is one of those that make up the Yandex ID session.
pub fn is_session_cookie(name: &str) -> bool {
    matches!(name, SESSION_COOKIE | "sessionid2" | "sessar" | "sessguard")
}

fn subdomain(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain).is_some_and(|prefix| prefix.ends_with('.'))
}

impl CookieJar {
    /// Keeps only live cookies of the Yandex domains.
    pub fn from_cookies(cookies: impl IntoIterator<Item = StoredCookie>) -> Self {
        let cookies = cookies
            .into_iter()
            .filter(|c| crate::endpoints::is_yandex_host(c.domain.trim_start_matches('.')) && !c.expired())
            .collect();
        Self { cookies }
    }

    /// Applies a Set-Cookie from an HTTPS response, including cookies refreshed on redirects.
    pub fn set_cookie(&mut self, host: &str, path: &str, header: &str) {
        let Ok(parsed) = cookie::Cookie::parse(header) else {
            return;
        };
        let domain = parsed.domain().unwrap_or(host).to_ascii_lowercase();
        if !(host == domain || subdomain(host, &domain)) || !crate::endpoints::is_yandex_host(&domain) {
            return;
        }
        let host_only = parsed.domain().is_none();
        let secure = parsed.secure().unwrap_or(false);
        if (parsed.name().starts_with("__Host-") && (!secure || !host_only || parsed.path() != Some("/")))
            || (parsed.name().starts_with("__Secure-") && !secure)
        {
            return;
        }
        let path = parsed.path().filter(|p| p.starts_with('/')).unwrap_or_else(|| {
            path.rsplit_once('/')
                .map(|(dir, _)| dir)
                .filter(|dir| !dir.is_empty())
                .unwrap_or("/")
        });
        let expires = match parsed.max_age() {
            Some(age) => Some(OffsetDateTime::now_utc().saturating_add(age).unix_timestamp()),
            None => parsed.expires_datetime().map(|at| at.unix_timestamp()),
        };
        self.cookies
            .retain(|c| !(c.name == parsed.name() && c.domain.trim_start_matches('.') == domain && c.path == path));
        let cookie = StoredCookie {
            name: parsed.name().into(),
            value: parsed.value().into(),
            domain,
            host_only,
            path: path.into(),
            http_only: parsed.http_only().unwrap_or(false),
            secure,
            same_site: parsed.same_site().map(|s| s.to_string()),
            expires,
        };
        if !cookie.expired() {
            self.cookies.push(cookie);
        }
    }

    pub fn has_session(&self) -> bool {
        self.cookies.iter().any(|c| c.is_session() && !c.expired())
    }

    /// The cookies an HTTPS or WSS request to `path` of `host` carries, most specific paths first.
    pub fn for_request<'a>(&'a self, host: &str, path: &str) -> Vec<&'a StoredCookie> {
        let mut cookies: Vec<_> = self.cookies.iter().filter(|c| c.matches(host, path)).collect();
        cookies.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        cookies
    }

    /// Cookie header for an HTTPS or WSS request, most specific paths first.
    pub fn header_for(&self, host: &str, path: &str) -> String {
        self.for_request(host, path)
            .into_iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, domain: &str) -> StoredCookie {
        StoredCookie {
            name: name.into(),
            value: "v".into(),
            domain: domain.into(),
            host_only: !domain.starts_with('.'),
            ..Default::default()
        }
    }

    #[test]
    fn filters_foreign_domains_and_matches_hosts() {
        let jar = CookieJar::from_cookies([
            c("Session_id", ".yandex.ru"),
            c("tm", "telemost.360.yandex.ru"),
            c("evil", ".example.com"),
            c("fake", ".notyandex.ru"),
            c("intl", ".yandex.com"),
        ]);
        assert_eq!(jar.cookies.len(), 3);
        assert!(jar.has_session());
        assert_eq!(jar.header_for("messenger.360.yandex.ru", "/"), "Session_id=v");
        assert_eq!(jar.header_for("telemost.360.yandex.ru", "/"), "Session_id=v; tm=v");
        assert_eq!(jar.header_for("passport.yandex.com", "/"), "intl=v");
        assert_eq!(jar.header_for("example.com", "/"), "");
    }

    #[test]
    fn set_cookie_adds_replaces_and_removes() {
        let mut jar = CookieJar::from_cookies([c("Session_id", ".yandex.ru"), c("yandex360session", ".yandex.ru")]);
        let host = "cookier.360.yandex.ru";
        jar.set_cookie(host, "/", "yandex360session=new; Domain=.yandex.ru; Path=/; Secure");
        assert_eq!(
            jar.header_for("telemost.360.yandex.ru", "/"),
            "Session_id=v; yandex360session=new"
        );
        jar.set_cookie(host, "/", "tmp=1; Path=/");
        assert_eq!(jar.header_for(host, "/"), "Session_id=v; yandex360session=new; tmp=1");
        assert_eq!(
            jar.header_for("telemost.360.yandex.ru", "/"),
            "Session_id=v; yandex360session=new"
        );
        jar.set_cookie(host, "/", "tmp=; Max-Age=0");
        jar.set_cookie(
            host,
            "/",
            "yandex360session=; Expires=Thu, 01 Jan 1970 00:00:01 GMT; Domain=.yandex.ru",
        );
        assert_eq!(jar.header_for(host, "/"), "Session_id=v");
    }

    #[test]
    fn refreshed_cookie_keeps_its_http_only_flag() {
        let mut jar = CookieJar::default();
        let host = "telemost.360.yandex.ru";
        jar.set_cookie(host, "/", "Session_id=fresh; HttpOnly; Secure");
        assert!(jar.cookies[0].http_only);
        assert_eq!(jar.header_for(host, "/"), "Session_id=fresh");
    }

    #[test]
    fn set_cookie_ignores_foreign_domains() {
        let mut jar = CookieJar::default();
        jar.set_cookie("telemost.360.yandex.ru", "/", "a=1; Domain=.example.com");
        jar.set_cookie("telemost.360.yandex.ru", "/", "b=1; Domain=passport.yandex.ru");
        jar.set_cookie("example.com", "/", "c=1");
        assert!(jar.cookies.is_empty());
    }

    #[test]
    fn the_session_is_told_from_what_pages_read() {
        assert!(is_session_cookie("Session_id"));
        assert!(is_session_cookie("sessionid2"));
        // The meeting page looks for these two in `document.cookie`.
        assert!(!is_session_cookie("yandexuid"));
        assert!(!is_session_cookie("yandex_login"));
    }

    #[test]
    fn signed_out_cookie_is_no_session() {
        let mut cookie = c("Session_id", ".yandex.ru");
        cookie.value = "noauth:1762850000".into();
        assert!(!CookieJar::from_cookies([cookie]).has_session());
    }

    #[test]
    fn refresh_preserves_scope_expiry_and_security_flags() {
        let mut jar = CookieJar::default();
        let host = "passport.yandex.ru";
        jar.set_cookie(host, "/auth/login", "id=root; Path=/; Domain=yandex.ru");
        jar.set_cookie(
            host,
            "/auth/login",
            "id=private; Secure; HttpOnly; SameSite=Strict; Max-Age=600; Expires=Thu, 01 Jan 1970 00:00:01 GMT",
        );
        let mut jar: CookieJar = serde_json::from_str(&serde_json::to_string(&jar).unwrap()).unwrap();
        let private = &jar.cookies[1];
        assert!(private.host_only && private.http_only && private.secure);
        assert!(private.expires.is_some());
        assert_eq!(private.same_site.as_deref(), Some("Strict"));
        assert_eq!(jar.header_for(host, "/auth"), "id=private; id=root");
        assert_eq!(jar.header_for(host, "/auth/next"), "id=private; id=root");
        assert_eq!(jar.header_for(host, "/author"), "id=root");
        assert_eq!(jar.header_for("sso.passport.yandex.ru", "/auth"), "id=root");
        jar.set_cookie(host, "/auth/next", "id=; Max-Age=0");
        assert_eq!(jar.header_for(host, "/auth"), "id=root");
        jar.set_cookie(host, "/", "__Host-id=x; Domain=yandex.ru; Path=/; Secure");
        assert_eq!(jar.cookies.len(), 1);
    }

    #[test]
    fn legacy_sessions_keep_working_until_refreshed_or_refused() {
        let mut jar: CookieJar = serde_json::from_str(
            r#"{"cookies":[
            {"name":"Session_id","value":"s","domain":"yandex.ru"},
            {"name":"yandex360session","value":"old","domain":".yandex.ru"}
        ]}"#,
        )
        .unwrap();
        let session = &jar.cookies[0];
        assert!(session.http_only && session.secure && !session.host_only);
        assert_eq!(session.same_site.as_deref(), Some("None"));
        assert_eq!(session.path, "/");
        assert_eq!(session.expires, None);
        assert!(jar.has_session());
        let host = "telemost.360.yandex.ru";
        assert_eq!(jar.header_for(host, "/"), "Session_id=s; yandex360session=old");
        jar.set_cookie(
            "cookier.360.yandex.ru",
            "/",
            "yandex360session=new; Domain=.yandex.ru; Secure",
        );
        let saved: CookieJar = serde_json::from_str(&serde_json::to_string(&jar).unwrap()).unwrap();
        assert_eq!(saved, jar);
        assert_eq!(saved.header_for(host, "/"), "Session_id=s; yandex360session=new");
        assert_eq!(saved.cookies[1].same_site, None);
        assert!(!saved.cookies[1].http_only);
    }

    #[test]
    fn expired_sessions_are_not_sent() {
        let mut jar = CookieJar::default();
        jar.set_cookie("yandex.ru", "/", "Session_id=s; Domain=yandex.ru; Max-Age=600");
        assert!(jar.has_session());
        jar.cookies[0].expires = Some(1);
        assert!(!jar.has_session());
        assert_eq!(jar.header_for("telemost.360.yandex.ru", "/"), "");
    }
}
