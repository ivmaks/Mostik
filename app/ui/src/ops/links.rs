//! Links: message links, and opening a link from a message in Mostik or in the browser.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::Ctx;
use crate::bridge;

use super::chats::jump_to_message;
use super::report;

/// Message link, like "Copy link" in Slack: the web client route `/chats/<chat>/<time>`. That of a
/// reply is its thread's parent's with the reply's time besides, for Mostik: the route has no place
/// for it.
pub fn message_link(m: &Message) -> String {
    link_to(
        &String::from(js_sys::encode_uri_component(&m.chat_id.0)),
        m.ts,
        m.thread_parent,
    )
}

/// The link to message `ts` of the chat with encoded ID `chat`, a reply in the thread of `parent`.
pub(super) fn link_to(chat: &str, ts: Timestamp, parent: Option<Timestamp>) -> String {
    match parent {
        Some(parent) => format!("{LINK_BASE}/chats/{chat}/{parent}?{REPLY}{ts}"),
        None => format!("{LINK_BASE}/chats/{chat}/{ts}"),
    }
}

/// What the time of a reply comes after in a link to it.
const REPLY: &str = "reply=";

const LINK_BASE: &str = "https://messenger.360.yandex.ru";

/// Telemost message link → `(chat, time, time of the thread's parent)`, so that it opens in Mostik
/// rather than in the browser.
fn parse_message_link(url: &str) -> Option<(ChatId, Timestamp, Option<Timestamp>)> {
    let (url, reply) = split_reply(url);
    let (chat, ts) = split_message_link(url)?;
    let chat = ChatId(String::from(js_sys::decode_uri_component(chat).ok()?));
    Some(match reply {
        Some(reply) => (chat, reply, Some(ts)),
        None => (chat, ts, None),
    })
}

/// A link without its query, and the time of the reply the query names ([`link_to`]).
pub(super) fn split_reply(url: &str) -> (&str, Option<Timestamp>) {
    let Some((link, query)) = url.split_once('?') else {
        return (url, None);
    };
    let reply = query.split('&').find_map(|part| part.strip_prefix(REPLY)?.parse().ok());
    (link, reply)
}

/// `(encoded chat, time)` of a message link. Accepts `/chats/<chat>/<time>` with an optional
/// `/chat` prefix and an optional `#` route, as the web clients write it.
pub(super) fn split_message_link(url: &str) -> Option<(&str, Timestamp)> {
    let rest = ["https://messenger.360.yandex.ru", "https://telemost.360.yandex.ru"]
        .iter()
        .find_map(|base| url.strip_prefix(base))?;
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    // Only a whole `chat` segment is a prefix: `chats/…` must stay intact.
    let rest = rest
        .strip_prefix("chat/")
        .or_else(|| rest.strip_prefix("chat#"))
        .unwrap_or(rest);
    let rest = rest.trim_start_matches('#').trim_start_matches('/');
    let rest = rest.strip_prefix("chats/")?;
    let (chat, ts) = rest.split_once('/')?;
    (!chat.is_empty()).then_some(())?;
    Some((chat, ts.trim_end_matches('/').parse().ok()?))
}

/// A link from a message: in the app it opens in the default browser, in the demo in a new tab.
pub fn open_url(c: Ctx, url: String) {
    if let Some((chat, ts, parent)) = parse_message_link(&url)
        && c.snap.with_untracked(|s| s.chat(&chat).is_some())
    {
        return jump_to_message(c, chat, ts, parent);
    }
    if !c.live {
        let _ = window().open_with_url_and_target(&url, "_blank");
        return;
    }
    spawn_local(async move {
        if let Err(e) = bridge::open_url(&url).await {
            report(c, super::in_own_words(&e));
        }
    });
}
