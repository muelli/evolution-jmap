// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! RFC 8887 JMAP over WebSocket endpoint for `jmap-mock`.
//!
//! Serves `/jmap/ws` on the same TCP origin as the HTTP routes by peeking the
//! first line of each accepted connection and routing WebSocket upgrades to
//! `tungstenite` while proxying all other HTTP traffic to `tiny_http`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use jmap_proto::Id;
use jmap_proto::push::StateChange;
use serde_json::{Value, json};
use tungstenite::Message;
use tungstenite::handshake::server::{Callback, ErrorResponse, Request, Response};

use crate::auth::AuthConfig;
use crate::dispatch;
use crate::state::ServerState;

struct WsClientHandle {
    stream: TcpStream,
    tx: Sender<String>,
    push_enabled: bool,
    push_types: Option<BTreeSet<String>>,
}

/// Active WebSocket connections, push history, and inspection counters.
#[derive(Default)]
pub struct WebSocketHub {
    next_conn_id: u64,
    next_push_seq: u64,
    history: Vec<(String, StateChange)>,
    connections: BTreeMap<u64, WsClientHandle>,
    pub total_connections: usize,
    pub last_authorization: Option<String>,
    pub received_push_states: Vec<Option<String>>,
}

impl WebSocketHub {
    fn register(&mut self, stream: TcpStream, tx: Sender<String>) -> u64 {
        self.next_conn_id += 1;
        let id = self.next_conn_id;
        self.total_connections += 1;
        self.connections.insert(
            id,
            WsClientHandle {
                stream,
                tx,
                push_enabled: false,
                push_types: None,
            },
        );
        id
    }

    fn unregister(&mut self, conn_id: u64) {
        self.connections.remove(&conn_id);
    }

    /// Enable push notifications on `conn_id` and return any replayed
    /// `StateChange` frames that happened after `since_push_state`.
    fn enable_push(
        &mut self,
        conn_id: u64,
        types: Option<BTreeSet<String>>,
        since_push_state: Option<String>,
    ) -> Vec<String> {
        self.received_push_states.push(since_push_state.clone());
        if let Some(handle) = self.connections.get_mut(&conn_id) {
            handle.push_enabled = true;
            handle.push_types = types.clone();
        }
        let Some(since) = since_push_state else {
            return Vec::new();
        };
        let Some(pos) = self.history.iter().position(|(state, _)| state == &since) else {
            return Vec::new();
        };
        let mut replay = Vec::new();
        for (push_state, change) in &self.history[pos + 1..] {
            if let Some(filtered) = filter_state_change(change, types.as_ref()) {
                replay.push(format_ws_state_change(&filtered, push_state));
            }
        }
        replay
    }

    fn disable_push(&mut self, conn_id: u64) {
        if let Some(handle) = self.connections.get_mut(&conn_id) {
            handle.push_enabled = false;
            handle.push_types = None;
        }
    }

    /// Broadcast `change` with a new monotonic `pushState` to every push-enabled
    /// WebSocket connection whose type filter matches.
    pub fn broadcast(&mut self, change: &StateChange) {
        self.next_push_seq += 1;
        let push_state = format!("ps-{}", self.next_push_seq);
        self.history.push((push_state.clone(), change.clone()));
        if self.history.len() > 256 {
            let excess = self.history.len() - 256;
            self.history.drain(..excess);
        }
        for handle in self.connections.values() {
            if !handle.push_enabled {
                continue;
            }
            if let Some(filtered) = filter_state_change(change, handle.push_types.as_ref()) {
                let frame = format_ws_state_change(&filtered, &push_state);
                let _ = handle.tx.send(frame);
            }
        }
    }

    /// Force-close every active WebSocket TCP stream.
    pub fn drop_all(&self) {
        for handle in self.connections.values() {
            let _ = handle.stream.shutdown(Shutdown::Both);
        }
    }

    /// Number of currently open WebSocket connections.
    pub fn active_count(&self) -> usize {
        self.connections.len()
    }

    /// Number of currently open WebSocket connections with push enabled.
    pub fn push_subscriber_count(&self) -> usize {
        self.connections
            .values()
            .filter(|handle| handle.push_enabled)
            .count()
    }
}

fn filter_state_change(
    change: &StateChange,
    types: Option<&BTreeSet<String>>,
) -> Option<StateChange> {
    let Some(types) = types else {
        return Some(change.clone());
    };
    let mut changed = BTreeMap::new();
    for (account_id, type_states) in &change.changed {
        let mut kept = BTreeMap::new();
        for (type_name, state) in type_states {
            if types.contains(type_name) {
                kept.insert(type_name.clone(), state.clone());
            }
        }
        if !kept.is_empty() {
            changed.insert(account_id.clone(), kept);
        }
    }
    (!changed.is_empty()).then(|| StateChange::new(changed))
}

fn format_ws_state_change(change: &StateChange, push_state: &str) -> String {
    let mut value = serde_json::to_value(change).expect("StateChange serializes");
    if let Value::Object(ref mut obj) = value {
        obj.insert("pushState".to_owned(), Value::String(push_state.to_owned()));
    }
    serde_json::to_string(&value).expect("StateChange JSON serializes")
}

/// Start the TCP frontend listener that routes `/jmap/ws` upgrades to
/// `tungstenite` and proxies all other requests to `tiny_http` on `http_port`.
pub fn start_frontend(
    listener: TcpListener,
    http_port: u16,
    state: Arc<Mutex<ServerState>>,
    auth: Arc<Mutex<AuthConfig>>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    listener
        .set_nonblocking(true)
        .expect("set mock websocket frontend nonblocking");
    thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let state = Arc::clone(&state);
                    let auth = Arc::clone(&auth);
                    let stop = Arc::clone(&stop);
                    thread::spawn(move || {
                        route_connection(stream, http_port, state, auth, stop);
                    });
                }
                Err(ref err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    })
}

fn route_connection(
    stream: TcpStream,
    http_port: u16,
    state: Arc<Mutex<ServerState>>,
    auth: Arc<Mutex<AuthConfig>>,
    stop: Arc<AtomicBool>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut peek_buf = [0u8; 64];
    let peeked = loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        match stream.peek(&mut peek_buf) {
            Ok(0) => return,
            Ok(n) => {
                if n >= 16 || peek_buf[..n].contains(&b'\n') || Instant::now() >= deadline {
                    break n;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(ref err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                if Instant::now() >= deadline {
                    return;
                }
            }
            Err(_) => return,
        }
    };
    let _ = stream.set_read_timeout(None);

    let head = &peek_buf[..peeked];
    let is_ws = head.starts_with(b"GET /jmap/ws ") || head.starts_with(b"GET /jmap/ws?");
    if is_ws {
        handle_ws_connection(stream, state, auth, stop);
    } else {
        proxy_http(stream, http_port);
    }
}

fn proxy_http(client: TcpStream, http_port: u16) {
    let Ok(upstream) = TcpStream::connect(("127.0.0.1", http_port)) else {
        return;
    };
    let _ = upstream.set_nodelay(true);
    let (Ok(mut client_r), Ok(mut client_w)) = (client.try_clone(), client.try_clone()) else {
        return;
    };
    let (Ok(mut upstream_r), Ok(mut upstream_w)) = (upstream.try_clone(), upstream.try_clone())
    else {
        return;
    };

    let c2u = thread::spawn(move || {
        let _ = io::copy(&mut client_r, &mut upstream_w);
        let _ = upstream_w.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut upstream_r, &mut client_w);
    let _ = client_w.shutdown(Shutdown::Write);
    let _ = c2u.join();
}

struct UpgradeAuth {
    state: Arc<Mutex<ServerState>>,
    auth: Arc<Mutex<AuthConfig>>,
    caller: Arc<Mutex<Option<Id>>>,
}

impl Callback for UpgradeAuth {
    fn on_request(
        self,
        request: &Request,
        mut response: Response,
    ) -> Result<Response, ErrorResponse> {
        let refused = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refuse_websocket_upgrade;
        if refused {
            let err = tungstenite::http::Response::builder()
                .status(503)
                .body(Some("websocket temporarily unavailable".to_owned()))
                .expect("valid 503 response");
            return Err(err);
        }

        let authorization = request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        let (authorized, caller) = {
            let mut auth_guard = self
                .auth
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ok = auth_guard.authorized(authorization.as_deref());
            let id = auth_guard.identity_for(authorization.as_deref());
            (ok, id)
        };

        if !authorized {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unauthorized_responses += 1;
            let err = tungstenite::http::Response::builder()
                .status(401)
                .body(Some("authentication required".to_owned()))
                .expect("valid 401 response");
            return Err(err);
        }

        *self
            .caller
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = caller;
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .websocket
            .last_authorization = authorization;

        let offers_jmap = request
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|header| {
                header
                    .split(',')
                    .any(|proto| proto.trim().eq_ignore_ascii_case("jmap"))
            });
        if offers_jmap {
            response.headers_mut().insert(
                "Sec-WebSocket-Protocol",
                tungstenite::http::HeaderValue::from_static("jmap"),
            );
        }
        Ok(response)
    }
}

fn handle_ws_connection(
    stream: TcpStream,
    state: Arc<Mutex<ServerState>>,
    auth: Arc<Mutex<AuthConfig>>,
    stop: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let Ok(raw_clone) = stream.try_clone() else {
        return;
    };

    let caller_slot = Arc::new(Mutex::new(None));
    let callback = UpgradeAuth {
        state: Arc::clone(&state),
        auth,
        caller: Arc::clone(&caller_slot),
    };
    let Ok(mut ws) = tungstenite::accept_hdr(stream, callback) else {
        return;
    };
    let caller = caller_slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let _ = ws
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(20)));
    let _ = ws.get_ref().set_write_timeout(Some(Duration::from_secs(2)));

    let (tx, rx) = mpsc::channel::<String>();
    let conn_id = {
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.websocket.register(raw_clone, tx)
    };

    while !stop.load(Ordering::Acquire) {
        while let Ok(frame) = rx.try_recv() {
            if ws.send(Message::Text(frame.into())).is_err() || ws.flush().is_err() {
                state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .websocket
                    .unregister(conn_id);
                return;
            }
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                let responses = handle_ws_text_frame(&text, conn_id, &state, caller.as_ref());
                for frame in responses {
                    if ws.send(Message::Text(frame.into())).is_err() || ws.flush().is_err() {
                        state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .websocket
                            .unregister(conn_id);
                        return;
                    }
                }
            }
            Ok(Message::Ping(payload)) => {
                if ws.send(Message::Pong(payload)).is_err() || ws.flush().is_err() {
                    break;
                }
            }
            Ok(Message::Pong(_)) | Ok(Message::Binary(_)) | Ok(Message::Frame(_)) => {}
            Ok(Message::Close(_)) => {
                let _ = ws.close(None);
                let _ = ws.flush();
                break;
            }
            Err(tungstenite::Error::Io(ref err))
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .websocket
        .unregister(conn_id);
}

fn handle_ws_text_frame(
    text: &str,
    conn_id: u64,
    state: &Arc<Mutex<ServerState>>,
    caller: Option<&Id>,
) -> Vec<String> {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        let err = json!({
            "@type": "RequestError",
            "type": "urn:ietf:params:jmap:error:notJSON",
            "status": 400,
            "detail": "invalid JSON frame",
        });
        return vec![serde_json::to_string(&err).expect("RequestError serializes")];
    };

    let msg_type = val.get("@type").and_then(Value::as_str).unwrap_or("");
    match msg_type {
        "Request" => {
            let req_id = val.get("id").and_then(Value::as_str).map(str::to_owned);
            let mut api_req = serde_json::Map::new();
            if let Some(using) = val.get("using") {
                api_req.insert("using".to_owned(), using.clone());
            }
            if let Some(calls) = val.get("methodCalls") {
                api_req.insert("methodCalls".to_owned(), calls.clone());
            }
            if let Some(created_ids) = val.get("createdIds") {
                api_req.insert("createdIds".to_owned(), created_ids.clone());
            }
            let body = serde_json::to_vec(&Value::Object(api_req)).expect("Request serializes");
            let (status, mut payload) = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                dispatch::handle_ws_api(&mut guard, &body, caller)
            };

            if let Value::Object(ref mut obj) = payload {
                if status == 200 {
                    obj.insert("@type".to_owned(), Value::String("Response".to_owned()));
                } else {
                    obj.insert("@type".to_owned(), Value::String("RequestError".to_owned()));
                }
                if let Some(id) = req_id {
                    obj.insert("requestId".to_owned(), Value::String(id));
                }
            }
            vec![serde_json::to_string(&payload).expect("WS response serializes")]
        }
        "WebSocketPushEnable" => {
            let data_types = val.get("dataTypes").and_then(Value::as_array).map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<BTreeSet<_>>()
            });
            let push_state = val
                .get("pushState")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.websocket.enable_push(conn_id, data_types, push_state)
        }
        "WebSocketPushDisable" => {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.websocket.disable_push(conn_id);
            Vec::new()
        }
        _ => {
            let req_id = val.get("id").and_then(Value::as_str);
            let mut err = json!({
                "@type": "RequestError",
                "type": "urn:ietf:params:jmap:error:notRequest",
                "status": 400,
                "detail": format!("unsupported WebSocket @type: {msg_type}"),
            });
            if let Some(id) = req_id
                && let Value::Object(ref mut obj) = err
            {
                obj.insert("requestId".to_owned(), Value::String(id.to_owned()));
            }
            vec![serde_json::to_string(&err).expect("RequestError serializes")]
        }
    }
}
