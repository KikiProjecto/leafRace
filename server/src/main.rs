use std::{
    collections::{HashMap, HashSet},
    env,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        ConnectInfo, Path as AxumPath, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderName, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use pbkdf2::pbkdf2_hmac;
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    sync::{RwLock, Semaphore, broadcast},
    time::timeout,
};
use zeroize::{Zeroize, Zeroizing};

const PASSWORD_ITERATIONS: u32 = 600_000;
const SALT_BYTES: usize = 16;
const TOKEN_BYTES: usize = 32;
const PASSWORD_MIN_BYTES: usize = 12;
const TOKEN_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_WS_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_WS_FRAME_BYTES: usize = 8 * 1024;
const WS_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const ROOM_CAPACITY: usize = 4;
const ROOM_LIFETIME: Duration = Duration::from_secs(30 * 60);
const ROOM_BROADCAST_CAPACITY: usize = 64;
const MAX_ROOMS: usize = 10_000;
const MAX_ACCOUNTS: usize = 100_000;
const MAX_SESSIONS: usize = 100_000;
const AUTH_KDF_CONCURRENCY: usize = 4;
const MAX_WEBSOCKET_CONNECTIONS: usize = 1024;
const MAX_LAPS: u8 = 5;
const COURSE_LENGTH_MAX: f64 = 100_000.0;
const MAX_CLIENT_POSITION: f64 = 12.0;
const MAX_CLIENT_SPEED: f64 = 120.0;
const MAX_CLIENT_VERTICAL: f64 = 8.0;

type SharedState = Arc<AppState>;

#[derive(Clone)]
struct AppState {
    accounts: Arc<RwLock<HashMap<String, Account>>>,
    sessions: Arc<RwLock<HashMap<String, Session>>>,
    rooms: Arc<RwLock<HashMap<String, Room>>>,
    rate_limits: Arc<RwLock<HashMap<(IpAddr, &'static str), RateBucket>>>,
    auth_slots: Arc<Semaphore>,
    websocket_slots: Arc<Semaphore>,
    trusted_proxy: Option<IpAddr>,
    data_path: PathBuf,
}

#[derive(Clone, Serialize, Deserialize)]
struct Account {
    username: String,
    salt_hex: String,
    password_hash_hex: String,
}

#[derive(Serialize, Deserialize)]
struct AccountFile {
    version: u32,
    accounts: Vec<Account>,
}

#[derive(Clone)]
struct Session {
    username: String,
    expires_at: u64,
}

#[derive(Clone)]
struct Room {
    code: String,
    host: String,
    name: String,
    public: bool,
    laps: u8,
    started: bool,
    expires_at: u64,
    players: HashSet<String>,
    ready: HashSet<String>,
    changes: broadcast::Sender<String>,
}

#[derive(Clone)]
struct RateBucket {
    start: Instant,
    count: u32,
}

impl RateBucket {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            count: 0,
        }
    }

    fn take(&mut self, limit: u32, window: Duration) -> bool {
        if self.start.elapsed() >= window {
            self.start = Instant::now();
            self.count = 0;
        }
        if self.count >= limit {
            return false;
        }
        self.count += 1;
        true
    }
}

#[derive(Debug)]
struct ApiError(StatusCode, &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: Zeroizing<String>,
}

#[derive(Deserialize)]
struct CreateRoomRequest {
    name: String,
    public: bool,
    laps: u8,
}

#[derive(Serialize)]
struct AuthResponse {
    token: String,
    username: String,
}

#[derive(Clone, Debug, Serialize)]
struct PlayerInfo {
    username: String,
    ready: bool,
}

#[derive(Clone, Debug, Serialize)]
struct RoomInfo {
    code: String,
    name: String,
    host: String,
    players: Vec<PlayerInfo>,
    capacity: u8,
    laps: u8,
    public: bool,
    started: bool,
}

impl Room {
    fn new(code: String, host: String, name: String, public: bool, laps: u8) -> Self {
        let (changes, _) = broadcast::channel(ROOM_BROADCAST_CAPACITY);
        let players = HashSet::from([host.clone()]);
        let ready = HashSet::from([host.clone()]);
        Self {
            code,
            host,
            name,
            public,
            laps,
            started: false,
            expires_at: unix_now() + ROOM_LIFETIME.as_secs(),
            players,
            ready,
            changes,
        }
    }

    fn info(&self) -> RoomInfo {
        let mut players = self.players.iter().collect::<Vec<_>>();
        players.sort();
        RoomInfo {
            code: self.code.clone(),
            name: self.name.clone(),
            host: self.host.clone(),
            players: players
                .into_iter()
                .map(|username| PlayerInfo {
                    username: username.clone(),
                    ready: self.ready.contains(username),
                })
                .collect(),
            capacity: ROOM_CAPACITY as u8,
            laps: self.laps,
            public: self.public,
            started: self.started,
        }
    }

    fn announce(&self) {
        if let Ok(text) = serde_json::to_string(&self.room_event()) {
            let _ = self.changes.send(text);
        }
    }

    fn room_event(&self) -> Value {
        let info = self.info();
        json!({
            "type": "room",
            "code": info.code,
            "name": info.name,
            "host": info.host,
            "players": info.players,
            "capacity": info.capacity,
            "laps": info.laps,
            "public": info.public,
            "started": info.started,
        })
    }

    fn publish(&self, value: Value) {
        if let Ok(text) = serde_json::to_string(&value) {
            let _ = self.changes.send(text);
        }
    }

    fn player_join(&mut self, username: String) {
        self.players.insert(username);
        self.announce();
    }

    fn player_leave(&mut self, username: &str) {
        if !self.players.remove(username) {
            return;
        }
        self.ready.remove(username);
        if self.host == username
            && let Some(next_host) = self.players.iter().min().cloned()
        {
            self.host = next_host;
        }
        self.announce();
    }
}

#[tokio::main]
async fn main() {
    let host = env::var("LEAF_RACE_BIND_HOST")
        .unwrap_or_else(|_| "127.0.0.1".into())
        .parse::<IpAddr>()
        .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    if !host.is_loopback() && env::var("LEAF_RACE_ALLOW_PUBLIC_BIND").as_deref() != Ok("true") {
        eprintln!(
            "Refusing public bind. Terminate TLS at a trusted reverse proxy before enabling public bind."
        );
        std::process::exit(2);
    }
    let port = env::var("LEAF_RACE_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(4000);
    let data_path = env::var_os("LEAF_RACE_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("server/data/accounts.json"));
    let trusted_proxy = match env::var("LEAF_RACE_TRUSTED_PROXY_IP") {
        Ok(value) => match value.parse::<IpAddr>() {
            Ok(ip) => Some(ip),
            Err(_) => {
                eprintln!(
                    "Ignoring invalid LEAF_RACE_TRUSTED_PROXY_IP; rate limits use the TCP peer IP."
                );
                None
            }
        },
        Err(_) => None,
    };

    let accounts = match load_accounts(&data_path).await {
        Ok(accounts) => accounts,
        Err(error) => {
            eprintln!("Could not read account store: {error}");
            std::process::exit(1);
        }
    };
    let state = Arc::new(AppState {
        accounts: Arc::new(RwLock::new(accounts)),
        sessions: Arc::new(RwLock::new(HashMap::new())),
        rooms: Arc::new(RwLock::new(HashMap::new())),
        rate_limits: Arc::new(RwLock::new(HashMap::new())),
        auth_slots: Arc::new(Semaphore::new(AUTH_KDF_CONCURRENCY)),
        websocket_slots: Arc::new(Semaphore::new(MAX_WEBSOCKET_CONNECTIONS)),
        trusted_proxy,
        data_path,
    });

    tokio::spawn(expire_state(Arc::clone(&state)));
    let app = Router::new()
        .route("/health", get(health))
        .route("/api/signup", post(signup))
        .route("/api/login", post(login))
        .route("/api/me", get(me))
        .route("/api/logout", post(logout))
        .route("/api/rooms", get(list_rooms).post(create_room))
        .route("/api/rooms/{code}/join", post(join_room))
        .route("/api/rooms/{code}/leave", post(leave_room))
        .route("/api/rooms/{code}/start", post(start_room))
        .route("/api/rooms/{code}/ws", get(room_websocket))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state);

    let address = SocketAddr::new(host, port);
    let listener = TcpListener::bind(address).await.unwrap_or_else(|error| {
        eprintln!("Could not bind server: {error}");
        std::process::exit(1);
    });
    eprintln!("Leaf Race server listening at {address}");
    if !host.is_loopback() {
        eprintln!("Public bind enabled. HTTPS/WSS TLS must be provided by the reverse proxy.");
    }
    if let Err(error) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    {
        eprintln!("Server stopped: {error}");
        std::process::exit(1);
    }
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn health() -> Json<Value> {
    Json(json!({"ok": true, "service": "leaf-race-room", "version": 1}))
}

async fn signup(
    State(state): State<SharedState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<AuthResponse>)> {
    check_body(&body)?;
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "signup",
        5,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let credentials: Credentials = decode_json(&body)?;
    let username = normalize_username(&credentials.username)?;
    validate_password(credentials.password.as_str())?;
    let salt = random_bytes::<SALT_BYTES>()?;
    let password = credentials.password;
    let salt_for_hash = salt;
    let derived = derive_password_limited(&state, password, salt_for_hash.to_vec()).await?;
    let account = Account {
        username: username.clone(),
        salt_hex: hex::encode(salt),
        password_hash_hex: hex::encode(&derived[..]),
    };

    let mut accounts = state.accounts.write().await;
    if accounts.contains_key(&username) {
        return Err(ApiError(StatusCode::CONFLICT, "username unavailable"));
    }
    if accounts.len() >= MAX_ACCOUNTS {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "account capacity reached",
        ));
    }
    accounts.insert(username.clone(), account);
    if let Err(error) = store_accounts(&state.data_path, &accounts).await {
        accounts.remove(&username);
        eprintln!("Account store write failed: {error}");
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "account store unavailable",
        ));
    }
    drop(accounts);
    let token = create_session(&state, &username).await?;
    Ok((StatusCode::CREATED, Json(AuthResponse { token, username })))
}

async fn login(
    State(state): State<SharedState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<AuthResponse>> {
    check_body(&body)?;
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "login",
        10,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let credentials: Credentials = decode_json(&body)?;
    let username = normalize_username(&credentials.username)?;
    if credentials.password.is_empty() || credentials.password.len() > 128 {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid username or password",
        ));
    }
    let account = state.accounts.read().await.get(&username).cloned();
    let Some(account) = account else {
        let password = credentials.password;
        let _ =
            derive_password_limited(&state, password, b"leaf-race-unmatched-user".to_vec()).await;
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid username or password",
        ));
    };
    let salt = hex::decode(&account.salt_hex).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "account store unavailable",
        )
    })?;
    let stored = hex::decode(&account.password_hash_hex).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "account store unavailable",
        )
    })?;
    let password = credentials.password;
    let candidate = derive_password_limited(&state, password, salt).await?;
    if stored.len() != candidate.len() || !bool::from(stored.ct_eq(&candidate[..])) {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid username or password",
        ));
    }
    let token = create_session(&state, &account.username).await?;
    Ok(Json(AuthResponse {
        token,
        username: account.username,
    }))
}

async fn me(
    State(state): State<SharedState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "me",
        60,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let session = authenticated_session(&state, &headers).await?;
    Ok(Json(json!({"username": session.username})))
}

async fn logout(
    State(state): State<SharedState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    check_body(&body)?;
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "logout",
        20,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let session = authenticated_session(&state, &headers).await?;
    state
        .sessions
        .write()
        .await
        .retain(|_, stored| stored.username != session.username);
    state.rooms.write().await.retain(|_, room| {
        if room.players.contains(&session.username) {
            room.player_leave(&session.username);
        }
        !room.players.is_empty()
    });
    Ok(Json(json!({"ok": true})))
}

async fn list_rooms(
    State(state): State<SharedState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<RoomInfo>>> {
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "list_rooms",
        30,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    authenticated_session(&state, &headers).await?;
    let rooms = state.rooms.read().await;
    let mut list = rooms
        .values()
        .filter(|room| {
            room.public
                && !room.started
                && room.expires_at > unix_now()
                && room.players.len() < ROOM_CAPACITY
        })
        .map(Room::info)
        .collect::<Vec<_>>();
    list.sort_by(|left, right| left.code.cmp(&right.code));
    list.truncate(256);
    Ok(Json(list))
}

async fn create_room(
    State(state): State<SharedState>,
    headers: HeaderMap,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<RoomInfo>)> {
    check_body(&body)?;
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "create_room",
        8,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let session = authenticated_session(&state, &headers).await?;
    let request: CreateRoomRequest = decode_json(&body)?;
    let name = request.name.trim();
    if name.is_empty() || name.len() > 40 || ![1, 3, 5].contains(&request.laps) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid room settings"));
    }
    if !name.chars().any(|character| !character.is_control()) || name.chars().any(char::is_control)
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid room name"));
    }
    let mut rooms = state.rooms.write().await;
    rooms.retain(|_, room| room.expires_at > unix_now());
    if rooms.len() >= MAX_ROOMS {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "room capacity reached",
        ));
    }
    if rooms
        .values()
        .any(|room| room.players.contains(&session.username))
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "leave your current room first",
        ));
    }
    let code = loop {
        let code = random_code()?;
        if !rooms.contains_key(&code) {
            break code;
        }
    };
    let room = Room::new(
        code,
        session.username.clone(),
        name.to_owned(),
        request.public,
        request.laps,
    );
    let info = room.info();
    rooms.insert(room.code.clone(), room);
    Ok((StatusCode::CREATED, Json(info)))
}

async fn join_room(
    State(state): State<SharedState>,
    AxumPath(code): AxumPath<String>,
    headers: HeaderMap,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> ApiResult<Json<RoomInfo>> {
    check_body(&body)?;
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "join_room",
        30,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let session = authenticated_session(&state, &headers).await?;
    let normalized = normalize_code(&code)?;
    let mut rooms = state.rooms.write().await;
    if rooms
        .get(&normalized)
        .is_some_and(|room| room.expires_at <= unix_now())
    {
        rooms.remove(&normalized);
        return Err(ApiError(StatusCode::CONFLICT, "room expired"));
    }
    rooms.retain(|_, room| room.expires_at > unix_now());
    if rooms.values().any(|candidate| {
        candidate.code != normalized && candidate.players.contains(&session.username)
    }) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "leave your current room first",
        ));
    }
    let room = rooms
        .get_mut(&normalized)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "room not found"))?;
    if room.started || room.expires_at <= unix_now() {
        return Err(ApiError(StatusCode::CONFLICT, "room unavailable"));
    }
    if room.players.len() >= ROOM_CAPACITY && !room.players.contains(&session.username) {
        return Err(ApiError(StatusCode::CONFLICT, "room full"));
    }
    room.player_join(session.username);
    Ok(Json(room.info()))
}

async fn leave_room(
    State(state): State<SharedState>,
    AxumPath(code): AxumPath<String>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    check_body(&body)?;
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "leave_room",
        30,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let session = authenticated_session(&state, &headers).await?;
    let normalized = normalize_code(&code)?;
    let mut rooms = state.rooms.write().await;
    if let Some(room) = rooms.get_mut(&normalized) {
        room.player_leave(&session.username);
        if room.players.is_empty() {
            rooms.remove(&normalized);
        }
    }
    Ok(Json(json!({"ok": true})))
}

async fn start_room(
    State(state): State<SharedState>,
    AxumPath(code): AxumPath<String>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    check_body(&body)?;
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "start_room",
        8,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let session = authenticated_session(&state, &headers).await?;
    let normalized = normalize_code(&code)?;
    let mut rooms = state.rooms.write().await;
    let room = rooms
        .get_mut(&normalized)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "room not found"))?;
    if room.expires_at <= unix_now() {
        return Err(ApiError(StatusCode::CONFLICT, "room expired"));
    }
    if room.host != session.username {
        return Err(ApiError(StatusCode::FORBIDDEN, "host only"));
    }
    if room.players.len() < 2 {
        return Err(ApiError(StatusCode::CONFLICT, "need at least two players"));
    }
    room.started = true;
    room.announce();
    Ok(Json(json!({"ok": true})))
}

async fn room_websocket(
    State(state): State<SharedState>,
    AxumPath(code): AxumPath<String>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    if !allow_request_rate(
        &state,
        address.ip(),
        &headers,
        "websocket",
        12,
        Duration::from_secs(60),
    )
    .await
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "try again later"));
    }
    let code = normalize_code(&code)?;
    if !state
        .rooms
        .read()
        .await
        .get(&code)
        .is_some_and(|room| room.expires_at > unix_now())
    {
        return Err(ApiError(StatusCode::NOT_FOUND, "room not found"));
    }
    let connection_permit = Arc::clone(&state.websocket_slots)
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "room connections are full"))?;
    Ok(ws
        .max_message_size(MAX_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .on_upgrade(move |socket| room_socket(state, code, socket, connection_permit)))
}

async fn room_socket(
    state: SharedState,
    code: String,
    mut socket: WebSocket,
    _connection_permit: tokio::sync::OwnedSemaphorePermit,
) {
    let first = timeout(WS_AUTH_TIMEOUT, socket.recv()).await;
    let Some(Ok(Message::Text(received))) = first.ok().flatten() else {
        let _ = socket.send(Message::Close(None)).await;
        return;
    };
    if !websocket_text_is_bounded(received.as_str()) {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    let mut auth_text = Zeroizing::new(received.to_string());
    drop(received);
    let Ok(mut value) = serde_json::from_str::<Value>(auth_text.as_str()) else {
        let _ = socket.send(Message::Close(None)).await;
        return;
    };
    if value.get("type").and_then(Value::as_str) != Some("authenticate") {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }
    let Some(Value::String(token)) = value.get_mut("token") else {
        let _ = socket.send(Message::Close(None)).await;
        return;
    };
    let token = Zeroizing::new(std::mem::take(token));
    auth_text.zeroize();
    let Ok(username) = authenticated_username(&state, token.as_str()).await else {
        send_error_and_close(&mut socket, "unauthorized", "authentication failed").await;
        return;
    };
    let subscribed = {
        let mut rooms = state.rooms.write().await;
        rooms.get_mut(&code).and_then(|room| {
            if !room.players.contains(&username) {
                return None;
            }
            let receiver = room.changes.subscribe();
            room.announce();
            Some(receiver)
        })
    };
    let Some(mut receiver) = subscribed else {
        let _ = socket.send(Message::Close(None)).await;
        return;
    };
    let hello = {
        let rooms = state.rooms.read().await;
        let Some(room) = rooms.get(&code) else {
            let _ = socket.send(Message::Close(None)).await;
            return;
        };
        room.room_event().to_string()
    };
    if !send_frame_if_authorized(
        &state,
        &code,
        &username,
        token.as_str(),
        &mut socket,
        Message::Text(hello.into()),
    )
    .await
    {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    let mut message_rate = RateBucket::new();
    let mut input_rate = RateBucket::new();
    let mut snapshot_rate = RateBucket::new();
    let mut ping_rate = RateBucket::new();
    let mut sequence_state = HashMap::new();
    let mut auth_check = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(1),
        Duration::from_secs(1),
    );
    loop {
        tokio::select! {
            _ = auth_check.tick() => {
                if !websocket_is_authorized(&state, &code, &username, token.as_str()).await {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) if websocket_text_is_bounded(text.as_str()) => {
                        if !websocket_is_authorized(&state, &code, &username, token.as_str()).await {
                            let _ = socket.send(Message::Close(None)).await;
                            break;
                        }
                        if !message_rate.take(60, Duration::from_secs(1)) {
                            send_authorized_error_and_close(&state, &code, &username, token.as_str(), &mut socket, "rate_limited", "message rate exceeded").await;
                            break;
                        }
                        let kind = serde_json::from_str::<Value>(text.as_str())
                            .ok()
                            .and_then(|value| value.get("type").and_then(Value::as_str).map(str::to_owned));
                        let within_frame_rate = match kind.as_deref() {
                            Some("input") => input_rate.take(20, Duration::from_secs(1)),
                            Some("snapshot") => snapshot_rate.take(20, Duration::from_secs(1)),
                            _ => true,
                        };
                        if !within_frame_rate {
                            send_authorized_error_and_close(&state, &code, &username, token.as_str(), &mut socket, "rate_limited", "frame rate exceeded").await;
                            break;
                        }
                        if !handle_room_message(&state, &code, &username, token.as_str(), text.as_str(), &mut sequence_state).await {
                            send_authorized_error_and_close(&state, &code, &username, token.as_str(), &mut socket, "invalid_message", "message rejected").await;
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if !websocket_is_authorized(&state, &code, &username, token.as_str()).await {
                            let _ = socket.send(Message::Close(None)).await;
                            break;
                        }
                        if !ping_rate.take(20, Duration::from_secs(1)) {
                            send_authorized_error_and_close(&state, &code, &username, token.as_str(), &mut socket, "rate_limited", "ping rate exceeded").await;
                            break;
                        }
                        if !send_frame_if_authorized(&state, &code, &username, token.as_str(), &mut socket, Message::Pong(payload)).await { break; }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {
                        send_authorized_error_and_close(&state, &code, &username, token.as_str(), &mut socket, "invalid_message", "message rejected").await;
                        break;
                    }
                }
            }
            update = receiver.recv() => {
                match update {
                    Ok(text) => {
                        if !send_frame_if_authorized(&state, &code, &username, token.as_str(), &mut socket, Message::Text(text.into())).await { break; }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        send_authorized_error_and_close(&state, &code, &username, token.as_str(), &mut socket, "resync_required", "rejoin this room").await;
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }

    let mut rooms = state.rooms.write().await;
    if let Some(room) = rooms.get_mut(&code) {
        room.player_leave(&username);
        if room.players.is_empty() {
            rooms.remove(&code);
        }
    }
}

async fn handle_room_message(
    state: &SharedState,
    code: &str,
    username: &str,
    token: &str,
    text: &str,
    sequence_state: &mut HashMap<&'static str, u64>,
) -> bool {
    let sessions = state.sessions.read().await;
    if !session_matches_token(&sessions, token, username) {
        return false;
    }
    let mut rooms = state.rooms.write().await;
    let Some(room) = rooms.get_mut(code) else {
        return false;
    };
    if room.expires_at <= unix_now() || !room.players.contains(username) {
        return false;
    }
    handle_room_message_sync(room, username, text, sequence_state)
}

async fn websocket_is_authorized(
    state: &SharedState,
    code: &str,
    username: &str,
    token: &str,
) -> bool {
    if authenticated_username(state, token).await.as_deref() != Ok(username) {
        return false;
    }
    state
        .rooms
        .read()
        .await
        .get(code)
        .is_some_and(|room| room.expires_at > unix_now() && room.players.contains(username))
}

async fn send_frame_if_authorized(
    state: &SharedState,
    code: &str,
    username: &str,
    token: &str,
    socket: &mut WebSocket,
    message: Message,
) -> bool {
    let sessions = state.sessions.read().await;
    if !session_matches_token(&sessions, token, username) {
        drop(sessions);
        let _ = socket.send(Message::Close(None)).await;
        return false;
    }
    let rooms = state.rooms.read().await;
    let Some(room) = rooms.get(code) else {
        drop(rooms);
        drop(sessions);
        let _ = socket.send(Message::Close(None)).await;
        return false;
    };
    if room.expires_at <= unix_now() || !room.players.contains(username) {
        drop(rooms);
        drop(sessions);
        let _ = socket.send(Message::Close(None)).await;
        return false;
    }
    // Keep both read guards until the bounded send completes. Logout and leave
    // cannot commit revocation/removal before this event has been sent.
    matches!(
        timeout(Duration::from_secs(2), socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn send_authorized_error_and_close(
    state: &SharedState,
    code: &str,
    username: &str,
    token: &str,
    socket: &mut WebSocket,
    error_code: &str,
    message: &str,
) {
    let text = json!({"type":"error", "code":error_code, "message":message}).to_string();
    if send_frame_if_authorized(
        state,
        code,
        username,
        token,
        socket,
        Message::Text(text.into()),
    )
    .await
    {
        let _ = timeout(Duration::from_secs(2), socket.send(Message::Close(None))).await;
    }
}

fn handle_room_message_sync(
    room: &mut Room,
    username: &str,
    text: &str,
    sequence_state: &mut HashMap<&'static str, u64>,
) -> bool {
    let Ok(mut value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return false;
    };
    match kind {
        "input" => {
            if !room.started
                || !validate_input(&value)
                || !accept_sequence(sequence_state, "input", &value)
            {
                return false;
            }
            if let Some(object) = value.as_object_mut() {
                object.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "type"
                            | "seq"
                            | "steer"
                            | "lift"
                            | "throttle"
                            | "boost"
                            | "guard"
                            | "fire"
                            | "weapon"
                            | "from"
                    )
                });
            }
            value["from"] = json!(username);
            room.publish(value);
        }
        "snapshot" => {
            if username != room.host
                || !room.started
                || !validate_snapshot(&value, &room.players)
                || !accept_sequence(sequence_state, "snapshot", &value)
            {
                return false;
            }
            if let Some(object) = value.as_object_mut() {
                object.retain(|key, _| matches!(key.as_str(), "type" | "seq" | "riders" | "from"));
            }
            if let Some(riders) = value.get_mut("riders").and_then(Value::as_array_mut) {
                for rider in riders {
                    if let Some(object) = rider.as_object_mut() {
                        object.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "username" | "distance" | "lateral" | "vertical" | "speed" | "lap"
                            )
                        });
                    }
                }
            }
            value["from"] = json!(username);
            room.publish(value);
        }
        "chat" => {
            let Some(message) = value.get("text").and_then(Value::as_str) else {
                return false;
            };
            if message.is_empty() || message.len() > 256 || message.chars().any(char::is_control) {
                return false;
            }
            if let Some(object) = value.as_object_mut() {
                object.retain(|key, _| matches!(key.as_str(), "type" | "text" | "from"));
            }
            value["from"] = json!(username);
            room.publish(value);
        }
        "ready" => {
            let Some(ready) = value.get("ready").and_then(Value::as_bool) else {
                return false;
            };
            if ready {
                room.ready.insert(username.to_owned());
            } else {
                room.ready.remove(username);
            }
            room.announce();
        }
        _ => return false,
    }
    true
}

async fn expire_state(state: SharedState) {
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    loop {
        interval.tick().await;
        let now = unix_now();
        state
            .sessions
            .write()
            .await
            .retain(|_, session| session.expires_at > now);
        let mut rooms = state.rooms.write().await;
        rooms.retain(|_, room| room.expires_at > now);
        state
            .rate_limits
            .write()
            .await
            .retain(|_, bucket| bucket.start.elapsed() < Duration::from_secs(600));
    }
}

async fn allow_rate(
    state: &SharedState,
    ip: IpAddr,
    operation: &'static str,
    limit: u32,
    window: Duration,
) -> bool {
    let mut limits = state.rate_limits.write().await;
    if limits.len() >= 50_000 && !limits.contains_key(&(ip, operation)) {
        return false;
    }
    limits
        .entry((ip, operation))
        .or_insert_with(RateBucket::new)
        .take(limit, window)
}

async fn allow_request_rate(
    state: &SharedState,
    peer_ip: IpAddr,
    headers: &HeaderMap,
    operation: &'static str,
    limit: u32,
    window: Duration,
) -> bool {
    let rate_ip = rate_limit_ip(state.trusted_proxy, peer_ip, headers);
    allow_rate(state, rate_ip, operation, limit, window).await
}

fn rate_limit_ip(trusted_proxy: Option<IpAddr>, peer_ip: IpAddr, headers: &HeaderMap) -> IpAddr {
    // Only trust a single X-Forwarded-For value when the TCP peer is the configured proxy.
    // The proxy must overwrite/sanitize the header; arbitrary peers and proxy chains are ignored.
    if trusted_proxy != Some(peer_ip) {
        return peer_ip;
    }
    let forwarded_header = HeaderName::from_static("x-forwarded-for");
    let mut forwarded_values = headers.get_all(&forwarded_header).iter();
    let Some(forwarded_value) = forwarded_values.next() else {
        return peer_ip;
    };
    if forwarded_values.next().is_some() {
        return peer_ip;
    }
    forwarded_value
        .to_str()
        .ok()
        .and_then(parse_single_forwarded_ip)
        .unwrap_or(peer_ip)
}

fn parse_single_forwarded_ip(value: &str) -> Option<IpAddr> {
    if value.contains(',') {
        return None;
    }
    value.parse::<IpAddr>().ok()
}

async fn authenticated_session(state: &SharedState, headers: &HeaderMap) -> ApiResult<Session> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(ApiError(
            StatusCode::UNAUTHORIZED,
            "authentication required",
        ))?;
    authenticated_username(state, token)
        .await
        .map(|username| Session {
            username,
            expires_at: unix_now() + TOKEN_LIFETIME.as_secs(),
        })
        .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "authentication required"))
}

async fn authenticated_username(state: &SharedState, token: &str) -> Result<String, ()> {
    if token.is_empty() || token.len() > 128 {
        return Err(());
    }
    let sessions = state.sessions.read().await;
    let session = sessions.get(&token_hash(token)).ok_or(())?;
    if session.expires_at <= unix_now() {
        return Err(());
    }
    Ok(session.username.clone())
}

fn session_matches_token(sessions: &HashMap<String, Session>, token: &str, username: &str) -> bool {
    if token.is_empty() || token.len() > 128 {
        return false;
    }
    sessions
        .get(&token_hash(token))
        .is_some_and(|session| session.username == username && session.expires_at > unix_now())
}

async fn create_session(state: &SharedState, username: &str) -> ApiResult<String> {
    let token = URL_SAFE_NO_PAD.encode(random_bytes::<TOKEN_BYTES>()?);
    let mut sessions = state.sessions.write().await;
    let now = unix_now();
    sessions.retain(|_, session| session.expires_at > now);
    if sessions.len() >= MAX_SESSIONS {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "session capacity reached",
        ));
    }
    sessions.insert(
        token_hash(&token),
        Session {
            username: username.to_owned(),
            expires_at: unix_now() + TOKEN_LIFETIME.as_secs(),
        },
    );
    Ok(token)
}

fn derive_password(password: &[u8], salt: &[u8], iterations: u32) -> Zeroizing<[u8; 32]> {
    let mut output = Zeroizing::new([0_u8; 32]);
    pbkdf2_hmac::<Sha256>(password, salt, iterations, &mut *output);
    output
}

async fn derive_password_limited(
    state: &SharedState,
    password: Zeroizing<String>,
    salt: Vec<u8>,
) -> ApiResult<Zeroizing<[u8; 32]>> {
    let permit = Arc::clone(&state.auth_slots)
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "authentication busy"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        derive_password(password.as_bytes(), &salt, PASSWORD_ITERATIONS)
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "request failed"))
}

fn random_bytes<const N: usize>() -> ApiResult<[u8; N]> {
    let mut bytes = [0_u8; N];
    OsRng.try_fill_bytes(&mut bytes).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "random source unavailable",
        )
    })?;
    Ok(bytes)
}

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn normalize_username(username: &str) -> ApiResult<String> {
    let username = username.trim();
    if !(3..=24).contains(&username.len())
        || !username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "username must be 3-24 ASCII letters, digits, '_' or '-'",
        ));
    }
    Ok(username.to_ascii_lowercase())
}

fn normalize_code(code: &str) -> ApiResult<String> {
    let code = code.trim().to_ascii_uppercase();
    if code.len() != 8 || !code.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid invite code"));
    }
    Ok(code)
}

fn validate_password(password: &str) -> ApiResult<()> {
    if !(PASSWORD_MIN_BYTES..=128).contains(&password.len()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "password must be 12-128 bytes",
        ));
    }
    Ok(())
}

fn check_body(body: &Bytes) -> ApiResult<()> {
    if body.len() > MAX_BODY_BYTES {
        Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "request too large"))
    } else {
        Ok(())
    }
}

fn websocket_text_is_bounded(text: &str) -> bool {
    text.len() <= MAX_WS_MESSAGE_BYTES
}

fn decode_json<T: for<'de> Deserialize<'de>>(body: &[u8]) -> ApiResult<T> {
    serde_json::from_slice(body).map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid JSON"))
}

fn random_code() -> ApiResult<String> {
    const ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let bytes = random_bytes::<8>()?;
    debug_assert_eq!(ALPHABET.len(), 32);
    Ok(bytes
        .into_iter()
        .map(|byte| ALPHABET[usize::from(byte & 31)] as char)
        .collect())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn finite_between(value: &Value, minimum: f64, maximum: f64) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number.is_finite() && (minimum..=maximum).contains(&number))
}

fn validate_input(message: &Value) -> bool {
    message.get("seq").and_then(Value::as_u64).is_some()
        && ["steer", "lift", "throttle"]
            .iter()
            .all(|key| finite_between(&message[*key], -1.0, 1.0))
        && ["boost", "guard", "fire"]
            .iter()
            .all(|key| message[*key].is_boolean())
        && message
            .get("weapon")
            .and_then(Value::as_u64)
            .is_some_and(|weapon| weapon <= 2)
}

fn validate_snapshot(message: &Value, room_players: &HashSet<String>) -> bool {
    if message.get("seq").and_then(Value::as_u64).is_none() {
        return false;
    }
    let Some(riders) = message.get("riders").and_then(Value::as_array) else {
        return false;
    };
    if riders.is_empty() || riders.len() > ROOM_CAPACITY {
        return false;
    }
    let mut seen = HashSet::new();
    riders.iter().all(|rider| {
        let Some(username) = rider.get("username").and_then(Value::as_str) else {
            return false;
        };
        if !room_players.contains(username) || !seen.insert(username) {
            return false;
        }
        finite_between(&rider["distance"], 0.0, COURSE_LENGTH_MAX)
            && finite_between(&rider["lateral"], -MAX_CLIENT_POSITION, MAX_CLIENT_POSITION)
            && finite_between(&rider["vertical"], 0.0, MAX_CLIENT_VERTICAL)
            && finite_between(&rider["speed"], 0.0, MAX_CLIENT_SPEED)
            && rider
                .get("lap")
                .and_then(Value::as_u64)
                .is_some_and(|lap| lap <= u64::from(MAX_LAPS))
    })
}

fn accept_sequence(
    sequences: &mut HashMap<&'static str, u64>,
    channel: &'static str,
    message: &Value,
) -> bool {
    let Some(sequence) = message.get("seq").and_then(Value::as_u64) else {
        return false;
    };
    let previous = sequences.get(channel).copied();
    if previous.is_some_and(|last| sequence <= last || sequence > last.saturating_add(1000))
        || previous.is_none() && sequence > 1000
    {
        return false;
    }
    sequences.insert(channel, sequence);
    true
}

async fn store_accounts(path: &Path, accounts: &HashMap<String, Account>) -> std::io::Result<()> {
    let mut all = accounts.values().cloned().collect::<Vec<_>>();
    all.sort_by(|left, right| left.username.cmp(&right.username));
    let data = serde_json::to_vec(&AccountFile {
        version: 1,
        accounts: all,
    })
    .map_err(std::io::Error::other)?;
    let destination = path.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        if let Some(parent) = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let nonce = hex::encode(
            random_bytes::<8>().map_err(|_| std::io::Error::other("random source unavailable"))?,
        );
        let mut temp_name = destination.as_os_str().to_os_string();
        temp_name.push(format!(".tmp-{nonce}"));
        let temp = PathBuf::from(temp_name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| {
            let mut file = options.open(&temp)?;
            file.write_all(&data)?;
            file.sync_all()?;
            std::fs::rename(&temp, &destination)?;
            if let Some(parent) = destination
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                #[cfg(unix)]
                std::fs::File::open(parent)?.sync_all()?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    })
    .await
    .map_err(std::io::Error::other)?
}

async fn load_accounts(path: &Path) -> std::io::Result<HashMap<String, Account>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(std::io::Error::other("account store exceeds limit"));
            }
            let file: AccountFile =
                serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
            if file.version != 1 {
                return Err(std::io::Error::other("unsupported account store version"));
            }
            if file.accounts.len() > MAX_ACCOUNTS {
                return Err(std::io::Error::other("account store exceeds account limit"));
            }
            let mut accounts = HashMap::with_capacity(file.accounts.len());
            for account in file.accounts {
                if normalize_username(&account.username).ok().as_deref()
                    != Some(account.username.as_str())
                    || hex::decode(&account.salt_hex).map_or(true, |salt| salt.len() != SALT_BYTES)
                    || hex::decode(&account.password_hash_hex).map_or(true, |hash| hash.len() != 32)
                    || accounts.insert(account.username.clone(), account).is_some()
                {
                    return Err(std::io::Error::other("invalid account record"));
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut permissions = tokio::fs::metadata(path).await?.permissions();
                permissions.set_mode(0o600);
                tokio::fs::set_permissions(path, permissions).await?;
            }
            Ok(accounts)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(error) => Err(error),
    }
}

async fn send_error_and_close(socket: &mut WebSocket, code: &str, message: &str) {
    let text = json!({"type":"error", "code":code, "message":message}).to_string();
    let _ = socket.send(Message::Text(text.into())).await;
    let _ = socket.send(Message::Close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_uses_random_salt_and_constant_time_comparable_hashes() {
        let password = b"correct horse battery staple";
        let first_salt = random_bytes::<SALT_BYTES>().unwrap();
        let second_salt = random_bytes::<SALT_BYTES>().unwrap();
        let first_hash = derive_password(password, &first_salt, 10);
        let second_hash = derive_password(password, &second_salt, 10);
        assert_ne!(first_hash, second_hash);
        assert!(bool::from(
            first_hash[..].ct_eq(&derive_password(password, &first_salt, 10)[..])
        ));
        assert!(!bool::from(
            first_hash[..].ct_eq(&derive_password(b"incorrect", &first_salt, 10)[..])
        ));
    }

    #[test]
    fn invite_code_and_lifetime_are_bounded() {
        let mut room = Room::new("ABCDEFGH".into(), "owner".into(), "race".into(), false, 3);
        let code = random_code().unwrap();
        assert_eq!(code.len(), 8);
        assert!(
            code.bytes()
                .all(|byte| b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(&byte))
        );
        assert!(room.expires_at > unix_now());
        assert!(room.expires_at <= unix_now() + ROOM_LIFETIME.as_secs());
        room.expires_at = unix_now().saturating_sub(1);
        assert!(room.expires_at <= unix_now());
    }

    #[test]
    fn snapshot_validation_checks_membership_bounds_and_finiteness() {
        let members = HashSet::from(["host".to_string()]);
        let valid = json!({
            "seq": 1,
            "riders": [{
                "username": "host",
                "distance": 15.0,
                "lateral": 0.0,
                "vertical": 1.0,
                "speed": 40.0,
                "lap": 0
            }]
        });
        assert!(validate_snapshot(&valid, &members));
        let mut invalid = valid;
        invalid["riders"][0]["speed"] = json!(f64::NAN);
        assert!(!validate_snapshot(&invalid, &members));
    }

    #[test]
    fn hostile_message_sizes_sequences_and_rates_are_rejected() {
        assert!(websocket_text_is_bounded(&"x".repeat(MAX_WS_MESSAGE_BYTES)));
        assert!(!websocket_text_is_bounded(
            &"x".repeat(MAX_WS_MESSAGE_BYTES + 1)
        ));
        let oversized = Bytes::from(vec![b'x'; MAX_BODY_BYTES + 1]);
        assert_eq!(
            check_body(&oversized).unwrap_err().0,
            StatusCode::PAYLOAD_TOO_LARGE
        );

        let mut room = Room::new("ABCDEFGH".into(), "host".into(), "race".into(), false, 3);
        room.player_join("guest".into());
        room.started = true;
        let mut sequence_state = HashMap::new();
        let first = r#"{"type":"input","seq":1,"steer":0.2,"lift":0.0,"throttle":0.7,"boost":false,"guard":false,"fire":false,"weapon":0}"#;
        assert!(handle_room_message_sync(
            &mut room,
            "guest",
            first,
            &mut sequence_state
        ));
        assert!(!handle_room_message_sync(
            &mut room,
            "guest",
            first,
            &mut sequence_state
        ));
        let hostile = r#"{"type":"input","seq":2,"steer":1e999,"lift":0.0,"throttle":0.7,"boost":false,"guard":false,"fire":false,"weapon":0}"#;
        assert!(!handle_room_message_sync(
            &mut room,
            "guest",
            hostile,
            &mut sequence_state
        ));

        let mut rate = RateBucket::new();
        for _ in 0..20 {
            assert!(rate.take(20, Duration::from_secs(1)));
        }
        assert!(!rate.take(20, Duration::from_secs(1)));
        rate.start = Instant::now() - Duration::from_secs(2);
        assert!(rate.take(20, Duration::from_secs(1)));
    }

    #[tokio::test]
    async fn signup_and_login_issue_random_tokens_without_storing_them() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path().join("accounts.json"));
        let address = ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000)));
        let created = signup(
            State(state.clone()),
            address,
            HeaderMap::new(),
            Bytes::from_static(br#"{"username":"LeafRacer","password":"correct-horse-battery"}"#),
        )
        .await
        .unwrap();
        assert_eq!(created.0, StatusCode::CREATED);
        let (signup_token, signup_username) =
            (created.1.0.token.clone(), created.1.0.username.clone());
        assert_eq!(signup_username, "leafracer");
        let response = me(
            State(state.clone()),
            ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000))),
            bearer(&signup_token),
        )
        .await
        .unwrap();
        assert_eq!(response.0["username"], "leafracer");
        let account = state
            .accounts
            .read()
            .await
            .get("leafracer")
            .unwrap()
            .clone();
        assert_eq!(hex::decode(account.salt_hex).unwrap().len(), SALT_BYTES);
        assert_eq!(hex::decode(account.password_hash_hex).unwrap().len(), 32);
        let sessions = state.sessions.read().await;
        assert!(sessions.contains_key(&token_hash(&signup_token)));
        assert!(!sessions.contains_key(&signup_token));
        drop(sessions);
        let persisted = tokio::fs::read_to_string(dir.path().join("accounts.json"))
            .await
            .unwrap();
        assert!(!persisted.contains(&signup_token));
        let reloaded = load_accounts(&dir.path().join("accounts.json"))
            .await
            .unwrap();
        assert!(reloaded.contains_key("leafracer"));

        let logged_in = login(
            State(state.clone()),
            ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12001))),
            HeaderMap::new(),
            Bytes::from_static(br#"{"username":"LEAFRACER","password":"correct-horse-battery"}"#),
        )
        .await
        .unwrap();
        assert_eq!(logged_in.0.username, "leafracer");
        assert_ne!(logged_in.0.token, signup_token);
    }

    #[tokio::test]
    async fn signup_rate_limit_rejects_the_sixth_attempt_per_ip() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path().join("accounts.json"));
        let address = ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345)));
        for _ in 0..5 {
            let result = signup(
                State(state.clone()),
                address,
                HeaderMap::new(),
                Bytes::from_static(b"{}"),
            )
            .await;
            assert_eq!(api_error(result).0, StatusCode::BAD_REQUEST);
        }
        let result = signup(
            State(state),
            address,
            HeaderMap::new(),
            Bytes::from_static(b"{}"),
        )
        .await;
        assert_eq!(api_error(result).0, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn logout_revokes_all_sessions_and_room_membership() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path().join("accounts.json"));
        let first_token = create_session(&state, "player").await.unwrap();
        let second_token = create_session(&state, "player").await.unwrap();
        let mut room = Room::new("ABCDEFGH".into(), "host".into(), "test".into(), false, 3);
        room.player_join("player".into());
        state.rooms.write().await.insert(room.code.clone(), room);
        assert!(websocket_is_authorized(&state, "ABCDEFGH", "player", &first_token).await);

        let result = logout(
            State(state.clone()),
            ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000))),
            bearer(&first_token),
            Bytes::from_static(b"{}"),
        )
        .await
        .unwrap();
        assert_eq!(result.0["ok"], true);
        assert!(authenticated_username(&state, &first_token).await.is_err());
        assert!(authenticated_username(&state, &second_token).await.is_err());
        assert!(!websocket_is_authorized(&state, "ABCDEFGH", "player", &first_token).await);
        assert!(
            !state.rooms.read().await["ABCDEFGH"]
                .players
                .contains("player")
        );
        assert_eq!(
            api_error(authenticated_session(&state, &bearer(&second_token)).await).0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn forwarded_ip_is_used_only_for_one_valid_header_from_trusted_peer() {
        let proxy = "127.0.0.1".parse::<IpAddr>().unwrap();
        let other_peer = "127.0.0.2".parse::<IpAddr>().unwrap();
        let forwarded = "198.51.100.24".parse::<IpAddr>().unwrap();
        let header_name = HeaderName::from_static("x-forwarded-for");
        let mut headers = HeaderMap::new();
        headers.insert(&header_name, "198.51.100.24".parse().unwrap());
        assert_eq!(rate_limit_ip(Some(proxy), proxy, &headers), forwarded);
        assert_eq!(rate_limit_ip(Some(proxy), other_peer, &headers), other_peer);
        assert_eq!(rate_limit_ip(None, proxy, &headers), proxy);

        headers.insert(
            &header_name,
            "198.51.100.24, 198.51.100.25".parse().unwrap(),
        );
        assert_eq!(rate_limit_ip(Some(proxy), proxy, &headers), proxy);
        headers.insert(&header_name, "not-an-ip".parse().unwrap());
        assert_eq!(rate_limit_ip(Some(proxy), proxy, &headers), proxy);
        headers.insert(&header_name, " 198.51.100.24".parse().unwrap());
        assert_eq!(rate_limit_ip(Some(proxy), proxy, &headers), proxy);
        headers.insert(&header_name, "198.51.100.24".parse().unwrap());
        headers.append(&header_name, "198.51.100.25".parse().unwrap());
        assert_eq!(rate_limit_ip(Some(proxy), proxy, &headers), proxy);
    }

    #[tokio::test]
    async fn room_invites_enforce_capacity_ownership_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path().join("accounts.json"));
        let addr = ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000)));
        let host_token = create_session(&state, "host").await.unwrap();
        let host_headers = bearer(&host_token);
        let response = create_room(
            State(state.clone()),
            host_headers,
            addr,
            Bytes::from_static(br#"{"name":"Forest Dash","public":false,"laps":3}"#),
        )
        .await
        .unwrap();
        let code = response.1.0.code.clone();
        assert_eq!(response.1.0.capacity, ROOM_CAPACITY as u8);
        assert_eq!(response.1.0.host, "host");

        let guest_tokens =
            ["guest1", "guest2", "guest3", "guest4"].map(|username| username.to_owned());
        let mut guest_header_values = Vec::new();
        for username in guest_tokens {
            let token = create_session(&state, &username).await.unwrap();
            let headers = bearer(&token);
            let joined = join_room(
                State(state.clone()),
                AxumPath(code.clone()),
                headers.clone(),
                ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000))),
                Bytes::new(),
            )
            .await;
            guest_header_values.push((username, token, headers));
            if guest_header_values.len() == 3 {
                assert_eq!(joined.unwrap().0.players.len(), ROOM_CAPACITY);
            } else if guest_header_values.len() == 4 {
                assert_eq!(joined.unwrap_err().0, StatusCode::CONFLICT);
            } else {
                assert!(joined.is_ok());
            }
        }
        let (guest_name, guest_token, guest_headers) = &guest_header_values[0];
        assert_eq!(guest_name, "guest1");
        assert!(websocket_is_authorized(&state, &code, guest_name, guest_token).await);
        assert_eq!(
            start_room(
                State(state.clone()),
                AxumPath(code.clone()),
                ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000))),
                guest_headers.clone(),
                Bytes::new(),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        let left = leave_room(
            State(state.clone()),
            AxumPath(code.clone()),
            ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000))),
            guest_headers.clone(),
            Bytes::new(),
        )
        .await
        .unwrap();
        assert_eq!(left.0["ok"], true);
        assert!(!websocket_is_authorized(&state, &code, guest_name, guest_token).await);
        let started = start_room(
            State(state.clone()),
            AxumPath(code.clone()),
            ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000))),
            bearer(&host_token),
            Bytes::new(),
        )
        .await
        .unwrap();
        assert_eq!(started.0["ok"], true);
        let snapshot = r#"{"type":"snapshot","seq":1,"riders":[{"username":"host","distance":1,"lateral":0,"vertical":0,"speed":40,"lap":0}]}"#;
        let mut guest_sequences = HashMap::new();
        let mut host_sequences = HashMap::new();
        let (guest2_name, guest2_token, _) = &guest_header_values[1];
        assert!(
            !handle_room_message(
                &state,
                &code,
                guest2_name,
                guest2_token,
                snapshot,
                &mut guest_sequences
            )
            .await
        );
        assert!(
            handle_room_message(
                &state,
                &code,
                "host",
                &host_token,
                snapshot,
                &mut host_sequences
            )
            .await
        );

        let last_token = create_session(&state, "latecomer").await.unwrap();
        let expired_code = "EXPIRE01";
        let mut expired_room = Room::new(
            expired_code.to_owned(),
            "owner".to_owned(),
            "Expired room".to_owned(),
            false,
            3,
        );
        expired_room.expires_at = unix_now().saturating_sub(1);
        state
            .rooms
            .write()
            .await
            .insert(expired_code.to_owned(), expired_room);
        assert_eq!(
            join_room(
                State(state),
                AxumPath(expired_code.to_owned()),
                bearer(&last_token),
                ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12000))),
                Bytes::new(),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );
    }

    fn test_state(data_path: PathBuf) -> SharedState {
        Arc::new(AppState {
            accounts: Arc::new(RwLock::new(HashMap::new())),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            rooms: Arc::new(RwLock::new(HashMap::new())),
            rate_limits: Arc::new(RwLock::new(HashMap::new())),
            auth_slots: Arc::new(Semaphore::new(AUTH_KDF_CONCURRENCY)),
            websocket_slots: Arc::new(Semaphore::new(MAX_WEBSOCKET_CONNECTIONS)),
            trusted_proxy: None,
            data_path,
        })
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        headers
    }

    fn api_error<T>(result: ApiResult<T>) -> ApiError {
        match result {
            Err(error) => error,
            Ok(_) => panic!("expected API error"),
        }
    }
}
