//! Presence: people's availability and statuses, the user's own status, and the heartbeat that
//! keeps the user online.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use mostik_core::UserId;
use mostik_ipc::cmd::{self, Args, GuidsArgs, Out, StatusArgs};
use mostik_yandex::convert;
use mostik_yandex::wire::request_id;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::{AppState, Live, live, push};
use crate::call;

async fn subscribe_body(live: &Live, extra: Value) -> Result<Value, String> {
    let sub = live
        .xiva
        .wait_subscription(Duration::from_secs(5))
        .await
        .ok_or("no Xiva subscription")?;
    let mut body = json!({
        "RequestId": request_id(),
        "ClientTransportId": { "XivaSubscriptionId": sub },
        "UserAgent": live.user_agent,
        "TtlMcs": 600_000_000u64,
    });
    if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
        b.extend(e.clone());
    }
    Ok(body)
}

/// Presence and statuses of people. The subscription also enables pushes of their changes for 10 minutes:
/// all changes of the status, but of the heartbeats only those of a focused window (see [`start_heartbeat`]).
#[tauri::command]
pub async fn presence(
    state: tauri::State<'_, AppState>,
    args: Args<cmd::Presence>,
) -> Result<Out<cmd::Presence>, String> {
    let GuidsArgs { guids } = args;
    let live = live(&state).await?;
    let guids: Vec<String> = guids.into_iter().take(cmd::PRESENCE_MAX).map(|g| g.0).collect();
    let mut out: BTreeMap<String, mostik_core::PresenceInfo> = BTreeMap::new();
    // The people whose statuses did not come: without one a person would be shown with none set.
    let mut unknown: BTreeSet<String> = BTreeSet::new();
    for chunk in guids.chunks(50) {
        let body = subscribe_body(&live, json!({ "ToGuids": chunk, "MessageBodyTypes": [26] })).await?;
        match live.xiva.call("subscribe", &body, 20).await {
            Ok(v) => {
                for p in convert::statuses_from_subscribe(&v) {
                    out.insert(p.user.0.clone(), p);
                }
            }
            Err(e) => {
                eprintln!("presence: no statuses of {} people: {e}", chunk.len());
                unknown.extend(chunk.iter().cloned());
            }
        }
    }
    // Their heartbeats are asked for all the same: they keep a person online.
    let mut heard = vec![];
    for chunk in guids.chunks(10) {
        let jobs = chunk.iter().map(|g| {
            let live = live.clone();
            let g = g.clone();
            async move {
                let body = subscribe_body(&live, json!({ "ToGuid": g, "MessageBodyType": 2 }))
                    .await
                    .ok()?;
                let v = live.xiva.call("subscribe", &body, 20).await.ok()?;
                Some((g, convert::heartbeat_ago_ms(&v), Instant::now()))
            }
        });
        heard.extend(futures_util::future::join_all(jobs).await.into_iter().flatten());
    }
    let heard = heard.into_iter().map(|(g, ago, at)| (g, ago, at.elapsed()));
    Ok(with_heartbeats(out, &unknown, heard))
}

/// The statuses that came with the heartbeats `heard`: each with how long ago it was and how long ago
/// that was told, for the whole answer is late by the slowest of the requests.
fn with_heartbeats(
    mut out: BTreeMap<String, mostik_core::PresenceInfo>,
    unknown: &BTreeSet<String>,
    heard: impl Iterator<Item = (String, Option<u64>, Duration)>,
) -> Vec<mostik_core::PresenceInfo> {
    for (g, ago, told) in heard {
        let ago = ago.map(|ms| ms.saturating_add(told.as_millis() as u64));
        out.entry(g.clone())
            .or_insert(mostik_core::PresenceInfo {
                status_unknown: unknown.contains(&g),
                user: UserId(g),
                heartbeat_ago_ms: None,
                availability: Default::default(),
                status: None,
            })
            .heartbeat_ago_ms = ago;
    }
    out.into_values().collect()
}

/// Own availability and status: `availability` 0–3, emoji and text (empty means no status),
/// `duration` is the number of seconds after which Telemost resets the status itself.
#[tauri::command]
pub async fn set_status(
    state: tauri::State<'_, AppState>,
    args: Args<cmd::SetStatus>,
) -> Result<Out<cmd::SetStatus>, String> {
    let StatusArgs {
        availability,
        emoji,
        text,
        duration,
    } = args;
    let live = live(&state).await?;
    // As the official web client does: "Do not disturb" also turns notifications off
    // (`NotificationMode` 1), on every device of the user.
    let dnd = availability == mostik_core::Availability::DoNotDisturb.code();
    let mut status = json!({ "Availability": availability, "NotificationMode": u64::from(dnd) });
    if !emoji.trim().is_empty() || !text.trim().is_empty() {
        status["CustomStatus"] = json!({ "Emoji": emoji.trim(), "Text": text.trim() });
    }
    if let Some(d) = duration.filter(|d| *d > 0) {
        status["Duration"] = json!(d);
    }
    // Telemost answers with the `status` bucket, which says whether notifications are paused.
    push(&live, json!({ "UserStatus": status })).await?;
    Ok(())
}

/// After a call: if Telemost still shows "In meeting" a few seconds after the window closed (the
/// page had no chance to say goodbye), take that status off. A status the user set stays.
pub fn clear_meeting_status_later(app: AppHandle) {
    // A call opened in the meantime, in the window or in the browser, has its own status.
    let opens = call::opens(&app);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(8)).await;
        if call::opens(&app) != opens || call::info(&app).is_some() {
            return;
        }
        let state = app.state::<AppState>();
        let Ok(live) = live(&state).await else { return };
        let me = std::slice::from_ref(&live.me.0);
        let Ok(body) = subscribe_body(&live, json!({ "ToGuids": me, "MessageBodyTypes": [26] })).await else {
            return;
        };
        let Ok(v) = live.xiva.call("subscribe", &body, 20).await else {
            return;
        };
        let Some(status) = convert::own_user_status(&v, &live.me).filter(|s| convert::is_meeting_status(s)) else {
            return;
        };
        let availability = status.get("Availability").and_then(Value::as_u64).unwrap_or(0);
        match push(&live, json!({ "UserStatus": { "Availability": availability } })).await {
            Ok(_) => eprintln!("call: cleared the meeting status left after the call"),
            Err(e) => eprintln!("call: could not clear the meeting status: {e}"),
        }
    });
}

/// How often Mostik says you are online, as the web client does (`heartbeat_send_interval_ms`):
/// there a person is online for a minute after the last one, so once a minute made them blink.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);

/// How soon the heartbeat is tried again while there is no connection.
const HEARTBEAT_RETRY: Duration = Duration::from_secs(5);

/// Tells Telemost that you are online: "active" if the window is focused, otherwise "background".
/// Telemost pushes only the "active" ones to other people (checked on 2026-12-16): the
/// "background" ones they find when they ask, see [`presence`].
pub(super) fn start_heartbeat(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.heartbeat_running.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<AppState>();
            let pause = if let Ok(live) = live(&state).await {
                let focused = app
                    .get_webview_window("main")
                    .and_then(|w| w.is_focused().ok())
                    .unwrap_or(false);
                if let Err(e) = push(&live, json!({ "Heartbeat": { "Type": if focused { 2 } else { 1 } } })).await {
                    eprintln!("heartbeat: {e}");
                }
                HEARTBEAT_EVERY
            } else {
                HEARTBEAT_RETRY
            };
            tokio::time::sleep(pause).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A heartbeat told early in a slow poll is as old as it is when the poll answers, and a person
    /// whose status did not come keeps the one they have.
    #[test]
    fn heartbeats_age_till_the_answer_and_a_missing_status_is_unknown() {
        let status = mostik_core::PresenceInfo {
            user: UserId("anna".into()),
            heartbeat_ago_ms: None,
            availability: mostik_core::Availability::Away,
            status: None,
            status_unknown: false,
        };
        let out = BTreeMap::from([("anna".to_owned(), status.clone())]);
        let unknown = BTreeSet::from(["boris".to_owned()]);
        let heard = [
            ("anna".to_owned(), Some(20_000), Duration::from_secs(180)),
            ("boris".to_owned(), Some(1_000), Duration::from_millis(5)),
            ("vera".to_owned(), None, Duration::ZERO),
        ];
        let list = with_heartbeats(out, &unknown, heard.into_iter());
        let of = |id: &str| list.iter().find(|p| p.user.0 == id).unwrap();
        assert_eq!(
            of("anna"),
            &mostik_core::PresenceInfo {
                heartbeat_ago_ms: Some(200_000),
                ..status
            }
        );
        assert_eq!(
            (of("boris").heartbeat_ago_ms, of("boris").status_unknown),
            (Some(1_005), true)
        );
        assert_eq!((of("vera").heartbeat_ago_ms, of("vera").status_unknown), (None, false));
    }
}
