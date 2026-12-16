//! A minimal Chrome DevTools Protocol client over `--remote-debugging-pipe`.
//!
//! Chromium reads commands from fd 3 and writes replies and events to fd 4; each message is
//! a JSON object followed by a NUL byte. A pipe, unlike `--remote-debugging-port`, is not
//! reachable by other local processes, so nobody else can drive the call window.
//!
//! Events (`Page.frameNavigated` now, `Runtime.bindingCalled` for call recording later) come
//! out of a channel that [`Cdp::start`] returns.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// How long to wait for a reply before giving up on a command.
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_FRAME: usize = 2 * 1024 * 1024;
const MAX_EVENT: usize = 64 * 1024;
const EVENT_QUEUE: usize = 64;
const COMMAND_QUEUE: usize = 16;

/// Internal notification to forget navigation and context state after skipping an unknown frame.
pub const EVENTS_SKIPPED: &str = "Mostik.eventsSkipped";

/// A protocol event: `method` and `params`.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub method: String,
    pub params: Value,
}

pub struct Cdp {
    writer: mpsc::Sender<(u64, Vec<u8>)>,
    next_id: AtomicU64,
    pending: Pending,
    closed: Arc<AtomicBool>,
    main_frame: Arc<OnceLock<String>>,
}

impl Cdp {
    /// Starts the reader thread. `on_close` runs on that thread once the browser closes its end
    /// of the pipe, that is, when the browser exits; then the event channel closes too.
    pub fn start(
        reader: PipeReader,
        mut writer: PipeWriter,
        on_close: impl FnOnce() + Send + 'static,
    ) -> (Arc<Self>, mpsc::Receiver<Event>) {
        let (events, events_rx) = mpsc::channel(EVENT_QUEUE);
        let (commands, mut write_rx) = mpsc::channel::<(u64, Vec<u8>)>(COMMAND_QUEUE);
        let pending: Pending = Arc::default();
        let closed = Arc::new(AtomicBool::new(false));
        let cdp = Arc::new(Self {
            writer: commands,
            next_id: AtomicU64::new(1),
            pending: pending.clone(),
            closed: closed.clone(),
            main_frame: Arc::default(),
        });
        let writing = pending.clone();
        std::thread::Builder::new()
            .name("cdp-writer".into())
            .spawn(move || {
                while let Some((id, bytes)) = write_rx.blocking_recv() {
                    let still_needed = writing.lock().is_ok_and(|p| p.contains_key(&id));
                    if still_needed && writer.write_all(&bytes).is_err() {
                        return;
                    }
                }
            })
            .expect("could not start the CDP writer thread");
        let main_frame = cdp.main_frame.clone();
        std::thread::Builder::new()
            .name("cdp-reader".into())
            .spawn(move || {
                read_loop(BufReader::new(reader), &pending, &events, &main_frame);
                drop(events);
                closed.store(true, Ordering::SeqCst);
                // Whoever still waits gets an error instead of a timeout.
                for (_, tx) in pending.lock().map(|mut p| std::mem::take(&mut *p)).unwrap_or_default() {
                    let _ = tx.send(Err("the call window was closed".into()));
                }
                on_close();
            })
            .expect("could not start the CDP reader thread");
        (cdp, events_rx)
    }

    /// Filter subframe events before they reach the call watcher.
    pub fn track_main_frame(&self, frame: &str) {
        let _ = self.main_frame.set(frame.to_owned());
    }

    /// Whether the browser has exited.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Sends a command and waits for its result. `session` addresses a page attached
    /// with `Target.attachToTarget` (`flatten: true`); without it the browser itself answers.
    pub async fn send(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value, String> {
        if self.is_closed() {
            return Err("the call window was closed".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let mut bytes = serde_json::to_vec(&msg).map_err(|e| e.to_string())?;
        bytes.push(0);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().map_err(|e| e.to_string())?.insert(id, tx);
        let _pending = Command {
            id,
            pending: &self.pending,
        };
        self.writer.try_send((id, bytes)).map_err(|e| {
            format!(
                "{method}: {}",
                if matches!(e, mpsc::error::TrySendError::Full(_)) {
                    "the command queue is full"
                } else {
                    "the call window was closed"
                }
            )
        })?;
        match tokio::time::timeout(TIMEOUT, rx).await {
            Ok(Ok(result)) => result.map_err(|e| format!("{method}: {e}")),
            Ok(Err(_)) => Err(format!("{method}: no reply")),
            Err(_) => Err(format!("{method}: timed out")),
        }
    }
}

struct Command<'a> {
    id: u64,
    pending: &'a Pending,
}

impl Drop for Command<'_> {
    fn drop(&mut self) {
        if let Ok(mut p) = self.pending.lock() {
            p.remove(&self.id);
        }
    }
}

fn read_loop(mut reader: impl BufRead, pending: &Pending, events: &mpsc::Sender<Event>, main_frame: &OnceLock<String>) {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.by_ref().take(MAX_FRAME as u64 + 1).read_until(0, &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) if n > MAX_FRAME => {
                // Chromium puts the method first, before any large parameters. Only losing a
                // state update can make the watcher's navigation or context information stale.
                if buf
                    .strip_prefix(br#"{"method":""#)
                    .and_then(|rest| rest.split(|&b| b == b'"').next())
                    .is_some_and(changes_watcher_state)
                {
                    skip_event_state(events);
                }
                if buf.last() != Some(&0) && !reader.skip_until(0).is_ok_and(|n| n > 0) {
                    return;
                }
                continue;
            }
            Ok(_) if buf.pop() == Some(0) => {}
            Ok(_) => return,
        }
        match parse(&buf) {
            Some(Incoming::Reply(id, result)) => {
                if let Some(tx) = pending.lock().ok().and_then(|mut p| p.remove(&id)) {
                    let _ = tx.send(result);
                }
            }
            Some(Incoming::Event(e)) if relevant(&e, main_frame.get().map(String::as_str)) => {
                if buf.len() > MAX_EVENT {
                    if changes_watcher_state(e.method.as_bytes()) {
                        skip_event_state(events);
                    }
                } else if e.method == "Runtime.bindingCalled" {
                    // Click requests can be shed under load. They do not update watcher state.
                    let _ = events.try_send(e);
                } else {
                    // The reader has its own thread. Keep state updates in order and apply
                    // backpressure rather than ending the call when the watcher falls behind.
                    let _ = events.blocking_send(e);
                }
            }
            _ => {}
        }
    }
}

fn changes_watcher_state(method: &[u8]) -> bool {
    matches!(method, b"Page.frameNavigated" | b"Page.navigatedWithinDocument")
        || method.starts_with(b"Runtime.executionContext")
}

fn skip_event_state(events: &mpsc::Sender<Event>) {
    let _ = events.blocking_send(Event {
        method: EVENTS_SKIPPED.into(),
        params: Value::Null,
    });
}

fn relevant(event: &Event, main_frame: Option<&str>) -> bool {
    let Some(main_frame) = main_frame else { return true };
    let frame = match event.method.as_str() {
        "Page.frameNavigated" => &event.params["frame"]["id"],
        "Page.navigatedWithinDocument" => &event.params["frameId"],
        "Runtime.executionContextCreated" => &event.params["context"]["auxData"]["frameId"],
        _ => return true,
    };
    frame.as_str() == Some(main_frame)
}

#[derive(Debug)]
enum Incoming {
    /// Reply to a command: its id and either `result` or the `error` message.
    Reply(u64, Result<Value, String>),
    Event(Event),
}

fn parse(bytes: &[u8]) -> Option<Incoming> {
    let msg: Value = serde_json::from_slice(bytes).ok()?;
    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
        let result = match msg.get("error") {
            Some(e) => Err(e
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| e.to_string(), str::to_owned)),
            None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
        };
        return Some(Incoming::Reply(id, result));
    }
    let method = msg.get("method")?.as_str()?;
    let watched = matches!(
        method,
        "Page.frameNavigated"
            | "Page.navigatedWithinDocument"
            | "Runtime.bindingCalled"
            | "Runtime.executionContextCreated"
            | "Runtime.executionContextsCleared"
    );
    let paused_in_test = cfg!(test) && method == "Fetch.requestPaused";
    if !watched && !paused_in_test {
        return None;
    }
    Some(Incoming::Event(Event {
        method: method.to_owned(),
        params: msg.get("params").cloned().unwrap_or(Value::Null),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_with_result() {
        let Some(Incoming::Reply(id, r)) = parse(br#"{"id":7,"result":{"targetId":"A"}}"#) else {
            panic!("not a reply");
        };
        assert_eq!(id, 7);
        assert_eq!(r.unwrap()["targetId"], "A");
    }

    #[test]
    fn reply_with_error() {
        let Some(Incoming::Reply(id, r)) = parse(br#"{"id":3,"error":{"code":-32000,"message":"No target"}}"#) else {
            panic!("not a reply");
        };
        assert_eq!(id, 3);
        assert_eq!(r.unwrap_err(), "No target");
    }

    #[test]
    fn events_carry_method_and_params() {
        let Some(Incoming::Event(e)) =
            parse(br#"{"method":"Page.frameNavigated","params":{"frame":{}},"sessionId":"S"}"#)
        else {
            panic!("not an event");
        };
        assert_eq!(e.method, "Page.frameNavigated");
        assert_eq!(e.params, json!({"frame": {}}));
        assert!(parse(b"not json").is_none());
        assert!(parse(br#"{"params":{}}"#).is_none());
    }

    #[test]
    fn reader_splits_on_nul_and_routes_messages() {
        let pending: Pending = Arc::default();
        let (tx1, mut rx1) = oneshot::channel();
        let (tx2, mut rx2) = oneshot::channel();
        pending.lock().unwrap().insert(1, tx1);
        pending.lock().unwrap().insert(2, tx2);
        let (events, mut events_rx) = mpsc::channel(EVENT_QUEUE);
        let stream = b"{\"method\":\"Page.frameNavigated\"}\0{\"id\":2,\"result\":{}}\0{\"id\":1,\"error\":{\"message\":\"bad\"}}\0";
        read_loop(&stream[..], &pending, &events, &OnceLock::new());
        assert_eq!(rx2.try_recv().unwrap().unwrap(), json!({}));
        assert_eq!(rx1.try_recv().unwrap().unwrap_err(), "bad");
        assert!(pending.lock().unwrap().is_empty());
        assert_eq!(events_rx.try_recv().unwrap().method, "Page.frameNavigated");
    }
    #[test]
    fn oversized_ignored_events_leave_the_pipe_and_watcher_state_intact() {
        let (events, mut rx) = mpsc::channel(8);
        let pending: Pending = Arc::default();
        let (tx, mut reply) = oneshot::channel();
        pending.lock().unwrap().insert(1, tx);
        let console = json!({"method":"Runtime.consoleAPICalled","params":{"text":"x".repeat(MAX_FRAME + 1)}});
        let exception = json!({"method":"Runtime.exceptionThrown","params":{"text":"x".repeat(MAX_FRAME + 1)}});
        let subframe =
            json!({"method":"Page.frameNavigated","params":{"frame":{"id":"child","url":"x".repeat(MAX_EVENT + 1)}}});
        let main =
            json!({"method":"Page.frameNavigated","params":{"frame":{"id":"main","url":"https://example.org/"}}});
        let stream = format!("{console}\0{exception}\0{subframe}\0{main}\0{{\"id\":1}}\0");
        read_loop(stream.as_bytes(), &pending, &events, &OnceLock::from("main".to_owned()));
        assert_eq!(rx.try_recv().unwrap().params["frame"]["id"], "main");
        assert!(rx.try_recv().is_err());
        assert_eq!(reply.try_recv().unwrap().unwrap(), Value::Null);
    }

    #[test]
    fn backpressure_preserves_state_and_an_oversized_navigation_invalidates_it() {
        let (events, mut rx) = mpsc::channel(1);
        let pending: Pending = Arc::default();
        let event = b"{\"method\":\"Page.frameNavigated\"}\0";
        let navigation = json!({"method":"Page.navigatedWithinDocument","params":{"url":"x".repeat(MAX_FRAME + 1)}});
        let stream = [event.as_slice(), navigation.to_string().as_bytes(), b"\0", event].concat();
        let reader = std::thread::spawn(move || {
            read_loop(&stream[..], &pending, &events, &OnceLock::new());
        });
        assert_eq!(rx.blocking_recv().unwrap().method, "Page.frameNavigated");
        assert_eq!(rx.blocking_recv().unwrap().method, EVENTS_SKIPPED);
        assert_eq!(rx.blocking_recv().unwrap().method, "Page.frameNavigated");
        reader.join().unwrap();
    }

    #[tokio::test]
    async fn a_blocked_pipe_does_not_block_the_runtime_or_keep_cancelled_commands() {
        let (reader, keep_open) = std::io::pipe().unwrap();
        let (not_read, writer) = std::io::pipe().unwrap();
        let (cdp, _events) = Cdp::start(reader, writer, || {});
        let result = tokio::time::timeout(
            Duration::from_millis(100),
            cdp.send("test", json!({"large": "x".repeat(1024 * 1024)}), None),
        )
        .await;
        assert!(result.is_err());
        assert!(cdp.pending.lock().unwrap().is_empty());
        drop((keep_open, not_read));
    }
}
