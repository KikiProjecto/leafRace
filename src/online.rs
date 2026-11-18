//! Non-blocking client transport for the online room service.
//!
//! The worker owns all HTTP and WebSocket I/O on a dedicated Tokio thread. Bevy
//! systems communicate with it through bounded queues, so slow or unavailable
//! servers cannot stall the game loop.

use std::{
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

use bevy::prelude::*;
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, Method, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use zeroize::{Zeroize, Zeroizing};

const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_MESSAGE_BYTES: usize = 4 * 1024;
const COMMAND_CAPACITY: usize = 64;
const EVENT_CAPACITY: usize = 256;
const SOCKET_CAPACITY: usize = 64;

/// Starts the asynchronous network worker and inserts [`OnlineClient`].
pub struct OnlineClientPlugin;

impl Plugin for OnlineClientPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, start_worker);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnlineStatus {
    #[default]
    Offline,
    Authenticated,
    InRoom,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RoomPlayer {
    pub username: String,
    #[serde(default)]
    pub ready: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RoomInfo {
    pub code: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub players: Vec<RoomPlayer>,
    #[serde(default = "room_capacity")]
    pub capacity: u8,
    #[serde(default = "default_laps")]
    pub laps: u8,
    #[serde(default)]
    pub public: bool,
    #[serde(default)]
    pub started: bool,
}

fn room_capacity() -> u8 {
    4
}

fn default_laps() -> u8 {
    3
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RemoteRider {
    pub username: String,
    pub distance: f32,
    pub lateral: f32,
    pub vertical: f32,
    pub speed: f32,
    pub lap: u32,
}

#[derive(Clone, Debug)]
pub enum OnlineEvent {
    Authenticated {
        username: String,
    },
    LoggedOut,
    RoomList(Vec<RoomInfo>),
    RoomJoined(RoomInfo),
    RoomUpdated(RoomInfo),
    RoomLeft,
    Started,
    Chat {
        from: String,
        text: String,
    },
    RemoteInput {
        from: String,
        seq: u64,
        steer: f32,
        lift: f32,
        throttle: f32,
        boost: bool,
        guard: bool,
        fire: bool,
        weapon: u8,
    },
    Snapshot {
        from: String,
        seq: u64,
        riders: Vec<RemoteRider>,
    },
    Error {
        message: String,
    },
    Disconnected {
        message: String,
    },
}

#[derive(Clone, Debug, Default)]
pub struct OnlineView {
    pub status: OnlineStatus,
    pub username: Option<String>,
    pub room: Option<RoomInfo>,
    pub rooms: Vec<RoomInfo>,
    pub last_error: Option<String>,
}

/// Commands sent from UI/gameplay systems to the worker.
///
/// Passwords are intentionally not `Debug` and are erased by the worker after
/// serializing an authentication request.
pub enum OnlineRequest {
    SignUp {
        username: String,
        password: String,
    },
    Login {
        username: String,
        password: String,
    },
    Logout,
    CreateRoom {
        name: String,
        public: bool,
        laps: u8,
    },
    JoinRoom {
        code: String,
    },
    ListRooms,
    LeaveRoom,
    StartRoom,
    Chat {
        text: String,
    },
    SendInput {
        seq: u64,
        steer: f32,
        lift: f32,
        throttle: f32,
        boost: bool,
        guard: bool,
        fire: bool,
        weapon: u8,
    },
    SendSnapshot {
        seq: u64,
        riders: Vec<RemoteRider>,
    },
}

impl OnlineRequest {
    fn clear_secret(&mut self) {
        if let Self::SignUp { password, .. } | Self::Login { password, .. } = self {
            password.zeroize();
        }
    }

    fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::SignUp { username, password } | Self::Login { username, password } => {
                if !(3..=24).contains(&username.len()) {
                    return Err("Username must be 3 to 24 bytes");
                }
                if !username
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                {
                    return Err("Username may use letters, numbers, underscore and dash");
                }
                if !(12..=128).contains(&password.len()) {
                    return Err("Password must be 12 to 128 bytes");
                }
            }
            Self::CreateRoom { name, laps, .. } => {
                if name.trim().is_empty() || name.len() > 40 {
                    return Err("Room name must be 1 to 40 bytes");
                }
                if ![1, 3, 5].contains(laps) {
                    return Err("Choose 1, 3 or 5 laps");
                }
            }
            Self::JoinRoom { code } => {
                if !(4..=12).contains(&code.len())
                    || !code.bytes().all(|b| b.is_ascii_alphanumeric())
                {
                    return Err("Room code must be 4 to 12 letters or numbers");
                }
            }
            Self::Chat { text } if text.is_empty() => return Err("Message cannot be empty"),
            Self::Chat { text } if text.len() > 256 => return Err("Message is too long"),
            Self::SendInput {
                steer,
                lift,
                throttle,
                ..
            } if !steer.is_finite()
                || !lift.is_finite()
                || !throttle.is_finite()
                || steer.abs() > 1.0
                || lift.abs() > 1.0
                || throttle.abs() > 1.0 =>
            {
                return Err("Invalid input values");
            }
            Self::SendSnapshot { riders, .. } if riders.len() > 4 => {
                return Err("Snapshot has too many riders");
            }
            Self::SendSnapshot { riders, .. } if riders.iter().any(|r| !valid_rider(r)) => {
                return Err("Snapshot has invalid values");
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Resource)]
pub struct OnlineClient {
    commands: Option<Sender<OnlineRequest>>,
    events: Mutex<Receiver<OnlineEvent>>,
    view: OnlineView,
}

impl Default for OnlineClient {
    fn default() -> Self {
        let (_command_tx, _command_rx) = tokio::sync::mpsc::channel::<OnlineRequest>(1);
        let (_event_tx, event_rx) = tokio::sync::mpsc::channel::<OnlineEvent>(1);
        Self {
            commands: None,
            events: Mutex::new(event_rx),
            view: OnlineView::default(),
        }
    }
}

impl OnlineClient {
    /// Queue a command without waiting. Returns a short UI-safe error on failure.
    pub fn request(&self, mut request: OnlineRequest) -> Result<(), &'static str> {
        if let Err(message) = request.validate() {
            request.clear_secret();
            return Err(message);
        }
        let Some(commands) = &self.commands else {
            request.clear_secret();
            return Err("Online service is not initialized");
        };
        match commands.try_send(request) {
            Ok(()) => Ok(()),
            Err(tokio::sync::mpsc::error::TrySendError::Full(mut request)) => {
                request.clear_secret();
                Err("Online request queue is full")
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(mut request)) => {
                request.clear_secret();
                Err("Online service stopped")
            }
        }
    }

    pub fn view(&self) -> &OnlineView {
        &self.view
    }

    /// Drain received events on the Bevy thread and update the convenient view.
    pub fn drain_events(&mut self) -> Vec<OnlineEvent> {
        let drained = {
            let Ok(events) = self.events.get_mut() else {
                return Vec::new();
            };
            let mut drained = Vec::new();
            while let Ok(event) = events.try_recv() {
                drained.push(event);
            }
            drained
        };
        for event in &drained {
            self.apply_view(event);
        }
        drained
    }

    fn apply_view(&mut self, event: &OnlineEvent) {
        match event {
            OnlineEvent::Authenticated { username } => {
                self.view.status = OnlineStatus::Authenticated;
                self.view.username = Some(username.clone());
                self.view.last_error = None;
            }
            OnlineEvent::LoggedOut => self.view = OnlineView::default(),
            OnlineEvent::RoomList(rooms) => self.view.rooms = rooms.clone(),
            OnlineEvent::RoomJoined(room) | OnlineEvent::RoomUpdated(room) => {
                self.view.room = Some(room.clone());
                self.view.status = OnlineStatus::InRoom;
            }
            OnlineEvent::RoomLeft => {
                self.view.room = None;
                self.view.status = if self.view.username.is_some() {
                    OnlineStatus::Authenticated
                } else {
                    OnlineStatus::Offline
                };
            }
            OnlineEvent::Error { message } | OnlineEvent::Disconnected { message } => {
                self.view.last_error = Some(message.clone());
                if matches!(event, OnlineEvent::Disconnected { .. }) {
                    self.view.room = None;
                    self.view.status = if self.view.username.is_some() {
                        OnlineStatus::Authenticated
                    } else {
                        OnlineStatus::Offline
                    };
                }
            }
            OnlineEvent::Started
            | OnlineEvent::Chat { .. }
            | OnlineEvent::RemoteInput { .. }
            | OnlineEvent::Snapshot { .. } => {}
        }
    }
}

fn start_worker(mut commands: Commands) {
    let (command_tx, command_rx) = tokio::sync::mpsc::channel(COMMAND_CAPACITY);
    let (event_tx, event_rx) = tokio::sync::mpsc::channel(EVENT_CAPACITY);
    let base = std::env::var("ONLINE_SERVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:4000".to_owned())
        .trim_end_matches('/')
        .to_owned();
    let spawn = thread::Builder::new()
        .name("leaf-race-online".into())
        .spawn(move || {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                runtime.block_on(run_worker(command_rx, event_tx, base));
            }
        });
    commands.insert_resource(OnlineClient {
        commands: spawn.ok().map(|_| command_tx),
        events: Mutex::new(event_rx),
        view: OnlineView::default(),
    });
}

struct Session {
    token: Zeroizing<String>,
    room: Option<RoomInfo>,
    socket: Option<Sender<Message>>,
    last_input: Option<(Instant, u64)>,
    last_snapshot: Option<(Instant, u64)>,
}

async fn run_worker(
    mut commands: Receiver<OnlineRequest>,
    events: Sender<OnlineEvent>,
    base: String,
) {
    if !valid_http_base(&base) {
        emit(
            &events,
            OnlineEvent::Error {
                message: "Online server must use HTTPS (local HTTP is development-only)".into(),
            },
        );
        return;
    }
    let http = match Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            emit(
                &events,
                OnlineEvent::Error {
                    message: "Could not initialize network client".into(),
                },
            );
            return;
        }
    };
    let mut session: Option<Session> = None;
    while let Some(request) = commands.recv().await {
        process(request, &http, &base, &events, &mut session).await;
    }
    if let Some(session) = session
        && let Some(socket) = session.socket
    {
        let _ = socket.send(Message::Close(None)).await;
    }
}

async fn process(
    mut request: OnlineRequest,
    http: &Client,
    base: &str,
    events: &Sender<OnlineEvent>,
    session: &mut Option<Session>,
) {
    let signup = matches!(&request, OnlineRequest::SignUp { .. });
    match &mut request {
        OnlineRequest::SignUp { username, password }
        | OnlineRequest::Login { username, password } => {
            if session.is_some() {
                logout(http, base, session).await;
                emit(events, OnlineEvent::LoggedOut);
            }
            let route = if signup { "signup" } else { "login" };
            let result =
                auth_request(http, &format!("{base}/api/{route}"), username, password).await;
            match result {
                Ok(reply) => {
                    *session = Some(Session {
                        token: Zeroizing::new(reply.token),
                        room: None,
                        socket: None,
                        last_input: None,
                        last_snapshot: None,
                    });
                    emit(
                        events,
                        OnlineEvent::Authenticated {
                            username: reply.username,
                        },
                    );
                }
                Err(message) => emit(events, OnlineEvent::Error { message }),
            }
        }
        OnlineRequest::Logout => {
            logout(http, base, session).await;
            emit(events, OnlineEvent::LoggedOut);
        }
        OnlineRequest::ListRooms => {
            if let Some(auth) = session.as_ref() {
                match api_request::<Vec<RoomInfo>>(
                    http,
                    Method::GET,
                    &format!("{base}/api/rooms"),
                    Some(auth.token.as_str()),
                    None,
                )
                .await
                {
                    Ok(rooms) if rooms.len() <= 256 && rooms.iter().all(valid_room) => {
                        emit(events, OnlineEvent::RoomList(rooms))
                    }
                    Ok(_) => error(events, "Online service returned too many rooms"),
                    Err(message) => emit(events, OnlineEvent::Error { message }),
                }
            } else {
                error(events, "Sign in before browsing rooms");
            }
        }
        OnlineRequest::CreateRoom { name, public, laps } => {
            if let Some(auth) = session.as_mut() {
                match api_request::<RoomInfo>(
                    http,
                    Method::POST,
                    &format!("{base}/api/rooms"),
                    Some(auth.token.as_str()),
                    Some(json!({"name":name,"public":public,"laps":laps})),
                )
                .await
                {
                    Ok(room) if valid_room(&room) => enter_room(auth, room, base, events).await,
                    Ok(_) => error(events, "Online service returned an invalid room"),
                    Err(message) => emit(events, OnlineEvent::Error { message }),
                }
            } else {
                error(events, "Sign in before creating a room");
            }
        }
        OnlineRequest::JoinRoom { code } => {
            if let Some(auth) = session.as_mut() {
                match api_request::<RoomInfo>(
                    http,
                    Method::POST,
                    &format!("{base}/api/rooms/{code}/join"),
                    Some(auth.token.as_str()),
                    Some(json!({})),
                )
                .await
                {
                    Ok(room) if valid_room(&room) => enter_room(auth, room, base, events).await,
                    Ok(_) => error(events, "Online service returned an invalid room"),
                    Err(message) => emit(events, OnlineEvent::Error { message }),
                }
            } else {
                error(events, "Sign in before joining a room");
            }
        }
        OnlineRequest::LeaveRoom => {
            if let Some(auth) = session.as_mut() {
                if let Some(room) = auth.room.take() {
                    let _ = api_request::<Value>(
                        http,
                        Method::POST,
                        &format!("{base}/api/rooms/{}/leave", room.code),
                        Some(auth.token.as_str()),
                        Some(json!({})),
                    )
                    .await;
                }
                if let Some(socket) = auth.socket.take() {
                    let _ = socket.send(Message::Close(None)).await;
                }
            }
            emit(events, OnlineEvent::RoomLeft);
        }
        OnlineRequest::StartRoom => {
            if let Some(auth) = session.as_ref() {
                if let Some(room) = auth.room.as_ref() {
                    match api_request::<Value>(
                        http,
                        Method::POST,
                        &format!("{base}/api/rooms/{}/start", room.code),
                        Some(auth.token.as_str()),
                        Some(json!({})),
                    )
                    .await
                    {
                        Ok(_) => emit(events, OnlineEvent::Started),
                        Err(message) => emit(events, OnlineEvent::Error { message }),
                    }
                } else {
                    error(events, "Join a room before starting");
                }
            } else {
                error(events, "Sign in before starting");
            }
        }
        OnlineRequest::Chat { text } => {
            send_ws(session, json!({"type":"chat","text":text}), events);
        }
        OnlineRequest::SendInput {
            seq,
            steer,
            lift,
            throttle,
            boost,
            guard,
            fire,
            weapon,
        } => {
            let now = Instant::now();
            if let Some(auth) = session.as_mut() {
                let allowed = auth.last_input.is_none_or(|(last_at, last_seq)| {
                    now.duration_since(last_at) >= Duration::from_millis(50) && *seq > last_seq
                });
                if !allowed {
                    return;
                }
                auth.last_input = Some((now, *seq));
            } else {
                error(events, "Join a room before sending race input");
                return;
            }
            send_ws(
                session,
                json!({"type":"input","seq":seq,"steer":steer,"lift":lift,"throttle":throttle,"boost":boost,"guard":guard,"fire":fire,"weapon":weapon}),
                events,
            );
        }
        OnlineRequest::SendSnapshot { seq, riders } => {
            let now = Instant::now();
            if let Some(auth) = session.as_mut() {
                let allowed = auth.last_snapshot.is_none_or(|(last_at, last_seq)| {
                    now.duration_since(last_at) >= Duration::from_millis(50) && *seq > last_seq
                });
                if !allowed {
                    return;
                }
                auth.last_snapshot = Some((now, *seq));
            } else {
                error(events, "Join a room before sending race snapshots");
                return;
            }
            send_ws(
                session,
                json!({"type":"snapshot","seq":seq,"riders":riders}),
                events,
            );
        }
    }
}

#[derive(Serialize)]
struct Credentials<'a> {
    username: &'a str,
    password: &'a str,
}

async fn auth_request(
    http: &Client,
    url: &str,
    username: &str,
    password: &mut String,
) -> Result<AuthReply, String> {
    let builder = http.post(url).json(&Credentials { username, password });
    password.zeroize();
    let mut reply: AuthReply = send_request(builder).await?;
    if !(3..=24).contains(&reply.username.len())
        || !reply
            .username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        || reply.token.is_empty()
        || reply.token.len() > 256
    {
        reply.token.zeroize();
        return Err("Invalid response from online service".into());
    }
    Ok(reply)
}

async fn send_request<T: for<'de> Deserialize<'de>>(
    builder: reqwest::RequestBuilder,
) -> Result<T, String> {
    let response = builder
        .send()
        .await
        .map_err(|_| "Online service unavailable".to_owned())?;
    decode_response(response).await
}

async fn decode_response<T: for<'de> Deserialize<'de>>(response: Response) -> Result<T, String> {
    let status = response.status();
    let bytes = bounded_body(response).await?;
    if !status.is_success() {
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("message")
                    .or_else(|| v.get("error"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| status_message(status).to_owned());
        return Err(message.chars().take(180).collect());
    }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid response from online service".to_owned())
}

async fn api_request<T: for<'de> Deserialize<'de>>(
    client: &Client,
    method: Method,
    url: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<T, String> {
    let mut request = client.request(method, url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    send_request(request).await
}

async fn revoke_session(http: &Client, base: &str, token: &str) -> Result<(), String> {
    let request = build_logout_request(http, base, token)?;
    let response = http
        .execute(request)
        .await
        .map_err(|_| "Online service unavailable".to_owned())?;
    let reply: LogoutReply = decode_response(response).await?;
    if reply.ok {
        Ok(())
    } else {
        Err("Online service could not revoke the session".into())
    }
}

fn build_logout_request(
    http: &Client,
    base: &str,
    token: &str,
) -> Result<reqwest::Request, String> {
    http.post(format!("{base}/api/logout"))
        .bearer_auth(token)
        .json(&json!({}))
        .build()
        .map_err(|_| "Could not prepare logout request".to_owned())
}

async fn logout(http: &Client, base: &str, session: &mut Option<Session>) {
    if let Some(auth) = session.as_ref() {
        // Ask the server to invalidate account sessions first. This is
        // best-effort: local credentials are still erased if offline.
        let _ = revoke_session(http, base, auth.token.as_str()).await;
    }
    if let Some(mut old) = session.take()
        && let Some(socket) = old.socket.take()
    {
        let _ =
            tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
        // `old` drops here; Zeroizing clears the bearer token even on failure.
    }
}

fn send_ws(session: &Option<Session>, value: Value, events: &Sender<OnlineEvent>) {
    let Some(sender) = session.as_ref().and_then(|s| s.socket.as_ref()) else {
        error(events, "Join a room to send online messages");
        return;
    };
    let Ok(text) = serde_json::to_string(&value) else {
        error(events, "Could not encode room message");
        return;
    };
    if text.len() > MAX_MESSAGE_BYTES {
        error(events, "Room message is too large");
        return;
    }
    match sender.try_send(Message::Text(text.into())) {
        Ok(()) => {}
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            error(events, "Room message queue is full");
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
            emit(
                events,
                OnlineEvent::Disconnected {
                    message: "Room connection closed".into(),
                },
            );
        }
    }
}

async fn enter_room(
    session: &mut Session,
    room: RoomInfo,
    base: &str,
    events: &Sender<OnlineEvent>,
) {
    if let Some(old_socket) = session.socket.take() {
        let _ = old_socket.send(Message::Close(None)).await;
    }
    let ws_url = match websocket_url(base, &room.code) {
        Ok(url) => url,
        Err(message) => {
            error(events, message);
            return;
        }
    };
    let ws_config = WebSocketConfig::default()
        .read_buffer_size(MAX_MESSAGE_BYTES)
        .write_buffer_size(MAX_MESSAGE_BYTES)
        .max_write_buffer_size(MAX_MESSAGE_BYTES * 3)
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    match tokio::time::timeout(
        Duration::from_secs(8),
        connect_async_with_config(ws_url, Some(ws_config), false),
    )
    .await
    {
        Ok(Ok((socket, _))) => {
            let (mut writer, mut reader) = socket.split();
            let (outgoing, mut outgoing_rx) = tokio::sync::mpsc::channel(SOCKET_CAPACITY);
            let token = session.token.as_str();
            let auth_frame = Zeroizing::new(
                serde_json::to_string(&WebSocketAuth {
                    message_type: "authenticate",
                    token,
                })
                .unwrap_or_default(),
            );
            if auth_frame.is_empty() {
                error(events, "Could not authenticate room connection");
                return;
            }
            let auth_message = Message::Text(auth_frame.as_str().into());
            if writer.send(auth_message).await.is_err() {
                emit(
                    events,
                    OnlineEvent::Disconnected {
                        message: "Room authentication failed".into(),
                    },
                );
                return;
            }
            let event_tx = events.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        message = reader.next() => match message {
                            Some(Ok(Message::Text(text))) if text.len() <= MAX_MESSAGE_BYTES => {
                                handle_server_message(text.as_str(), &event_tx);
                            }
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                                emit(&event_tx, OnlineEvent::Disconnected { message: "Room connection closed".into() });
                                break;
                            }
                            Some(Ok(Message::Ping(data))) => {
                                if writer.send(Message::Pong(data)).await.is_err() { break; }
                            }
                            _ => {}
                        },
                        outgoing = outgoing_rx.recv() => match outgoing {
                            Some(message) => if writer.send(message).await.is_err() { break; },
                            None => break,
                        },
                    }
                }
            });
            session.socket = Some(outgoing);
            session.room = Some(room.clone());
            session.last_input = None;
            session.last_snapshot = None;
            emit(events, OnlineEvent::RoomJoined(room));
        }
        Ok(Err(_)) => emit(
            events,
            OnlineEvent::Error {
                message: "Could not connect to room service".into(),
            },
        ),
        Err(_) => emit(
            events,
            OnlineEvent::Error {
                message: "Room service connection timed out".into(),
            },
        ),
    }
}

fn websocket_url(base: &str, room_code: &str) -> Result<String, &'static str> {
    if !(4..=12).contains(&room_code.len())
        || !room_code.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return Err("Invalid room code from online service");
    }
    let mut url = reqwest::Url::parse(base).map_err(|_| "Invalid online server URL")?;
    let host = url.host_str().unwrap_or_default();
    match url.scheme() {
        "https" => url
            .set_scheme("wss")
            .map_err(|_| "Invalid online server URL")?,
        "http" if matches!(host, "localhost" | "127.0.0.1" | "::1") => url
            .set_scheme("ws")
            .map_err(|_| "Invalid online server URL")?,
        "ws" if matches!(host, "localhost" | "127.0.0.1" | "::1") => {}
        "wss" => {}
        _ => return Err("Public online servers must use HTTPS/WSS"),
    }
    url.set_path(&format!("/api/rooms/{room_code}/ws"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.into())
}

fn valid_http_base(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => matches!(
            url.host_str().unwrap_or_default(),
            "localhost" | "127.0.0.1" | "::1"
        ),
        _ => false,
    }
}

fn handle_server_message(text: &str, events: &Sender<OnlineEvent>) {
    if text.len() > MAX_MESSAGE_BYTES {
        return;
    }
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return;
    };
    match value.get("type").and_then(Value::as_str) {
        Some("room") => {
            if let Ok(room) = serde_json::from_value::<RoomInfo>(value)
                && valid_room(&room)
            {
                emit(events, OnlineEvent::RoomUpdated(room));
            }
        }
        Some("input") => {
            let parsed = (
                value.get("from").and_then(Value::as_str),
                value.get("seq").and_then(Value::as_u64),
                value.get("steer").and_then(Value::as_f64),
                value.get("lift").and_then(Value::as_f64),
                value.get("throttle").and_then(Value::as_f64),
            );
            if let (Some(from), Some(seq), Some(steer), Some(lift), Some(throttle)) = parsed
                && [steer, lift, throttle]
                    .iter()
                    .all(|v| v.is_finite() && v.abs() <= 1.0)
            {
                emit(
                    events,
                    OnlineEvent::RemoteInput {
                        from: from.chars().take(24).collect(),
                        seq,
                        steer: steer as f32,
                        lift: lift as f32,
                        throttle: throttle as f32,
                        boost: value.get("boost").and_then(Value::as_bool).unwrap_or(false),
                        guard: value.get("guard").and_then(Value::as_bool).unwrap_or(false),
                        fire: value.get("fire").and_then(Value::as_bool).unwrap_or(false),
                        weapon: value
                            .get("weapon")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                            .min(u8::MAX as u64) as u8,
                    },
                );
            }
        }
        Some("snapshot") => {
            if let Ok(snapshot) = serde_json::from_value::<SnapshotReply>(value)
                && snapshot.riders.len() <= 4
                && snapshot.riders.iter().all(valid_rider)
            {
                emit(
                    events,
                    OnlineEvent::Snapshot {
                        from: snapshot.from.chars().take(24).collect(),
                        seq: snapshot.seq,
                        riders: snapshot.riders,
                    },
                );
            }
        }
        Some("chat") => {
            if let (Some(from), Some(text)) = (
                value.get("from").and_then(Value::as_str),
                value.get("text").and_then(Value::as_str),
            ) && text.len() <= 256
            {
                emit(
                    events,
                    OnlineEvent::Chat {
                        from: from.chars().take(24).collect(),
                        text: text.to_owned(),
                    },
                );
            }
        }
        Some("error") => emit(
            events,
            OnlineEvent::Error {
                message: value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Room service error")
                    .chars()
                    .take(160)
                    .collect(),
            },
        ),
        _ => {}
    }
}

fn valid_rider(rider: &RemoteRider) -> bool {
    rider.username.len() <= 24
        && rider.distance.is_finite()
        && rider.distance.abs() <= 1_000_000.0
        && rider.lateral.is_finite()
        && rider.vertical.is_finite()
        && rider.speed.is_finite()
        && rider.lateral.abs() <= 256.0
        && rider.vertical.abs() <= 128.0
        && rider.speed.abs() <= 512.0
}

fn valid_room(room: &RoomInfo) -> bool {
    (4..=12).contains(&room.code.len())
        && room.code.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && room.name.len() <= 40
        && (3..=24).contains(&room.host.len())
        && room
            .host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        && (2..=4).contains(&room.capacity)
        && [1, 3, 5].contains(&room.laps)
        && room.players.len() <= room.capacity as usize
        && room.players.iter().all(|player| {
            (3..=24).contains(&player.username.len())
                && player
                    .username
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        })
}

async fn bounded_body(mut response: Response) -> Result<Zeroizing<Vec<u8>>, String> {
    if response
        .content_length()
        .is_some_and(|size| size > MAX_RESPONSE_BYTES as u64)
    {
        return Err("Online response is too large".into());
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Online service unavailable".to_owned())?
    {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err("Online response is too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn status_message(status: reqwest::StatusCode) -> &'static str {
    match status {
        reqwest::StatusCode::UNAUTHORIZED => "Sign-in failed",
        reqwest::StatusCode::CONFLICT => "Name or room is already taken",
        reqwest::StatusCode::NOT_FOUND => "Room not found",
        reqwest::StatusCode::TOO_MANY_REQUESTS => "Please wait before trying again",
        _ => "Online request was rejected",
    }
}

fn error(events: &Sender<OnlineEvent>, message: &str) {
    emit(
        events,
        OnlineEvent::Error {
            message: message.to_owned(),
        },
    );
}

fn emit(events: &Sender<OnlineEvent>, event: OnlineEvent) {
    // Never wait on the game thread or socket reader if the UI is behind.
    let _ = events.try_send(event);
}

#[derive(Deserialize)]
struct AuthReply {
    token: String,
    username: String,
}

#[derive(Deserialize)]
struct LogoutReply {
    ok: bool,
}

#[derive(Serialize)]
struct WebSocketAuth<'a> {
    #[serde(rename = "type")]
    message_type: &'static str,
    token: &'a str,
}

#[derive(Deserialize)]
struct SnapshotReply {
    from: String,
    seq: u64,
    riders: Vec<RemoteRider>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_validation_rejects_weak_credentials_and_hostile_rooms() {
        assert!(
            OnlineRequest::SignUp {
                username: "ab".into(),
                password: "long-password".into()
            }
            .validate()
            .is_err()
        );
        assert!(
            OnlineRequest::Login {
                username: "valid_name".into(),
                password: "short".into()
            }
            .validate()
            .is_err()
        );
        assert!(
            OnlineRequest::JoinRoom {
                code: "bad code".into()
            }
            .validate()
            .is_err()
        );
        assert!(
            OnlineRequest::CreateRoom {
                name: "A".into(),
                public: true,
                laps: 2
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn snapshots_reject_nan_and_nonfinite_motion() {
        assert!(!valid_rider(&RemoteRider {
            username: "guest".into(),
            distance: f32::NAN,
            lateral: 0.0,
            vertical: 0.0,
            speed: 20.0,
            lap: 0,
        }));
        assert!(
            OnlineRequest::SendInput {
                seq: 0,
                steer: f32::INFINITY,
                lift: 0.0,
                throttle: 0.0,
                boost: false,
                guard: false,
                fire: false,
                weapon: 0,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn websocket_room_event_deserializes_and_limits_room_players() {
        let (events, mut receiver) = tokio::sync::mpsc::channel(4);
        handle_server_message(
            r#"{"type":"room","code":"ABCD12","host":"host","players":[{"username":"host","ready":true}],"laps":3,"started":false}"#,
            &events,
        );
        assert!(
            matches!(receiver.try_recv(), Ok(OnlineEvent::RoomUpdated(RoomInfo { code, .. })) if code == "ABCD12")
        );
        handle_server_message(&" ".repeat(MAX_MESSAGE_BYTES + 1), &events);
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn public_plain_http_and_websocket_are_rejected() {
        assert!(!valid_http_base("http://example.com"));
        assert!(valid_http_base("https://example.com"));
        assert!(valid_http_base("http://localhost:4000"));
        assert!(websocket_url("http://example.com", "ABCD").is_err());
        assert!(websocket_url("ws://example.com", "ABCD").is_err());
        assert!(
            websocket_url("https://example.com", "ABCD")
                .unwrap()
                .starts_with("wss://")
        );
        assert!(
            websocket_url("http://127.0.0.1:8792", "ABCD")
                .unwrap()
                .starts_with("ws://")
        );
    }

    #[tokio::test]
    async fn unavailable_local_service_returns_safe_error() {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let result = api_request::<Value>(
            &client,
            Method::GET,
            "http://127.0.0.1:0/api/me",
            None,
            None,
        )
        .await;
        assert_eq!(result.unwrap_err(), "Online service unavailable");
    }

    #[tokio::test]
    async fn authentication_erases_password_when_server_is_unavailable() {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let mut password = "correct horse battery".to_owned();
        let result = auth_request(
            &client,
            "http://127.0.0.1:0/api/login",
            "race_player",
            &mut password,
        )
        .await;
        assert!(password.is_empty());
        assert!(matches!(result, Err(message) if message == "Online service unavailable"));
    }

    #[test]
    fn logout_request_uses_bearer_and_empty_json_body() {
        let client = Client::new();
        let request =
            build_logout_request(&client, "https://example.test", "private-test-token").unwrap();

        assert_eq!(request.method(), Method::POST);
        assert_eq!(request.url().path(), "/api/logout");
        assert_eq!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .unwrap(),
            "Bearer private-test-token"
        );
        assert_eq!(
            request.body().and_then(reqwest::Body::as_bytes),
            Some(b"{}".as_slice())
        );
        assert!(
            serde_json::from_slice::<LogoutReply>(b"{\"ok\":true}")
                .unwrap()
                .ok
        );
        assert!(
            !serde_json::from_slice::<LogoutReply>(b"{\"ok\":false}")
                .unwrap()
                .ok
        );
    }

    #[test]
    fn ten_and_eleven_byte_passwords_are_rejected() {
        let ten_bytes = "0123456789";
        let eleven_bytes = "01234567890";
        assert_eq!(ten_bytes.len(), 10);
        assert_eq!(eleven_bytes.len(), 11);
        for password in [ten_bytes, eleven_bytes] {
            assert!(
                OnlineRequest::Login {
                    username: "race_player".into(),
                    password: password.to_owned(),
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            OnlineRequest::Login {
                username: "race_player".into(),
                password: "0123456789ab".into(),
            }
            .validate()
            .is_ok()
        );
    }

    #[tokio::test]
    async fn logout_clears_local_session_when_server_is_offline() {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let (socket, _receiver) = tokio::sync::mpsc::channel(1);
        let mut session = Some(Session {
            token: Zeroizing::new("private-test-token".to_owned()),
            room: None,
            socket: Some(socket),
            last_input: None,
            last_snapshot: None,
        });

        logout(&client, "http://127.0.0.1:0", &mut session).await;

        assert!(session.is_none());
    }

    #[test]
    fn uninitialized_client_fails_cleanly_when_used_offline() {
        let client = OnlineClient::default();
        assert_eq!(
            client.request(OnlineRequest::ListRooms),
            Err("Online service is not initialized")
        );
    }

    #[test]
    fn room_payloads_are_checked_before_use() {
        let room = RoomInfo {
            code: "ABCD12".into(),
            name: "Leaf Cup".into(),
            host: "host_player".into(),
            players: vec![RoomPlayer {
                username: "host_player".into(),
                ready: true,
            }],
            capacity: 4,
            laps: 3,
            public: true,
            started: false,
        };
        assert!(valid_room(&room));
        let invalid = RoomInfo {
            code: "../../rooms".into(),
            ..room
        };
        assert!(!valid_room(&invalid));
    }
}
