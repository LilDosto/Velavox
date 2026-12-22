//! WebSocket realtime connection manager
//!
//! Speaks the Supabase Realtime protocol (Phoenix channels over WebSocket):
//!   - joins `realtime:postgres_changes` for messages/channels/spaces/DMs
//!   - joins `realtime:presence` for presence fanout
//!   - joins `realtime:broadcast` for typing events
//!   - sends Phoenix heartbeats to keep the socket alive
//!
//! Incoming rows are forwarded to the UI as Tauri events. INSERTs are pulled
//! through `sync_messages`; UPDATEs are applied to the local DB here (edits,
//! pins, reactions on rows the polling cursor never revisits) and pushed as
//! `veilanon:realtime-message-update`; DELETEs/soft-deletes are tombstoned and
//! pushed as `veilanon:realtime-message-delete`. Every (re)connect emits
//! `veilanon:realtime-resync` so stores reload what the dead socket missed.
//! Only ciphertext/metadata crosses this connection — never plaintext.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config;
use crate::state::AppState;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::time::sleep;
use tokio_tungstenite::connect_async_tls_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, info, warn};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const HEARTBEAT_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);
const WS_IDLE_READ_TIMEOUT: Duration = Duration::from_secs(45);
const WATCHDOG_TICK: Duration = Duration::from_secs(2);
const RECONNECT_BASE: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(60);
/// Shared topic for client→client broadcasts (typing, ephemeral signals).
const BROADCAST_TOPIC: &str = "realtime:broadcast:veilanon";

/// Every table whose row changes the message/space UI must react to.
///
/// One unfiltered `postgres_changes` subscription covers BOTH channel kinds:
/// space channels (`channels.space_id NOT NULL`) and DMs / group DMs
/// (`channels.space_id IS NULL`) all insert into `messages`, and DMs have no
/// separate table or topic. Do not add a `space_id`/`channel_id` filter here —
/// that is what made DM rows silently invisible to the other client.
const REALTIME_TABLES: &[&str] = &[
    "messages",
    "channels",
    "channel_members",
    "spaces",
    "memberships",
    "friendships",
    "roles",
    "role_members",
    "presence",
    "users",
    "mls_key_packages",
    "mls_welcomes",
    "mls_commits",
];

/// Topics joined on every (re)connect, in join order.
const REALTIME_TOPICS: &[&str] = &[
    "realtime:dev",
    "realtime:postgres_changes",
    "realtime:presence",
    BROADCAST_TOPIC,
];

/// Monotonic Phoenix `ref` counter shared by every frame (joins, heartbeats,
/// resubscribes) so a re-join can never collide with the initial join's ref.
static NEXT_REF: AtomicU64 = AtomicU64::new(1);

fn next_ref() -> String {
    NEXT_REF.fetch_add(1, Ordering::Relaxed).to_string()
}

/// Why the app is asking the stores to reload (logged + sent to the UI).
fn emit_resync(app: &AppHandle, reason: &str) {
    let _ = app.emit(
        "veilanon:realtime-resync",
        json!({
            "reason": reason,
            "tables": REALTIME_TABLES,
            "topics": ["postgres_changes", "presence", "broadcast"],
        }),
    );
    info!(
        "Realtime resync emitted (reason={}) — stores reload current data",
        reason
    );
}

#[derive(Clone)]
pub struct RealtimeManager {
    ws_url: String,
    apikey: String,
    connected: Arc<AtomicBool>,
    /// Outbound broadcast pipe — set while a session is live.
    outbound: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<WsMessage>>>>,
    /// User JWT for authenticated realtime connections.
    /// Without this, postgres_changes won't deliver row notifications (RLS requires auth.uid()).
    access_token: Arc<Mutex<Option<String>>>,
    /// Signals that the next reconnect should happen immediately (e.g. after login/token refresh)
    /// rather than waiting for exponential backoff.
    immediate_reconnect: Arc<AtomicBool>,
    /// Forces a Supabase token refresh before opening the next WebSocket session.
    refresh_token_on_next_connect: Arc<AtomicBool>,
    /// Wakes the reconnect sleep loop immediately when `force_reconnect()` is called.
    reconnect_notify: Arc<tokio::sync::Notify>,
    /// Join attempts per topic on the current socket. Drives the re-subscribe
    /// backoff when the server rejects or closes a channel.
    join_attempts: Arc<Mutex<HashMap<String, u32>>>,
    /// Number of sockets opened so far; >1 labels a resync as a reconnect.
    sessions: Arc<AtomicU32>,
}

impl RealtimeManager {
    pub fn new() -> Self {
        let base = config::var("VEILANON_SUPABASE_URL").unwrap_or_default();
        let apikey = config::var("VEILANON_SUPABASE_ANON_KEY").unwrap_or_default();
        // Realtime endpoint requires the /realtime/v1/websocket path, else the
        // bare project origin answers 400 (Cloudflare).
        let with_path = if base.contains("/realtime/v1/websocket") {
            base
        } else {
            format!("{}/realtime/v1/websocket", base.trim_end_matches('/'))
        };
        let ws_url = with_path
            .replace("https://", "wss://")
            .replace("http://", "ws://");
        Self {
            ws_url,
            apikey,
            connected: Arc::new(AtomicBool::new(false)),
            outbound: Arc::new(Mutex::new(None)),
            access_token: Arc::new(Mutex::new(None)),
            immediate_reconnect: Arc::new(AtomicBool::new(false)),
            refresh_token_on_next_connect: Arc::new(AtomicBool::new(false)),
            reconnect_notify: Arc::new(tokio::sync::Notify::new()),
            join_attempts: Arc::new(Mutex::new(HashMap::new())),
            sessions: Arc::new(AtomicU32::new(0)),
        }
    }

    pub fn set_token(&self, token: Option<String>) {
        if let Ok(mut guard) = self.access_token.lock() {
            *guard = token.clone();
        }
        // Push an inline Phoenix `access_token` frame to live channels so RLS stays
        // authorized even before a full reconnect completes.
        if let Some(ref jwt) = token {
            if let Ok(guard) = self.outbound.lock() {
                if let Some(tx) = guard.as_ref() {
                    for topic in ["realtime:postgres_changes", "realtime:presence", BROADCAST_TOPIC] {
                        let _ = tx.send(WsMessage::Text(
                            json!({
                                "topic": topic,
                                "event": "access_token",
                                "payload": { "access_token": jwt },
                                "ref": "tok"
                            })
                            .to_string(),
                        ));
                    }
                }
            }
        }
    }

    /// Force the realtime WebSocket to drop and reconnect immediately with the current token.
    ///
    /// Dropping the outbound sender causes `rx.recv()` in `run_once` to yield
    /// `None`, which returns an error and causes the `run` loop to reconnect
    /// without backoff — this time using the freshly-set JWT.
    pub fn force_reconnect(&self) {
        self.immediate_reconnect.store(true, Ordering::SeqCst);
        if let Ok(mut sender) = self.outbound.lock() {
            if let Some(s) = sender.take() {
                drop(s); // triggers disconnect → immediate reconnect in run() loop
                info!("Realtime force-reconnect: dropped outbound pipe");
            }
        }
        self.reconnect_notify.notify_one();
    }

    /// Publish a client-to-client broadcast (typing, friend_request, ephemeral signals).
    /// Wrapped in the Supabase Realtime broadcast envelope (`type: "broadcast"`, `event`, `payload`).
    /// No-op while disconnected — signals are ephemeral by design.
    pub fn broadcast(&self, payload: Value) {
        let msg = WsMessage::Text(
            json!({
                "topic": BROADCAST_TOPIC,
                "event": "broadcast",
                "payload": {
                    "type": "broadcast",
                    "event": "veilanon_signal",
                    "payload": payload,
                },
                "ref": "bcast"
            })
            .to_string(),
        );
        if let Ok(guard) = self.outbound.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(msg);
            }
        }
    }

    #[allow(dead_code)] // surfaced by the connection-status UI in a later iteration
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn current_token(&self) -> Option<String> {
        self.access_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Whether a realtime endpoint is configured at all.
    pub fn is_configured(&self) -> bool {
        !self.ws_url.is_empty() && !self.apikey.is_empty()
    }

    /// Join payload for one topic. Kept in one place so the initial connect and
    /// a re-subscribe always send the exact same subscription.
    fn join_payload(topic: &str, token: Option<&str>) -> Option<Value> {
        let mut payload = match topic {
            "realtime:dev" => json!({}),
            "realtime:postgres_changes" => json!({
                "config": {
                    "postgres_changes": REALTIME_TABLES
                        .iter()
                        .map(|table| json!({
                            "event": "*",
                            "schema": "public",
                            "table": table,
                        }))
                        .collect::<Vec<Value>>(),
                }
            }),
            "realtime:presence" => json!({"config": {"presence": {"key": "veilanon-device"}}}),
            BROADCAST_TOPIC => json!({"config": {"broadcast": {"self": false, "ack": false}}}),
            _ => return None,
        };
        if let Some(jwt) = token {
            payload["access_token"] = json!(jwt);
        }
        Some(payload)
    }

    /// Log the real reason a channel join failed. Supabase/Phoenix can answer a
    /// join with `status: "error"` and the reason under `response.reason`, or
    /// accept the join while individual `postgres_changes` bindings carry an
    /// `error` (e.g. an unpublished table). Both must be visible in the log.
    /// Returns true when an embedded subscription error was found.
    fn log_subscription_errors(&self, topic: &str, response: Option<&Value>) -> bool {
        let Some(response) = response else { return false };
        let mut had_error = false;
        if let Some(reason) = response.get("reason").and_then(|v| v.as_str()) {
            warn!(
                "Realtime {} subscription rejected: reason={}",
                topic, reason
            );
            had_error = true;
        }
        if let Some(entries) = response.get("postgres_changes").and_then(|v| v.as_array()) {
            for entry in entries {
                if let Some(err) = entry.get("error").filter(|v| !v.is_null()) {
                    warn!(
                        "Realtime {} subscription error for table {}: {}",
                        topic,
                        entry
                            .get("table")
                            .and_then(|v| v.as_str())
                            .unwrap_or("<unknown>"),
                        err
                    );
                    had_error = true;
                }
            }
        }
        had_error
    }

    /// Re-join one channel after the server rejected or closed it.
    ///
    /// A dropped join used to be invisible: the socket stayed "connected", no
    /// row ever arrived again, and only a manual reset fixed it. Retries use a
    /// short exponential backoff; after five failures a full socket reconnect is
    /// forced (the token/session, not the subscription, is usually the culprit).
    fn resubscribe(&self, topic: &str) {
        let attempt = {
            let mut guard = self
                .join_attempts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let counter = guard.entry(topic.to_string()).or_insert(0);
            *counter += 1;
            *counter
        };
        if attempt > 5 {
            warn!(
                "Realtime {} still failing after {} attempts — forcing a full reconnect",
                topic,
                attempt - 1
            );
            self.refresh_token_on_next_connect.store(true, Ordering::SeqCst);
            self.force_reconnect();
            return;
        }
        let token = self
            .access_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(payload) = Self::join_payload(topic, token.as_deref()) else {
            debug!("Realtime cannot re-subscribe unknown topic {}", topic);
            return;
        };
        let topic = topic.to_string();
        let outbound = self.outbound.clone();
        let sessions = self.sessions.clone();
        let session = sessions.load(Ordering::SeqCst);
        let delay = Duration::from_millis(500 * (1u64 << (attempt - 1).min(3)));
        tokio::spawn(async move {
            sleep(delay).await;
            // A reconnect opened a new socket in the meantime: the new session
            // re-joins every topic itself, so this stale retry must not inject a
            // duplicate join into it.
            if sessions.load(Ordering::SeqCst) != session {
                debug!("Realtime dropping stale re-subscribe for {}", topic);
                return;
            }
            let Ok(guard) = outbound.lock() else { return };
            let Some(tx) = guard.as_ref() else { return };
            let frame = json!({
                "topic": topic,
                "event": "phx_join",
                "payload": payload,
                "ref": next_ref(),
            });
            if tx.send(WsMessage::Text(frame.to_string())).is_ok() {
                info!("Realtime re-subscribed {} (attempt {})", topic, attempt);
            }
        });
    }

    /// Apply one `messages` row change off the socket loop (a DB write plus a
    /// possible decrypt must never stall heartbeats/presence).
    fn dispatch_message_change(
        app: &AppHandle,
        change_type: &'static str,
        record: Value,
        old_record: Value,
    ) {
        let app = app.clone();
        tokio::spawn(async move {
            let Some(state) = app.try_state::<AppState>() else {
                return;
            };
            match crate::commands::messages::apply_realtime_message_change(
                &state,
                change_type,
                &record,
                &old_record,
            )
            .await
            {
                Some(crate::commands::messages::RealtimeMessageChange::Deleted {
                    channel_id,
                    message_id,
                    deleted_at,
                }) => {
                    let _ = app.emit(
                        "veilanon:realtime-message-delete",
                        json!({
                            "change": "delete",
                            "channelId": channel_id,
                            "messageId": message_id,
                            "deletedAt": deleted_at,
                        }),
                    );
                    info!(
                        "Realtime message deleted: {} (channel {})",
                        message_id, channel_id
                    );
                }
                Some(crate::commands::messages::RealtimeMessageChange::Upserted {
                    channel_id,
                    response,
                }) => {
                    if let Some(response) = response {
                        let _ = app.emit(
                            "veilanon:realtime-message-update",
                            json!({
                                "change": "update",
                                "channelId": channel_id,
                                "message": response,
                            }),
                        );
                        info!(
                            "Realtime message updated: {} (channel {})",
                            response.id, channel_id
                        );
                    }
                }
                None => {}
            }
        });
    }

    /// Connect, join channels, pump messages, and reconnect with exponential
    /// backoff until the task is dropped. Runs forever.
    pub async fn run(&self, app: AppHandle) {
        let mut backoff = RECONNECT_BASE;
        loop {
            if self.is_configured() {
                let started = std::time::Instant::now();
                match self.run_once(&app).await {
                    Ok(_) => {}
                    Err(e) => warn!("Realtime session ended: {}", e),
                }
                // A session that lived a while proves the endpoint works —
                // reset backoff so healthy reconnects stay snappy.
                if started.elapsed() > Duration::from_secs(60) {
                    backoff = RECONNECT_BASE;
                }
            } else {
                debug!("Realtime not configured — skipping connection");
                sleep(Duration::from_secs(30)).await;
                continue;
            }
            self.connected.store(false, Ordering::Relaxed);
            *self.outbound.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let _ = app.emit("veilanon:realtime-status", serde_json::json!({ "connected": false }));
            if self.immediate_reconnect.swap(false, Ordering::SeqCst) {
                backoff = RECONNECT_BASE;
                sleep(Duration::from_millis(150)).await;
                continue;
            }
            tokio::select! {
                _ = sleep(backoff) => {
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
                _ = self.reconnect_notify.notified() => {
                    self.immediate_reconnect.store(false, Ordering::SeqCst);
                    backoff = RECONNECT_BASE;
                }
            }
        }
    }

    async fn run_once(&self, app: &AppHandle) -> anyhow::Result<()> {
        let force_refresh = self.refresh_token_on_next_connect.swap(false, Ordering::SeqCst);
        let initial_token = self.current_token();
        let needs_refresh = force_refresh
            || initial_token
                .as_deref()
                .map(|jwt| jwt_is_expired_or_expiring(jwt, 60))
                .unwrap_or(false);
        if needs_refresh {
            if let Some(state) = app.try_state::<AppState>() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(15),
                    crate::commands::auth::force_refresh_supabase_session(&state),
                )
                .await;
            }
        } else if initial_token.is_none() {
            if let Some(state) = app.try_state::<AppState>() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(15),
                    crate::commands::auth::ensure_supabase_session(&state),
                )
                .await;
            }
        }
        let token = self.current_token();
        let url = format!(
            "{}?apikey={}&vsn=1.0.0",
            self.ws_url, self.apikey
        );
        let mut request = url.into_client_request()?;
        request.headers_mut().insert(
            "User-Agent",
            tokio_tungstenite::tungstenite::http::HeaderValue::from_static(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36",
            ),
        );
        if let Some(ref jwt) = token {
            if let Ok(val) = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(
                &format!("Bearer {}", jwt),
            ) {
                request.headers_mut().insert("Authorization", val);
            }
        }
        debug!(
            "{}",
            format_realtime_handshake_log(
                request.method().as_str(),
                request.uri().host(),
                request.uri().path(),
                token.is_some(),
            )
        );
        let connect_res = tokio::time::timeout(WS_CONNECT_TIMEOUT, connect_ws(request))
            .await
            .map_err(|_| anyhow::anyhow!("realtime handshake timed out"))?;
        let (mut socket, _resp) = match connect_res {
            Ok(pair) => pair,
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                let body = resp.body().clone().unwrap_or_default();
                let status = resp.status();
                let body_str = String::from_utf8_lossy(&body);
                warn!(
                    "Realtime handshake rejected ({}): {}",
                    status,
                    body_str.chars().take(300).collect::<String>()
                );
                if status.as_u16() == 401 || status.as_u16() == 403 {
                    self.refresh_token_on_next_connect.store(true, Ordering::SeqCst);
                    if let Some(state) = app.try_state::<AppState>() {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(15),
                            crate::commands::auth::force_refresh_supabase_session(&state),
                        )
                        .await;
                    }
                }
                return Err(anyhow::anyhow!("handshake rejected with {}", status));
            }
            Err(e) => return Err(e.into()),
        };
        info!("Realtime connected");

        // Phoenix handshake + every channel join. Re-sent in full on every
        // reconnect: a reconnected socket has no subscriptions at all, and a
        // partial re-join is indistinguishable from a dead one.
        self.join_attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        for topic in REALTIME_TOPICS {
            let Some(payload) = Self::join_payload(topic, token.as_deref()) else {
                continue;
            };
            tokio::time::timeout(
                WS_SEND_TIMEOUT,
                socket.send(WsMessage::Text(
                    json!({
                        "topic": topic,
                        "event": "phx_join",
                        "payload": payload,
                        "ref": next_ref()
                    })
                    .to_string(),
                )),
            )
            .await
            .map_err(|_| anyhow::anyhow!("realtime join send timed out"))??;
        }

        self.connected.store(true, Ordering::Relaxed);
        let session_no = self.sessions.fetch_add(1, Ordering::SeqCst) + 1;
        let reason = if session_no > 1 { "reconnected" } else { "connected" };
        info!(
            "Realtime joined {} topic(s) (session {}, {} tables, reason={})",
            REALTIME_TOPICS.len(),
            session_no,
            REALTIME_TABLES.len(),
            reason
        );
        let _ = app.emit("veilanon:realtime-status", serde_json::json!({ "connected": true }));
        // Tell the stores to re-pull current data. Anything emitted while the
        // socket was down (messages, channel/DM/space changes) is otherwise lost
        // forever, because `postgres_changes` has no replay.
        emit_resync(app, reason);

        // Split into sink + stream so outbound broadcasts and inbound frames
        // can be polled concurrently without fighting over the socket.
        let (mut sink, mut stream) = socket.split();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WsMessage>();
        *self.outbound.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

        let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        heartbeat.reset();
        let mut watchdog_tick = tokio::time::interval(WATCHDOG_TICK);
        watchdog_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut watchdog = HeartbeatWatchdog::new(std::time::Instant::now());

        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    let hb_ref = next_ref();
                    if let Err(reason) = watchdog.on_heartbeat_sent(hb_ref.clone(), std::time::Instant::now()) {
                        warn!("Realtime heartbeat watchdog triggered: {}", reason);
                        let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                        return Err(anyhow::anyhow!("realtime heartbeat timeout: {}", reason));
                    }
                    let hb_frame = WsMessage::Text(
                        json!({"topic": "phoenix", "event": "heartbeat", "payload": {}, "ref": hb_ref})
                            .to_string()
                    );
                    if tokio::time::timeout(WS_SEND_TIMEOUT, sink.send(hb_frame))
                        .await
                        .map_err(|_| anyhow::anyhow!("realtime heartbeat send timed out"))?
                        .is_err()
                    {
                        let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                        return Err(anyhow::anyhow!("realtime heartbeat send failed"));
                    }
                }
                _ = watchdog_tick.tick() => {
                    if let Err(reason) = watchdog.check_timeout(std::time::Instant::now()) {
                        warn!("Realtime watchdog closing unresponsive socket: {}", reason);
                        let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                        return Err(anyhow::anyhow!("realtime watchdog: {}", reason));
                    }
                }
                outbound = rx.recv() => {
                    match outbound {
                        Some(msg) => {
                            tokio::time::timeout(WS_SEND_TIMEOUT, sink.send(msg))
                                .await
                                .map_err(|_| anyhow::anyhow!("realtime outbound send timed out"))??;
                        }
                        None => return Err(anyhow::anyhow!("broadcast pipe closed")),
                    }
                }
                msg = stream.next() => {
                    match msg {
                        Some(Ok(WsMessage::Text(text))) => {
                            if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                                let topic = parsed.get("topic").and_then(|v| v.as_str()).unwrap_or("");
                                let event = parsed.get("event").and_then(|v| v.as_str()).unwrap_or("");
                                let reply_ref = parsed.get("ref").and_then(|v| v.as_str());
                                watchdog.on_frame_received(
                                    topic,
                                    event,
                                    reply_ref,
                                    std::time::Instant::now(),
                                );
                                self.handle_frame(app, parsed).await;
                            } else {
                                watchdog.on_inbound_activity(std::time::Instant::now());
                            }
                        }
                        Some(Ok(WsMessage::Ping(payload))) => {
                            watchdog.on_inbound_activity(std::time::Instant::now());
                            tokio::time::timeout(WS_SEND_TIMEOUT, sink.send(WsMessage::Pong(payload)))
                                .await
                                .map_err(|_| anyhow::anyhow!("realtime pong send timed out"))??;
                        }
                        Some(Ok(_)) => {
                            watchdog.on_inbound_activity(std::time::Instant::now());
                        }
                        Some(Err(e)) => return Err(e.into()),
                        None => return Err(anyhow::anyhow!("connection closed by server")),
                    }
                }
            }
        }
    }

    async fn handle_frame(&self, app: &AppHandle, parsed: Value) {
        let topic = parsed.get("topic").and_then(|v| v.as_str()).unwrap_or("");
        let event = parsed.get("event").and_then(|v| v.as_str()).unwrap_or("");

        // ── Channel join replies / failures ─────────────────────────────────
        // A rejected join, a channel the server closed, or an "ok" reply whose
        // individual `postgres_changes` binding failed all used to be invisible:
        // the socket kept running with a half-dead subscription and no row ever
        // arrived again. Log the real reason and re-subscribe.
        if event == "phx_reply" {
            let status = parsed
                .pointer("/payload/status")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let reply_ref = parsed.get("ref").and_then(|v| v.as_str());
            let response = parsed.pointer("/payload/response");
            if status == "error" {
                let detail = response
                    .cloned()
                    .or_else(|| parsed.get("payload").cloned())
                    .unwrap_or(Value::Null);
                warn!(
                    "Realtime {} join rejected (status=error): {}",
                    topic, detail
                );
                if is_auth_rejection_detail(&detail) {
                    self.refresh_token_on_next_connect.store(true, Ordering::SeqCst);
                    let app_clone = app.clone();
                    let rt = self.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Some(state) = app_clone.try_state::<AppState>() {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(15),
                                crate::commands::auth::force_refresh_supabase_session(&state),
                            )
                            .await;
                        }
                        rt.force_reconnect();
                    });
                    return;
                }
                self.resubscribe(topic);
                if topic.starts_with("realtime:postgres_changes") {
                    // The stores may have missed changes while the channel was
                    // down; pull current state even though the re-join retries.
                    emit_resync(app, "join-error");
                }
            } else {
                if topic == "realtime:postgres_changes" {
                    if let Some(entries) = response
                        .and_then(|r| r.get("postgres_changes"))
                        .and_then(|v| v.as_array())
                    {
                        if entries.len() < REALTIME_TABLES.len() {
                            warn!(
                                "Realtime postgres_changes joined with only {}/{} table subscription(s)",
                                entries.len(),
                                REALTIME_TABLES.len()
                            );
                        } else {
                            info!(
                                "Realtime postgres_changes joined: {} table subscription(s)",
                                entries.len()
                            );
                        }
                    }
                }
                if self.log_subscription_errors(topic, response) {
                    self.resubscribe(topic);
                    if topic.starts_with("realtime:postgres_changes") {
                        emit_resync(app, "join-error");
                    }
                } else {
                    self.join_attempts
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(topic);
                    if should_trigger_reconnect_on_phx_reply(topic, reply_ref) {
                        let activity_app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Some(state) = activity_app.try_state::<AppState>() {
                                crate::commands::activity::handle_realtime_reconnected(&state).await;
                            }
                        });
                    }
                }
            }
            return;
        }

        if event == "phx_error" || event == "phx_close" {
            let detail = parsed.get("payload").cloned().unwrap_or(Value::Null);
            warn!(
                "Realtime channel {} {}: {} — re-subscribing",
                topic, event, detail
            );
            if topic.starts_with("realtime:postgres_changes") {
                emit_resync(app, "join-error");
            }
            self.resubscribe(topic);
            return;
        }

        if topic.starts_with("realtime:postgres_changes") {
            let data = parsed
                .pointer("/payload/data")
                .or_else(|| parsed.get("payload"))
                .unwrap_or(&Value::Null);
            let schema = data.get("schema").and_then(|v| v.as_str()).unwrap_or("");
            let table = data.get("table").and_then(|v| v.as_str()).unwrap_or("");
            let change_type = data.get("type").and_then(|v| v.as_str()).unwrap_or(event);
            let record = data
                .get("record")
                .cloned()
                .filter(|v| !v.is_null() && v.as_object().map(|m| !m.is_empty()).unwrap_or(true));
            let old_record = data
                .get("old_record")
                .cloned()
                .filter(|v| !v.is_null() && v.as_object().map(|m| !m.is_empty()).unwrap_or(true));
            if schema != "public" {
                return;
            }
            match table {
                "messages" => {
                    // INSERT: hand the raw row to the store, which pulls it
                    // through `sync_messages` (decrypt + cursor + notification).
                    // UPDATE: apply it to the local DB and patch the UI in place
                    // (edits/pins/reactions on rows the cursor will never revisit).
                    // DELETE (and a soft-delete UPDATE): tombstone locally and tell
                    // the UI to drop the bubble now.
                    if change_type.eq_ignore_ascii_case("delete") {
                        Self::dispatch_message_change(
                            app,
                            "DELETE",
                            Value::Null,
                            old_record.unwrap_or(Value::Null),
                        );
                    } else if change_type.eq_ignore_ascii_case("update") {
                        match (record, old_record) {
                            (Some(rec), old) => Self::dispatch_message_change(
                                app,
                                "UPDATE",
                                rec,
                                old.unwrap_or(Value::Null),
                            ),
                            // No record: only a payload big enough to name the
                            // row and its channel, so ask the store to re-read it.
                            (None, Some(old)) => {
                                let _ = app.emit("veilanon:realtime-channel-refresh", old);
                            }
                            (None, None) => {}
                        }
                    } else if let Some(rec) = record {
                        if let Some(cid) = rec
                            .get("channel_id")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                        {
                            let app_handle = app.clone();
                            tokio::spawn(async move {
                                if let Some(state) = app_handle.try_state::<AppState>() {
                                    crate::commands::notifications::handle_realtime_message_insert(
                                        &state, &cid,
                                    )
                                    .await;
                                }
                            });
                        }
                        debug!("Realtime message row received");
                    }
                }
                "presence" => {
                    let rec = record.clone().unwrap_or(Value::Null);
                    for evt in postgres_table_events("presence") {
                        let _ = app.emit(evt, rec.clone());
                    }
                    info!("Realtime presence change received");
                }
                "users" => {
                    let rec = record.clone().unwrap_or(Value::Null);
                    let _ = app.emit("user:updated", rec.clone());
                    let _ = app.emit("members:changed", rec);
                    info!("Realtime user profile change received");
                }
                "friendships" => {
                    let _ = app.emit(
                        "friends:changed",
                        json!({
                            "type": change_type,
                            "record": record.unwrap_or(Value::Null),
                            "oldRecord": old_record.unwrap_or(Value::Null),
                        }),
                    );
                    info!("Realtime friendship {} received", change_type);
                }
                "channels" | "channel_members" => {
                    let _ = app.emit("channels:changed", record.or(old_record).unwrap_or(Value::Null));
                    info!("Realtime channel change received");
                }
                "spaces" | "memberships" => {
                    let rec = record.or(old_record).unwrap_or(Value::Null);
                    let _ = app.emit("spaces:changed", rec.clone());
                    let _ = app.emit("members:changed", rec);
                    info!("Realtime space/membership change received");
                }
                "roles" | "role_members" => {
                    let rec = record.or(old_record).unwrap_or(Value::Null);
                    let _ = app.emit("roles:changed", rec.clone());
                    let _ = app.emit("members:changed", rec);
                    info!("Realtime role change received");
                }
                "mls_welcomes" => {
                    let rec = record.or(old_record).unwrap_or(Value::Null);
                    let _ = app.emit("mls:welcome", rec);
                    info!("Realtime MLS welcome {} received", change_type);
                }
                "mls_commits" => {
                    let rec = record.or(old_record).unwrap_or(Value::Null);
                    let _ = app.emit("mls:commit", rec);
                    info!("Realtime MLS commit {} received", change_type);
                }
                "mls_key_packages" => {
                    let rec = record.or(old_record).unwrap_or(Value::Null);
                    let _ = app.emit("mls:key-package", rec);
                    info!("Realtime MLS key package {} received", change_type);
                }
                _ => {}
            }
            return;
        }

        if topic.starts_with("realtime:presence") && event == "presence_state" {
            if let Some(state) = parsed.pointer("/payload/presence") {
                let _ = app.emit("veilanon:presence", state);
            }
            return;
        }

        if topic.starts_with("realtime:presence") && event == "presence_diff" {
            if let Some(state) = parsed.get("payload") {
                let _ = app.emit("veilanon:presence", state);
            }
            return;
        }

        if topic.starts_with("realtime:broadcast") && event == "broadcast" {
            let raw_payload = parsed.get("payload").cloned().unwrap_or(Value::Null);
            let mut unwrapped = if let Some(inner) = raw_payload.get("payload") {
                inner.clone()
            } else {
                raw_payload
            };
            // Never trust a client-supplied `_verified` flag on raw broadcasts.
            if let Some(obj) = unwrapped.as_object_mut() {
                obj.remove("_verified");
            }
            let event_type = unwrapped
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if event_type == "voice:moderate_member" || event_type == "voice:move_member" {
                let authorized = if let Some(state) = app.try_state::<crate::state::AppState>() {
                    if let Some(identity) = state.get_or_restore_identity().await {
                        let local_ok = {
                            let db = state.db.read().await;
                            authorize_voice_broadcast_event(&db, &identity.id, &unwrapped)
                        };
                        if local_ok {
                            true
                        } else if let Some((space_id, actor_id)) =
                            extract_voice_moderation_actor(&identity.id, &unwrapped)
                        {
                            // Local SQLite roles may be stale (e.g. newly promoted moderator or
                            // unvisited space). Refresh actor/target roles from Supabase ONCE
                            // before deciding to drop the moderation event.
                            if crate::commands::spaces::refresh_actor_space_roles(
                                &state,
                                &space_id,
                                &actor_id,
                                &identity.id,
                            )
                            .await
                            {
                                let db = state.db.read().await;
                                authorize_voice_broadcast_event(&db, &identity.id, &unwrapped)
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !authorized {
                    warn!("Dropped unauthorized {} broadcast event", event_type);
                    return;
                }
                if let Some(obj) = unwrapped.as_object_mut() {
                    obj.insert("_verified".to_string(), Value::Bool(true));
                }
            }
            let _ = app.emit("veilanon:broadcast", unwrapped);
        }
    }
}

/// Format a sanitized Realtime handshake debug line that NEVER includes
/// `Authorization` headers, JWTs, or `apikey` query parameters.
pub(crate) fn format_realtime_handshake_log(
    method: &str,
    host: Option<&str>,
    path: &str,
    has_auth: bool,
) -> String {
    format!(
        "Realtime handshake: {} {}{} (auth={})",
        method,
        host.unwrap_or("<unknown>"),
        path,
        has_auth
    )
}

/// Extract `(space_id, actor_id)` for a voice moderation broadcast targeting
/// `local_user_id`. Returns `None` if the event targets someone else or has
/// malformed identifiers, preventing arbitrary remote lookups.
pub(crate) fn extract_voice_moderation_actor(
    local_user_id: &uuid::Uuid,
    payload: &Value,
) -> Option<(uuid::Uuid, uuid::Uuid)> {
    let event_type = payload.get("type")?.as_str()?;
    let space_id = payload
        .get("spaceId")
        .and_then(|v| v.as_str())
        .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())?;
    let target_user_id = payload
        .get("targetUserId")
        .and_then(|v| v.as_str())
        .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())?;
    if target_user_id != *local_user_id {
        return None;
    }
    let actor_field = match event_type {
        "voice:moderate_member" => "actorId",
        "voice:move_member" => "movedById",
        _ => return None,
    };
    let actor_id = payload
        .get(actor_field)
        .and_then(|v| v.as_str())
        .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())?;
    Some((space_id, actor_id))
}

/// Security (P0-7): verify that an inbound `voice:moderate_member` or
/// `voice:move_member` broadcast targets the local user and comes from an
/// actor who actually holds the required moderation permission (and outranks
/// the target) in `spaceId` according to local authoritative space/role state.
pub(crate) fn authorize_voice_broadcast_event(
    db: &crate::db::Database,
    local_user_id: &uuid::Uuid,
    payload: &Value,
) -> bool {
    let Some(event_type) = payload.get("type").and_then(|v| v.as_str()) else {
        return false;
    };
    let Some(space_id) = payload
        .get("spaceId")
        .and_then(|v| v.as_str())
        .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())
    else {
        return false;
    };
    let Some(target_user_id) = payload
        .get("targetUserId")
        .and_then(|v| v.as_str())
        .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())
    else {
        return false;
    };
    if target_user_id != *local_user_id {
        return false;
    }

    match event_type {
        "voice:moderate_member" => {
            let Some(actor_id) = payload
                .get("actorId")
                .and_then(|v| v.as_str())
                .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())
            else {
                return false;
            };
            let req_perm = match payload.get("action").and_then(|v| v.as_str()) {
                Some("server_mute" | "server_unmute") => "mute_members",
                Some("server_deafen" | "server_undeafen") => "deafen_members",
                Some("disconnect") => "move_members",
                _ => return false,
            };
            crate::commands::spaces::can_moderate_target(
                db,
                &space_id,
                &actor_id,
                &target_user_id,
                req_perm,
            )
            .unwrap_or(false)
        }
        "voice:move_member" => {
            let Some(moved_by_id) = payload
                .get("movedById")
                .and_then(|v| v.as_str())
                .and_then(|s| uuid::Uuid::parse_str(s.trim()).ok())
            else {
                return false;
            };
            if moved_by_id == target_user_id {
                crate::commands::spaces::can_moderate(db, &space_id, &moved_by_id, "move_members")
                    .unwrap_or(false)
                    || crate::commands::spaces::can_moderate(
                        db,
                        &space_id,
                        &moved_by_id,
                        "manage_channels",
                    )
                    .unwrap_or(false)
            } else {
                crate::commands::spaces::can_moderate_target(
                    db,
                    &space_id,
                    &moved_by_id,
                    &target_user_id,
                    "move_members",
                )
                .unwrap_or(false)
                    || crate::commands::spaces::can_moderate_target(
                        db,
                        &space_id,
                        &moved_by_id,
                        &target_user_id,
                        "manage_channels",
                    )
                    .unwrap_or(false)
            }
        }
        _ => false,
    }
}

/// Connect with native-tls (schannel/OpenSSL): Cloudflare in front of
/// Supabase flags rustls' TLS fingerprint and answers the handshake with 400.
async fn connect_ws(
    request: tokio_tungstenite::tungstenite::http::Request<()>,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
        tokio_tungstenite::tungstenite::http::Response<Option<Vec<u8>>>,
    ),
    tokio_tungstenite::tungstenite::Error,
> {
    let tls = native_tls::TlsConnector::new().map_err(|e| {
        tokio_tungstenite::tungstenite::Error::Io(std::io::Error::other(
            e,
        ))
    })?;
    let connector = tokio_tungstenite::Connector::NativeTls(tls);
    connect_async_tls_with_config(request, None, false, Some(connector)).await
}

/// Maps Supabase `postgres_changes` table names to desktop frontend event names.
/// Intentionally keeps `"presence"` isolated to `"presence:changed"` so global
/// heartbeat churn does not trigger full server member-list reloads.
pub(crate) fn postgres_table_events(table: &str) -> &'static [&'static str] {
    match table {
        "presence" => &["presence:changed"],
        "users" => &["user:updated", "members:changed"],
        "spaces" | "memberships" => &["spaces:changed", "members:changed"],
        "roles" | "role_members" => &["roles:changed", "members:changed"],
        "channels" | "channel_members" => &["channels:changed"],
        "mls_welcomes" => &["mls:welcome"],
        "mls_commits" => &["mls:commit"],
        "mls_key_packages" => &["mls:key-package"],
        _ => &[],
    }
}

pub(crate) fn should_trigger_reconnect_on_phx_reply(topic: &str, reply_ref: Option<&str>) -> bool {
    topic == BROADCAST_TOPIC && reply_ref != Some("tok")
}

#[derive(Debug)]
pub(crate) struct HeartbeatWatchdog {
    pending_ref: Option<String>,
    sent_at: Option<std::time::Instant>,
    last_inbound_at: std::time::Instant,
}

impl HeartbeatWatchdog {
    pub(crate) fn new(now: std::time::Instant) -> Self {
        Self {
            pending_ref: None,
            sent_at: None,
            last_inbound_at: now,
        }
    }

    pub(crate) fn on_heartbeat_sent(
        &mut self,
        ref_id: String,
        now: std::time::Instant,
    ) -> Result<(), &'static str> {
        if self.pending_ref.is_some() {
            return Err("previous heartbeat unacknowledged");
        }
        self.pending_ref = Some(ref_id);
        self.sent_at = Some(now);
        Ok(())
    }

    pub(crate) fn on_inbound_activity(&mut self, now: std::time::Instant) {
        self.last_inbound_at = now;
    }

    pub(crate) fn on_frame_received(
        &mut self,
        topic: &str,
        event: &str,
        reply_ref: Option<&str>,
        now: std::time::Instant,
    ) {
        self.last_inbound_at = now;
        if topic == "phoenix" && event == "phx_reply" {
            let matches = match (self.pending_ref.as_deref(), reply_ref) {
                (Some(expected), Some(actual)) => expected == actual,
                (Some(_), None) => true,
                _ => false,
            };
            if matches {
                self.pending_ref = None;
                self.sent_at = None;
            }
        }
    }

    pub(crate) fn check_timeout(&self, now: std::time::Instant) -> Result<(), &'static str> {
        if let (Some(_), Some(sent_at)) = (&self.pending_ref, self.sent_at) {
            if now.saturating_duration_since(sent_at) >= HEARTBEAT_ACK_TIMEOUT {
                return Err("heartbeat ACK timed out");
            }
        }
        if now.saturating_duration_since(self.last_inbound_at) >= WS_IDLE_READ_TIMEOUT {
            return Err("websocket inbound idle timeout");
        }
        Ok(())
    }
}

pub(crate) fn jwt_is_expired_or_expiring(jwt: &str, leeway_secs: i64) -> bool {
    use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
    use base64::Engine as _;

    let Some(payload_b64) = jwt.split('.').nth(1) else {
        return false;
    };
    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .or_else(|_| URL_SAFE.decode(payload_b64))
        .ok();
    let Some(bytes) = decoded else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(exp) = val.get("exp").and_then(|v| v.as_i64()) else {
        return false;
    };
    chrono::Utc::now().timestamp().saturating_add(leeway_secs) >= exp
}

fn is_auth_rejection_detail(detail: &Value) -> bool {
    let text = detail.to_string().to_ascii_lowercase();
    text.contains("expired")
        || text.contains("jwt")
        || text.contains("unauthorized")
        || text.contains("invalid token")
        || text.contains("token")
}

#[cfg(test)]
mod tests {
    use super::{postgres_table_events, should_trigger_reconnect_on_phx_reply, BROADCAST_TOPIC};

    #[test]
    fn presence_table_does_not_emit_members_changed() {
        let events = postgres_table_events("presence");
        assert_eq!(events, &["presence:changed"]);
        assert!(!events.contains(&"members:changed"));
        assert!(postgres_table_events("memberships").contains(&"members:changed"));
        assert!(postgres_table_events("roles").contains(&"members:changed"));
    }

    #[test]
    fn phx_reply_tok_does_not_trigger_reconnect() {
        assert!(!should_trigger_reconnect_on_phx_reply(BROADCAST_TOPIC, Some("tok")));
        assert!(should_trigger_reconnect_on_phx_reply(BROADCAST_TOPIC, Some("4")));
        assert!(should_trigger_reconnect_on_phx_reply(BROADCAST_TOPIC, None));
        assert!(!should_trigger_reconnect_on_phx_reply("realtime:postgres_changes", Some("4")));
    }

    #[test]
    fn heartbeat_watchdog_detects_missing_ack_and_idle_socket() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let mut wd = super::HeartbeatWatchdog::new(start);

        // Sending a heartbeat and receiving its phx_reply ACK clears pending state.
        assert!(wd.on_heartbeat_sent("hb-1".into(), start).is_ok());
        assert!(wd.check_timeout(start + Duration::from_secs(5)).is_ok());
        wd.on_frame_received("phoenix", "phx_reply", Some("hb-1"), start + Duration::from_secs(6));
        assert!(wd.check_timeout(start + Duration::from_secs(20)).is_ok());

        // Missing ACK hits HEARTBEAT_ACK_TIMEOUT (10 s).
        let t2 = start + Duration::from_secs(21);
        assert!(wd.on_heartbeat_sent("hb-2".into(), t2).is_ok());
        assert!(wd.check_timeout(t2 + Duration::from_secs(9)).is_ok());
        assert!(wd.check_timeout(t2 + Duration::from_secs(10)).is_err());

        // Sending a second heartbeat while previous ACK is still missing fails immediately.
        assert!(wd.on_heartbeat_sent("hb-3".into(), t2 + Duration::from_secs(2)).is_err());

        // Idle socket with no inbound frames hits WS_IDLE_READ_TIMEOUT (45 s).
        let wd_idle = super::HeartbeatWatchdog::new(start);
        assert!(wd_idle.check_timeout(start + Duration::from_secs(44)).is_ok());
        assert!(wd_idle.check_timeout(start + Duration::from_secs(45)).is_err());
    }

    #[test]
    fn jwt_expiry_detector_catches_expired_tokens() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;

        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let expired_payload = URL_SAFE_NO_PAD.encode(
            serde_json::json!({ "exp": chrono::Utc::now().timestamp() - 30 }).to_string(),
        );
        let fresh_payload = URL_SAFE_NO_PAD.encode(
            serde_json::json!({ "exp": chrono::Utc::now().timestamp() + 1800 }).to_string(),
        );
        assert!(super::jwt_is_expired_or_expiring(
            &format!("{header}.{expired_payload}.sig"),
            0
        ));
        assert!(!super::jwt_is_expired_or_expiring(
            &format!("{header}.{fresh_payload}.sig"),
            60
        ));
    }

    #[test]
    fn p0_2_realtime_handshake_log_never_leaks_jwt_or_apikey() {
        let line = super::format_realtime_handshake_log(
            "GET",
            Some("api.example.com"),
            "/realtime/v1/websocket",
            true,
        );
        assert!(line.contains("api.example.com"));
        assert!(line.contains("auth=true"));
        assert!(!line.contains("Bearer"));
        assert!(!line.contains("apikey"));
        assert!(!line.contains("eyJ"));
    }

    #[test]
    fn p0_7_voice_broadcast_authorization_enforces_actor_permissions_and_hierarchy() {
        use crate::db::Database;
        use crate::models::space::Permissions;
        use uuid::Uuid;

        let tmp_dir = std::env::temp_dir().join(format!("velavox-p07-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let db_path = tmp_dir.join("test.db");
        let db = Database::open(&db_path).expect("temp db");
        db.run_migrations().expect("migrations");
        let space_id = Uuid::new_v4();
        let owner_id = Uuid::new_v4();
        let mod_id = Uuid::new_v4();
        let victim_id = Uuid::new_v4();
        let attacker_id = Uuid::new_v4();

        // Insert space owned by `owner_id` and deliberately set `is_owner = 1`
        // to prove local-owner flag cannot elevate an unprivileged attacker.
        db.execute(
            "INSERT INTO spaces (id, name, owner_id, member_count, is_owner) VALUES (?1, 'Test', ?2, 4, 1)",
            rusqlite::params![space_id.to_string(), owner_id.to_string()],
        )
        .unwrap();
        for uid in [owner_id, mod_id, victim_id, attacker_id] {
            db.add_space_member(&space_id, &uid).unwrap();
        }

        let mod_role_id = Uuid::new_v4();
        let mut mod_perms = Permissions::default();
        mod_perms.mute_members = true;
        mod_perms.move_members = true;
        db.upsert_role(&mod_role_id, &space_id, "VoiceMod", None, &mod_perms, 10)
            .unwrap();
        db.execute(
            "UPDATE space_members SET role_ids = ?1 WHERE space_id = ?2 AND user_id = ?3",
            rusqlite::params![
                serde_json::to_string(&vec![mod_role_id.to_string()]).unwrap(),
                space_id.to_string(),
                mod_id.to_string()
            ],
        )
        .unwrap();

        // 1. Unprivileged attacker trying to mute victim -> REJECTED.
        let forged_mute = serde_json::json!({
            "type": "voice:moderate_member",
            "spaceId": space_id.to_string(),
            "targetUserId": victim_id.to_string(),
            "actorId": attacker_id.to_string(),
            "action": "server_mute",
        });
        assert!(!super::authorize_voice_broadcast_event(&db, &victim_id, &forged_mute));

        // 2. Unprivileged attacker trying to force-move owner (when is_owner=1) -> REJECTED.
        let forged_move_owner = serde_json::json!({
            "type": "voice:move_member",
            "spaceId": space_id.to_string(),
            "targetUserId": owner_id.to_string(),
            "movedById": attacker_id.to_string(),
        });
        assert!(!super::authorize_voice_broadcast_event(&db, &owner_id, &forged_move_owner));

        // 3. Moderator trying to mute the space owner -> REJECTED (hierarchy).
        let mod_vs_owner = serde_json::json!({
            "type": "voice:moderate_member",
            "spaceId": space_id.to_string(),
            "targetUserId": owner_id.to_string(),
            "actorId": mod_id.to_string(),
            "action": "server_mute",
        });
        assert!(!super::authorize_voice_broadcast_event(&db, &owner_id, &mod_vs_owner));

        // 4. Moderator muting lower-ranked victim -> ALLOWED.
        let mod_vs_victim = serde_json::json!({
            "type": "voice:moderate_member",
            "spaceId": space_id.to_string(),
            "targetUserId": victim_id.to_string(),
            "actorId": mod_id.to_string(),
            "action": "server_mute",
        });
        assert!(super::authorize_voice_broadcast_event(&db, &victim_id, &mod_vs_victim));

        // 5. Space owner moving victim -> ALLOWED.
        let owner_moves_victim = serde_json::json!({
            "type": "voice:move_member",
            "spaceId": space_id.to_string(),
            "targetUserId": victim_id.to_string(),
            "movedById": owner_id.to_string(),
        });
        assert!(super::authorize_voice_broadcast_event(&db, &victim_id, &owner_moves_victim));

        drop(db);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn m6_extract_voice_moderation_actor_only_accepts_targeted_moderation_events() {
        let local_id = uuid::Uuid::new_v4();
        let other_id = uuid::Uuid::new_v4();
        let space_id = uuid::Uuid::new_v4();
        let actor_id = uuid::Uuid::new_v4();

        let targeted_mod = serde_json::json!({
            "type": "voice:moderate_member",
            "spaceId": space_id.to_string(),
            "targetUserId": local_id.to_string(),
            "actorId": actor_id.to_string(),
            "action": "server_mute",
        });
        assert_eq!(
            super::extract_voice_moderation_actor(&local_id, &targeted_mod),
            Some((space_id, actor_id))
        );

        let targeted_move = serde_json::json!({
            "type": "voice:move_member",
            "spaceId": space_id.to_string(),
            "targetUserId": local_id.to_string(),
            "movedById": actor_id.to_string(),
        });
        assert_eq!(
            super::extract_voice_moderation_actor(&local_id, &targeted_move),
            Some((space_id, actor_id))
        );

        // Event targeting a different user must never trigger a remote lookup.
        let other_target = serde_json::json!({
            "type": "voice:moderate_member",
            "spaceId": space_id.to_string(),
            "targetUserId": other_id.to_string(),
            "actorId": actor_id.to_string(),
        });
        assert_eq!(super::extract_voice_moderation_actor(&local_id, &other_target), None);

        // Unrelated event type must return None.
        let unrelated = serde_json::json!({
            "type": "voice_presence",
            "spaceId": space_id.to_string(),
            "targetUserId": local_id.to_string(),
            "actorId": actor_id.to_string(),
        });
        assert_eq!(super::extract_voice_moderation_actor(&local_id, &unrelated), None);
    }
}

