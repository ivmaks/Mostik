//! Scheduled messages: the RPCs behind "Send later" of the web client (studied in 3.12.4,
//! `create_scheduled_message` and the rest in `app.js`, their use in `ui.chunk.js`). Telemost
//! keeps the messages and sends each at its time. Everything about their format is here.
//!
//! - `create_scheduled_message {send_at, message_payload}` → the item;
//! - `get_scheduled_messages {chat_id}` → `{items: [item]}`, one chat at a time;
//! - `get_scheduled_messages_hint {chat_id}` → `{has_failed, next_send_at, limits: {chat: {used,
//!   limit}, user: {used, limit}}}`;
//! - `update_scheduled_message {id, send_at?, message_payload?}` → the item: a new time, or the
//!   payload with the "important" and "without sound" marks changed;
//! - `delete_scheduled_message {id}`, `send_scheduled_message_now {id}`.
//!
//! An item is `{id, author_guid, send_at, status, version, created_at, updated_at, failure,
//! client_view, message_payload}`; the web client shows only the statuses `SCHEDULED` and
//! `FAILED`. `send_at` is in milliseconds. A refusal for too many is `chat_limit_exceeded` or
//! `user_limit_exceeded` with `data.limit`. A change on any device comes as the `StateSync`
//! `scheduled_messages_list_changed {chat_id}`.
//!
//! The web client offers "Send later" neither in a thread nor with a file being forwarded; the
//! organization's flag `enableDelayedMessages` turns it on (see [`crate::web::PageParams`]).

use mostik_core::scheduled::{ScheduledHint, ScheduledId, ScheduledMessage};
use mostik_core::{ChatId, Timestamp};
use serde_json::{Value, json};

use crate::convert::uint;

pub const CREATE: &str = "create_scheduled_message";
pub const LIST: &str = "get_scheduled_messages";
pub const HINT: &str = "get_scheduled_messages_hint";
pub const UPDATE: &str = "update_scheduled_message";
pub const DELETE: &str = "delete_scheduled_message";
pub const SEND_NOW: &str = "send_scheduled_message_now";

/// The `StateSync` type of a change of a chat's scheduled messages.
pub const LIST_CHANGED: &str = "scheduled_messages_list_changed";

/// What a refusal to schedule more says: in this chat, or in all of the user's, with the limit
/// when the answer names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    Chat(Option<u64>),
    User(Option<u64>),
}

/// `message_payload`: what the web client would push to send the message now
/// (`buildMessagePayload`), a `ClientMessage` (from [`crate::wire::plain_text`] and
/// [`crate::wire::with_options`]) with `Meta.Origin`, without the fields of the request itself.
pub fn payload(client_message: Value, service_id: Option<&str>) -> Value {
    let mut payload = json!({ "ClientMessage": client_message });
    if let Some(origin) = service_id.and_then(|s| s.parse::<u64>().ok()) {
        payload["Meta"] = json!({ "Origin": origin });
    }
    payload
}

/// Milliseconds, as `send_at` goes, of a time in microseconds.
fn millis(at: Timestamp) -> u64 {
    at / 1000
}

/// `create_scheduled_message`: `payload` (from [`payload`]) to go at `send_at`.
pub fn create(send_at: Timestamp, payload: Value) -> Value {
    json!({ "send_at": millis(send_at), "message_payload": payload })
}

/// `get_scheduled_messages` and `get_scheduled_messages_hint` of a chat.
pub fn of_chat(chat_id: &str) -> Value {
    json!({ "chat_id": chat_id })
}

/// The id as Telemost gave it, from its token; `None` for a token that is not a string or a
/// whole number, which no item of [`parse_item`] has.
fn id_value(id: &ScheduledId) -> Option<Value> {
    serde_json::from_str::<Value>(&id.0)
        .ok()
        .filter(|v| v.is_string() || v.is_u64())
}

/// `delete_scheduled_message` and `send_scheduled_message_now`.
pub fn by_id(id: &ScheduledId) -> Option<Value> {
    Some(json!({ "id": id_value(id)? }))
}

/// `update_scheduled_message` to a new time.
pub fn reschedule(id: &ScheduledId, send_at: Timestamp) -> Option<Value> {
    Some(json!({ "id": id_value(id)?, "send_at": millis(send_at) }))
}

/// `update_scheduled_message` with a changed payload (from [`with_text`]).
pub fn rewrite(id: &ScheduledId, payload: Value) -> Option<Value> {
    Some(json!({ "id": id_value(id)?, "message_payload": payload }))
}

/// The payload with a new text and the people it mentions; the rest (marks, the message it
/// replies to) stays. `None` for a payload without a `Plain`, or with more than a text and a reply
/// ([`ScheduledMessage::attachments`]): how its text would change is not known.
pub fn with_text(payload: &Value, text: &str) -> Option<Value> {
    let mut payload = payload.clone();
    let plain = payload.pointer_mut("/ClientMessage/Plain")?;
    if attachments(plain) {
        return None;
    }
    plain
        .as_object_mut()?
        .insert("Text".into(), json!({ "MessageText": text }));
    crate::wire::mention(plain, text);
    Some(payload)
}

/// What a `Plain` of a text, maybe a reply, has; anything else is more than Mostik changes the text of.
const TEXT_ONLY: &[&str] = &[
    "ChatId",
    "PayloadId",
    "Text",
    "MentionedUserIds",
    "IsImportant",
    "ForwardedMessageRefs",
    "ForwardedMessageStyles",
    "CustomPayload",
];

/// The `Plain` carries more than a text and a reply: images (`Gallery`, `Image`), a file
/// (`MiscFile`), a sticker, a poll, or what Mostik does not know.
fn attachments(plain: &Value) -> bool {
    plain
        .as_object()
        .is_none_or(|o| o.keys().any(|k| !TEXT_ONLY.contains(&k.as_str())))
}

/// One item of the list or an answer, as the UI shows it. `None` for a status the web client
/// does not show either, or an item without its id, time or chat.
pub fn parse_item(item: &Value) -> Option<ScheduledMessage> {
    let failed = match item.get("status")?.as_str()? {
        "SCHEDULED" => false,
        "FAILED" => true,
        _ => return None,
    };
    let id = item.get("id").filter(|v| v.is_string() || v.is_u64())?;
    let send_at = item
        .get("send_at")
        .and_then(|v| uint(v).or_else(|| v.as_str()?.parse().ok()))?;
    // What was sent is the payload; the server's view of it serves when there is none.
    let message = item
        .pointer("/message_payload/ClientMessage")
        .or_else(|| item.pointer("/client_view/ClientMessage"))?;
    let plain = message.get("Plain")?;
    let text = plain
        .pointer("/Gallery/Text")
        .or_else(|| plain.pointer("/Text/MessageText"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some(ScheduledMessage {
        id: ScheduledId(id.to_string()),
        chat_id: ChatId(plain.get("ChatId")?.as_str()?.to_owned()),
        send_at: send_at.saturating_mul(1000).min(crate::convert::MAX_SAFE_INTEGER),
        text: text.to_owned(),
        important: plain.get("IsImportant").and_then(Value::as_bool).unwrap_or(false),
        silent: message.get("NotificationBehaviour").and_then(Value::as_u64) == Some(3),
        failed,
        reply: plain.get("ForwardedMessageRefs").is_some(),
        attachments: attachments(plain),
        payload_id: plain.get("PayloadId").and_then(Value::as_str).map(str::to_owned),
    })
}

/// The payload of an item, to change its text with [`with_text`].
pub fn item_payload(item: &Value) -> Option<&Value> {
    item.get("message_payload")
        .filter(|p| p.pointer("/ClientMessage/Plain").is_some())
}

/// The item of an answer to `create_scheduled_message` or `update_scheduled_message`.
pub fn answered_item(reply: &Value) -> Option<&Value> {
    reply.get("data")
}

/// The list of `get_scheduled_messages`, soonest first. `None` for an answer without one.
pub fn parse_list(reply: &Value) -> Option<Vec<ScheduledMessage>> {
    let items = reply.pointer("/data/items")?.as_array()?;
    let mut list: Vec<_> = items.iter().filter_map(parse_item).collect();
    list.sort_by_key(|m| m.send_at);
    Some(list)
}

/// Whether a list has the message sent with a payload id (see [`find_sent`]).
#[derive(Debug, PartialEq)]
pub enum Sent {
    Found(ScheduledMessage),
    Missing,
    /// The answer has no list, or has the message in a form not read: not known.
    NotRead,
}

/// The message of a `get_scheduled_messages` answer that was sent with `payload_id`: an earlier
/// `create_scheduled_message` of it was taken though its answer did not come.
pub fn find_sent(reply: &Value, payload_id: &str) -> Sent {
    let Some(items) = reply.pointer("/data/items").and_then(Value::as_array) else {
        return Sent::NotRead;
    };
    // The item has the payload as it went, or as the chat shows it, or both.
    let found = items.iter().find(|item| {
        [
            "/message_payload/ClientMessage/Plain/PayloadId",
            "/client_view/ClientMessage/Plain/PayloadId",
        ]
        .iter()
        .any(|at| item.pointer(at).and_then(Value::as_str) == Some(payload_id))
    });
    match found.map(parse_item) {
        None => Sent::Missing,
        Some(Some(m)) => Sent::Found(m),
        Some(None) => Sent::NotRead,
    }
}

/// The raw item with id `id` of a `get_scheduled_messages` answer.
pub fn find_item<'a>(reply: &'a Value, id: &ScheduledId) -> Option<&'a Value> {
    let id = id_value(id)?;
    reply
        .pointer("/data/items")?
        .as_array()?
        .iter()
        .find(|item| item.get("id") == Some(&id))
}

/// The answer of `get_scheduled_messages_hint`. Without the counts, a chat with a message coming
/// counts one.
pub fn parse_hint(reply: &Value) -> Option<ScheduledHint> {
    let data = reply.get("data")?.as_object()?;
    let count = |path: &str| {
        reply
            .pointer(path)
            .and_then(uint)
            .map(|n| n.min(u64::from(u32::MAX)) as u32)
    };
    let next = data.get("next_send_at").is_some_and(|v| !v.is_null());
    let failed = data.get("has_failed").and_then(Value::as_bool).unwrap_or(false);
    Some(ScheduledHint {
        enabled: true,
        count: count("/data/limits/chat/used").unwrap_or(u32::from(next || failed)),
        failed,
        limit: count("/data/limits/chat/limit"),
        total: count("/data/limits/user/used"),
    })
}

/// A refusal to schedule more, from an error answer.
pub fn full(reply: &Value) -> Option<Full> {
    let limit = reply.pointer("/data/limit").and_then(uint);
    match reply.pointer("/data/code")?.as_str()? {
        "chat_limit_exceeded" => Some(Full::Chat(limit)),
        "user_limit_exceeded" => Some(Full::User(limit)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire;

    fn id(json: &str) -> ScheduledId {
        ScheduledId(json.to_owned())
    }

    /// The payload is the push body of the message without the request's own fields, as the web
    /// client builds it; the time goes in milliseconds.
    #[test]
    fn create_carries_the_message_as_it_would_be_pushed() {
        let msg = wire::with_options(wire::plain_text("0/0/c", "p1", "hi"), wire::Notify::Muted, true);
        let body = create(1_766_131_200_000_000, payload(msg, Some("42")));
        assert_eq!(
            body,
            json!({
                "send_at": 1_766_131_200_000u64,
                "message_payload": {
                    "ClientMessage": {
                        "Plain": {"ChatId": "0/0/c", "PayloadId": "p1", "Text": {"MessageText": "hi"},
                            "IsImportant": true},
                        "NotificationBehaviour": 3
                    },
                    "Meta": {"Origin": 42}
                }
            })
        );
        // No `Meta` without a numeric service id.
        assert!(payload(json!({}), None).get("Meta").is_none());
        assert!(payload(json!({}), Some("abc")).get("Meta").is_none());
    }

    #[test]
    fn requests_send_the_id_back_as_it_came() {
        assert_eq!(by_id(&id("\"a-1\"")), Some(json!({"id": "a-1"})));
        assert_eq!(by_id(&id("42")), Some(json!({"id": 42})));
        assert_eq!(by_id(&id("18446744073709551615")), Some(json!({"id": u64::MAX})));
        assert_eq!(by_id(&id("{}")), None);
        assert_eq!(by_id(&id("-1")), None);
        assert_eq!(
            reschedule(&id("7"), 1_766_131_200_123_456),
            Some(json!({"id": 7, "send_at": 1_766_131_200_123u64}))
        );
        assert_eq!(
            rewrite(&id("7"), json!({"x": 1})),
            Some(json!({"id": 7, "message_payload": {"x": 1}}))
        );
        assert_eq!(of_chat("0/0/c"), json!({"chat_id": "0/0/c"}));
    }

    fn item(status: &str, plain: Value) -> Value {
        json!({
            "id": "s1", "author_guid": "me", "send_at": 1_766_131_200_000u64, "status": status,
            "version": 1, "created_at": 1, "updated_at": 1,
            "client_view": {"ClientMessage": {"Plain": plain.clone()}, "ServerMessageInfo": {"Timestamp": 0}},
            "message_payload": {"ClientMessage": {"Plain": plain, "NotificationBehaviour": 3}}
        })
    }

    #[test]
    fn items_read_as_the_ui_shows_them() {
        let plain = json!({"ChatId": "0/0/c", "PayloadId": "p", "Text": {"MessageText": "hi @u1"},
            "MentionedUserIds": ["u1"], "IsImportant": true});
        let m = parse_item(&item("SCHEDULED", plain.clone())).unwrap();
        assert_eq!(m.id, id("\"s1\""));
        assert_eq!(m.chat_id, ChatId("0/0/c".into()));
        assert_eq!(m.send_at, 1_766_131_200_000_000);
        assert_eq!(m.text, "hi @u1");
        assert_eq!(m.payload_id.as_deref(), Some("p"));
        assert!(m.important && m.silent && !m.failed && !m.reply && !m.attachments);
        assert!(parse_item(&item("FAILED", plain.clone())).unwrap().failed);
        // Statuses the web client does not show (sent, being sent) are left out.
        assert_eq!(parse_item(&item("SENT", plain.clone())), None);
        // A numeric id keeps its kind; a time may come as a string.
        let mut numeric = item("SCHEDULED", plain.clone());
        numeric["id"] = json!(9_007_199_254_740_993u64);
        numeric["send_at"] = json!("1766131200000");
        let m = parse_item(&numeric).unwrap();
        assert_eq!(m.id, id("9007199254740993"));
        assert_eq!(by_id(&m.id), Some(json!({"id": 9_007_199_254_740_993u64})));
        assert_eq!(m.send_at, 1_766_131_200_000_000);
        // Without a payload, the server's view tells; images are more than text.
        let mut gallery = item(
            "SCHEDULED",
            json!({"ChatId": "0/0/c", "Gallery": {"Items": [], "Text": "caption"}}),
        );
        gallery.as_object_mut().unwrap().remove("message_payload");
        let m = parse_item(&gallery).unwrap();
        assert_eq!(m.text, "caption");
        assert!(m.attachments && !m.reply && !m.silent && !m.important);
    }

    /// A file of the web client is `MiscFile`; a reply is no attachment; what Mostik does not know
    /// counts as one.
    #[test]
    fn files_and_unknown_content_are_attachments_a_reply_is_not() {
        let file = json!({"ChatId": "0/0/c", "MiscFile": {"FileInfo": {"Id": "f", "Name": "a.pdf"}}});
        let m = parse_item(&item("SCHEDULED", file)).unwrap();
        assert!(m.attachments && m.text.is_empty());
        let reply = json!({"ChatId": "0/0/c", "Text": {"MessageText": "yes"},
            "ForwardedMessageRefs": [{"ChatId": "0/0/c", "Timestamp": 5}], "ForwardedMessageStyles": [{"Quote": "q"}]});
        let m = parse_item(&item("SCHEDULED", reply)).unwrap();
        assert!(m.reply && !m.attachments);
        let unknown = json!({"ChatId": "0/0/c", "Text": {"MessageText": "x"}, "Poll2": {}});
        assert!(parse_item(&item("SCHEDULED", unknown)).unwrap().attachments);
    }

    /// The answer of a create was lost: the list finds the message by its payload id.
    #[test]
    fn a_message_whose_answer_was_lost_is_found_by_its_payload_id() {
        let plain = |id: &str| json!({"ChatId": "0/0/c", "PayloadId": id, "Text": {"MessageText": "x"}});
        let mut other = item("SCHEDULED", plain("p-other"));
        other["id"] = json!("s0");
        let reply = json!({"status": "ok", "data": {"items": [other, item("SCHEDULED", plain("p-mine"))]}});
        assert!(matches!(find_sent(&reply, "p-mine"), Sent::Found(m) if m.id == id("\"s1\"")));
        assert_eq!(find_sent(&reply, "p-none"), Sent::Missing);
        // Only the chat's view has the payload id.
        let mut viewed = item("SCHEDULED", plain("p-viewed"));
        viewed.as_object_mut().unwrap().remove("message_payload");
        let reply = json!({"status": "ok", "data": {"items": [viewed]}});
        assert!(matches!(find_sent(&reply, "p-viewed"), Sent::Found(_)));
        // No list, or the message in a form not read: not known whether it was taken.
        assert_eq!(find_sent(&json!({"status": "ok", "data": {}}), "p-mine"), Sent::NotRead);
        let mut odd = item("SCHEDULED", plain("p-odd"));
        odd["send_at"] = json!("soon");
        let reply = json!({"status": "ok", "data": {"items": [odd]}});
        assert_eq!(find_sent(&reply, "p-odd"), Sent::NotRead);
    }

    #[test]
    fn the_list_comes_soonest_first() {
        let plain = json!({"ChatId": "0/0/c", "Text": {"MessageText": "x"}});
        let mut late = item("SCHEDULED", plain.clone());
        late["id"] = json!("late");
        late["send_at"] = json!(2_000);
        let mut soon = item("SCHEDULED", plain.clone());
        soon["id"] = json!("soon");
        soon["send_at"] = json!(1_000);
        let reply = json!({"status": "ok", "data": {"items": [late, item("SENT", plain), soon]}});
        let list = parse_list(&reply).unwrap();
        assert_eq!(
            list.iter().map(|m| m.id.0.as_str()).collect::<Vec<_>>(),
            ["\"soon\"", "\"late\""]
        );
        assert!(find_item(&reply, &id("\"late\"")).is_some());
        assert!(find_item(&reply, &id("\"gone\"")).is_none());
        assert_eq!(parse_list(&json!({"status": "ok", "data": {}})), None);
    }

    #[test]
    fn a_new_text_keeps_the_rest_and_mentions_anew() {
        let plain = json!({"ChatId": "0/0/c", "PayloadId": "p", "Text": {"MessageText": "hi @u1"},
            "MentionedUserIds": ["u1"], "IsImportant": true});
        let it = item("SCHEDULED", plain);
        let changed = with_text(item_payload(&it).unwrap(), "bye").unwrap();
        assert_eq!(
            changed,
            json!({"ClientMessage": {"Plain": {"ChatId": "0/0/c", "PayloadId": "p",
                "Text": {"MessageText": "bye"}, "IsImportant": true}, "NotificationBehaviour": 3}})
        );
        // A reply keeps what it replies to; with images the text is not changed here.
        let reply = json!({"ClientMessage": {"Plain": {"ChatId": "c", "Text": {"MessageText": "old"},
            "ForwardedMessageRefs": [{"ChatId": "c", "Timestamp": 5}]}}});
        assert_eq!(
            with_text(&reply, "new").unwrap()["ClientMessage"]["Plain"],
            json!({"ChatId": "c", "Text": {"MessageText": "new"}, "ForwardedMessageRefs": [{"ChatId": "c", "Timestamp": 5}]})
        );
        let gallery = json!({"ClientMessage": {"Plain": {"ChatId": "c", "Gallery": {"Items": [1], "Text": "old"}}}});
        assert_eq!(with_text(&gallery, "new"), None);
        assert_eq!(with_text(&json!({"ClientMessage": {}}), "x"), None);
    }

    #[test]
    fn the_hint_counts_the_chat_and_its_limit() {
        let reply = json!({"status": "ok", "data": {"has_failed": false, "next_send_at": 5,
            "limits": {"chat": {"used": 2, "limit": 10}, "user": {"used": 5, "limit": 100}}}});
        assert_eq!(
            parse_hint(&reply),
            Some(ScheduledHint {
                enabled: true,
                count: 2,
                failed: false,
                limit: Some(10),
                total: Some(5)
            })
        );
        let bare = json!({"status": "ok", "data": {"has_failed": true}});
        assert_eq!(
            parse_hint(&bare),
            Some(ScheduledHint {
                enabled: true,
                count: 1,
                failed: true,
                limit: None,
                total: None
            })
        );
        let none = json!({"status": "ok", "data": {"has_failed": false, "next_send_at": null}});
        assert_eq!(parse_hint(&none).unwrap().count, 0);
        assert_eq!(parse_hint(&json!({"status": "ok"})), None);
    }

    #[test]
    fn refusals_for_too_many_name_their_limit() {
        let chat = json!({"status": "error", "data": {"code": "chat_limit_exceeded", "limit": 20}});
        assert_eq!(full(&chat), Some(Full::Chat(Some(20))));
        let user = json!({"status": "error", "data": {"code": "user_limit_exceeded", "limit": 100}});
        assert_eq!(full(&user), Some(Full::User(Some(100))));
        // Without a number the limit is not made up.
        let bare = json!({"status": "error", "data": {"code": "chat_limit_exceeded"}});
        assert_eq!(full(&bare), Some(Full::Chat(None)));
        assert_eq!(full(&json!({"status": "error", "data": {"code": "bad_request"}})), None);
    }
}
