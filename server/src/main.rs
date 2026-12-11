//! NEXUS signaling backend (Rust / Axum).
//!
//! A drop-in replacement for the previous Node.js server: same HTTP endpoints,
//! same WebSocket protocol, same PostgreSQL schema, same JWT/bcrypt wire format,
//! so the existing web client and Tauri desktop app work unchanged.

mod validation;

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Query, State,
    },
    http::{header, HeaderMap, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::Engine;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::Sha1;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use validation::{clean_text, is_valid_room, is_valid_username, sanitize_input, validate_password};

const VERSION: &str = "0.4.0";
const MAX_BODY_BYTES: usize = 16_384;
const MAX_ROOM_MEMBERS: usize = 8;
const CHAT_MIN_INTERVAL_MS: u128 = 450;

/// JWT payload. Matches the Node.js `jwt.sign({ sub, username }, ...)` output:
/// HS256, issuer `nexus`, 30-day expiry.
#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    username: String,
    iss: String,
    exp: usize,
    iat: usize,
}

#[derive(Debug, Clone)]
struct AuthUser {
    id: String,
    username: String,
}

#[derive(Clone)]
struct Config {
    port: u16,
    jwt_secret: String,
    node_env: String,
    allowed_origins: Vec<String>,
    stun_urls: Vec<String>,
    turn_urls: Vec<String>,
    turn_secret: Option<String>,
    turn_username: Option<String>,
    turn_password: Option<String>,
    auth_rate_limit: u32,
    auth_window: Duration,
    ws_rate_limit: u32,
    ws_rate_window: Duration,
}

struct RateEntry {
    started: Instant,
    count: u32,
}

/// A connected member of a room.
struct Peer {
    username: String,
    tx: mpsc::UnboundedSender<Message>,
    mic: bool,
    sharing: bool,
}

struct AppState {
    pool: PgPool,
    cfg: Config,
    rooms: Mutex<HashMap<String, HashMap<Uuid, Peer>>>,
    auth_attempts: Mutex<HashMap<String, RateEntry>>,
    ws_rate: Mutex<HashMap<Uuid, RateEntry>>,
    shutdown: broadcast::Sender<()>,
}

type Shared = Arc<AppState>;

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    let log_level = std::env::var("LOG_LEVEL").unwrap_or_else(|_| "info".to_string());
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_new(format!("nexus_server={log_level},sqlx=warn"))
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cfg = load_config();
    let database_url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL is required (PostgreSQL connection string)");

    let pool = PgPoolOptions::new()
        .max_connections(std::env::var("DB_POOL_SIZE").ok().and_then(|v| v.parse().ok()).unwrap_or(5))
        .acquire_timeout(Duration::from_secs(10))
        .connect(&database_url)
        .await
        .expect("failed to connect to PostgreSQL");

    init_schema(&pool).await.expect("failed to initialise database schema");
    info!("Database initialized successfully");

    let (shutdown_tx, _) = broadcast::channel::<()>(1);

    let state: Shared = Arc::new(AppState {
        pool,
        cfg: cfg.clone(),
        rooms: Mutex::new(HashMap::new()),
        auth_attempts: Mutex::new(HashMap::new()),
        ws_rate: Mutex::new(HashMap::new()),
        shutdown: shutdown_tx.clone(),
    });

    spawn_rate_limit_cleanup(state.clone());

    let mut app = Router::new()
        .route("/health", get(health))
        .route("/api/ice", get(ice))
        .route("/api/register", post(register))
        .route("/api/login", post(login))
        .route("/api/me", get(me))
        .route("/ws", get(ws_handler));

    // Optionally serve the bundled web client so the whole app lives on one
    // origin (no CORS, one URL to open). Set NEXUS_STATIC_DIR to the web/ folder.
    if let Ok(dir) = std::env::var("NEXUS_STATIC_DIR") {
        if std::path::Path::new(&dir).is_dir() {
            info!("Serving static web client from {dir}");
            app = app.fallback_service(
                tower_http::services::ServeDir::new(&dir).append_index_html_on_directories(true),
            );
        } else {
            warn!("NEXUS_STATIC_DIR={dir} is not a directory, skipping static serving");
        }
    }

    let app = app
        .layer(middleware::from_fn_with_state(state.clone(), cors_and_security))
        .with_state(state.clone());

    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind listening socket");

    info!(
        "NEXUS server listening on port {} ({})",
        cfg.port, cfg.node_env
    );
    info!("WebSocket server ready at /ws");
    info!("Health check available at /health");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(shutdown_tx))
    .await
    .expect("server error");

    info!("Shutdown complete");
}

fn load_config() -> Config {
    fn env_u32(key: &str, default: u32) -> u32 {
        std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    fn env_list(key: &str, default: &str) -> Vec<String> {
        std::env::var(key)
            .unwrap_or_else(|_| default.to_string())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    let jwt_secret = std::env::var("JWT_SECRET").unwrap_or_default();
    if jwt_secret.chars().count() < 32 {
        panic!("JWT_SECRET must be set to a random value of at least 32 characters");
    }

    Config {
        port: env_u32("PORT", 8787) as u16,
        jwt_secret,
        node_env: std::env::var("NODE_ENV").unwrap_or_else(|_| "development".to_string()),
        allowed_origins: env_list("ALLOWED_ORIGINS", ""),
        stun_urls: env_list(
            "STUN_URLS",
            "stun:stun.l.google.com:19302,stun:stun1.l.google.com:19302,stun:stun.cloudflare.com:3478",
        ),
        turn_urls: env_list("TURN_URLS", ""),
        turn_secret: std::env::var("TURN_SECRET").ok().filter(|s| !s.is_empty()),
        turn_username: std::env::var("TURN_USERNAME").ok().filter(|s| !s.is_empty()),
        turn_password: std::env::var("TURN_PASSWORD").ok().filter(|s| !s.is_empty()),
        auth_rate_limit: env_u32("AUTH_RATE_LIMIT", 12),
        auth_window: Duration::from_millis(env_u32("AUTH_WINDOW_MS", 900_000) as u64),
        ws_rate_limit: env_u32("WS_MESSAGE_RATE_LIMIT", 100),
        ws_rate_window: Duration::from_millis(env_u32("WS_RATE_WINDOW_MS", 10_000) as u64),
    }
}

async fn init_schema(pool: &PgPool) -> Result<(), sqlx::Error> {
    let statements = [
        r#"CREATE TABLE IF NOT EXISTS users (
            id UUID PRIMARY KEY,
            username VARCHAR(24) NOT NULL,
            username_key VARCHAR(24) UNIQUE NOT NULL,
            email VARCHAR(254),
            password_hash TEXT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
            last_seen TIMESTAMPTZ
        )"#,
        r#"CREATE TABLE IF NOT EXISTS messages (
            id BIGSERIAL PRIMARY KEY,
            room_name VARCHAR(48) NOT NULL,
            user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            username VARCHAR(24) NOT NULL,
            body VARCHAR(1000) NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )"#,
        "CREATE INDEX IF NOT EXISTS messages_room_id_idx ON messages(room_name, id DESC)",
        "CREATE INDEX IF NOT EXISTS users_email_idx ON users(email) WHERE email IS NOT NULL",
    ];

    for stmt in statements {
        sqlx::query(stmt).execute(pool).await?;
    }
    Ok(())
}

fn spawn_rate_limit_cleanup(state: Shared) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5 * 60));
        loop {
            tick.tick().await;
            let now = Instant::now();
            if let Ok(mut map) = state.auth_attempts.lock() {
                map.retain(|_, e| now.duration_since(e.started) <= state.cfg.auth_window);
            }
            if let Ok(mut map) = state.ws_rate.lock() {
                map.retain(|_, e| now.duration_since(e.started) <= state.cfg.ws_rate_window);
            }
        }
    });
}

async fn shutdown_signal(shutdown_tx: broadcast::Sender<()>) {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }

    info!("Shutdown signal received, starting graceful shutdown...");
    let _ = shutdown_tx.send(());
    // Give connections a moment to flush the "server restarting" notice.
    tokio::time::sleep(Duration::from_millis(500)).await;
}

// ---------------------------------------------------------------------------
// Middleware: CORS + security headers (mirrors the Node.js behaviour).
// ---------------------------------------------------------------------------

async fn cors_and_security(
    State(state): State<Shared>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let is_options = req.method() == Method::OPTIONS;

    let mut res = if is_options {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };

    let headers = res.headers_mut();
    let allowed = &state.cfg.allowed_origins;
    if allowed.is_empty() || allowed.iter().any(|o| o == &origin) {
        let value = if origin.is_empty() { "*".to_string() } else { origin };
        if let Ok(v) = value.parse() {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
    }
    headers.insert(header::VARY, "Origin".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    headers.insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "content-type,authorization".parse().unwrap(),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET,POST,OPTIONS".parse().unwrap(),
    );
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());

    res
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

async fn health() -> Response {
    Json(json!({
        "ok": true,
        "service": "nexus-signaling",
        "version": VERSION,
        "timestamp": Utc::now().to_rfc3339(),
    }))
    .into_response()
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let trimmed = raw.trim();
    let token = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .unwrap_or(trimmed);
    Some(token.trim().to_string())
}

fn sign_token(cfg: &Config, id: &str, username: &str) -> String {
    let now = Utc::now();
    let claims = Claims {
        sub: id.to_string(),
        username: username.to_string(),
        iss: "nexus".to_string(),
        iat: now.timestamp() as usize,
        exp: (now + ChronoDuration::days(30)).timestamp() as usize,
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(cfg.jwt_secret.as_bytes()),
    )
    .expect("failed to sign token")
}

fn verify_token(cfg: &Config, token: &str) -> Option<AuthUser> {
    let mut validation = Validation::default();
    validation.set_issuer(&["nexus"]);
    decode::<Claims>(
        token,
        &DecodingKey::from_secret(cfg.jwt_secret.as_bytes()),
        &validation,
    )
    .ok()
    .map(|data| AuthUser {
        id: data.claims.sub,
        username: data.claims.username,
    })
}

fn auth_response(cfg: &Config, id: &str, username: &str) -> Value {
    json!({
        "token": sign_token(cfg, id, username),
        "user": { "id": id, "username": username },
    })
}

fn allow_auth_attempt(state: &AppState, ip: &str) -> bool {
    let mut map = state.auth_attempts.lock().unwrap();
    let now = Instant::now();
    match map.get_mut(ip) {
        Some(entry) if now.duration_since(entry.started) <= state.cfg.auth_window => {
            if entry.count >= state.cfg.auth_rate_limit {
                false
            } else {
                entry.count += 1;
                true
            }
        }
        _ => {
            map.insert(ip.to_string(), RateEntry { started: now, count: 1 });
            true
        }
    }
}

fn allow_ws_message(state: &AppState, id: Uuid) -> bool {
    let mut map = state.ws_rate.lock().unwrap();
    let now = Instant::now();
    match map.get_mut(&id) {
        Some(entry) if now.duration_since(entry.started) <= state.cfg.ws_rate_window => {
            if entry.count >= state.cfg.ws_rate_limit {
                false
            } else {
                entry.count += 1;
                true
            }
        }
        _ => {
            map.insert(id, RateEntry { started: now, count: 1 });
            true
        }
    }
}

fn parse_body(body: &Bytes) -> Result<Value, Response> {
    if body.len() > MAX_BODY_BYTES {
        return Err(json_error(StatusCode::PAYLOAD_TOO_LARGE, "Слишком большой запрос"));
    }
    if body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(body)
        .map_err(|_| json_error(StatusCode::BAD_REQUEST, "Некорректный JSON"))
}

fn field_str(body: &Value, key: &str) -> String {
    match body.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

async fn register(
    State(state): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !allow_auth_attempt(&state, &addr.ip().to_string()) {
        warn!("Rate limit exceeded for registration: {}", addr.ip());
        return json_error(StatusCode::TOO_MANY_REQUESTS, "Слишком много попыток. Подожди 15 минут");
    }

    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let username = clean_text(&field_str(&body, "username"), 24);
    let email_raw = field_str(&body, "email");
    let email = if email_raw.is_empty() {
        None
    } else {
        Some(clean_text(&email_raw, 254).to_lowercase())
    };
    let password = field_str(&body, "password");

    if !is_valid_username(&username) {
        return json_error(StatusCode::BAD_REQUEST, "Никнейм: 3–24 символа, латиница, цифры и _");
    }
    if let Some(ref e) = email {
        if !validation::is_valid_email(e) {
            return json_error(StatusCode::BAD_REQUEST, "Некорректный email адрес");
        }
    }
    if !validate_password(&password) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Пароль должен содержать от 10 до 128 символов и не быть слишком простым",
        );
    }

    let hash = match bcrypt::hash(&password, 12) {
        Ok(h) => h,
        Err(e) => {
            error!("bcrypt error: {e}");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Не удалось создать аккаунт");
        }
    };
    let id = Uuid::new_v4();

    let result = sqlx::query(
        "INSERT INTO users(id,username,username_key,email,password_hash) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(id)
    .bind(&username)
    .bind(username.to_lowercase())
    .bind(&email)
    .bind(&hash)
    .execute(&state.pool)
    .await;

    match result {
        Ok(_) => {
            info!("New user registered: {username}");
            (
                StatusCode::CREATED,
                Json(auth_response(&state.cfg, &id.to_string(), &username)),
            )
                .into_response()
        }
        Err(e) => {
            if e.as_database_error().and_then(|d| d.code()).as_deref() == Some("23505") {
                return json_error(StatusCode::CONFLICT, "Такой никнейм уже занят");
            }
            error!("Registration error: {e}");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "Не удалось создать аккаунт")
        }
    }
}

async fn login(
    State(state): State<Shared>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !allow_auth_attempt(&state, &addr.ip().to_string()) {
        warn!("Rate limit exceeded for login: {}", addr.ip());
        return json_error(StatusCode::TOO_MANY_REQUESTS, "Слишком много попыток. Подожди 15 минут");
    }

    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let key = clean_text(&field_str(&body, "username"), 24).to_lowercase();
    let password = field_str(&body, "password");

    let row = sqlx::query("SELECT id,username,password_hash FROM users WHERE username_key=$1")
        .bind(&key)
        .fetch_optional(&state.pool)
        .await;

    let row = match row {
        Ok(r) => r,
        Err(e) => {
            error!("Login error: {e}");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Ошибка входа");
        }
    };

    let Some(row) = row else {
        warn!("Failed login attempt for: {key}");
        return json_error(StatusCode::UNAUTHORIZED, "Неверный никнейм или пароль");
    };

    let id: Uuid = row.get("id");
    let username: String = row.get("username");
    let password_hash: String = row.get("password_hash");

    let ok = bcrypt::verify(&password, &password_hash).unwrap_or(false);
    if !ok {
        warn!("Failed login attempt for: {key}");
        return json_error(StatusCode::UNAUTHORIZED, "Неверный никнейм или пароль");
    }

    let _ = sqlx::query("UPDATE users SET last_seen = NOW() WHERE id = $1")
        .bind(id)
        .execute(&state.pool)
        .await;

    info!("User logged in: {username}");
    Json(auth_response(&state.cfg, &id.to_string(), &username)).into_response()
}

async fn me(State(state): State<Shared>, headers: HeaderMap) -> Response {
    match bearer(&headers).and_then(|t| verify_token(&state.cfg, &t)) {
        Some(user) => Json(json!({ "user": { "id": user.id, "username": user.username } }))
            .into_response(),
        None => json_error(StatusCode::UNAUTHORIZED, "Требуется вход"),
    }
}

async fn ice(State(state): State<Shared>, headers: HeaderMap) -> Response {
    let Some(user) = bearer(&headers).and_then(|t| verify_token(&state.cfg, &t)) else {
        return json_error(StatusCode::UNAUTHORIZED, "Требуется вход");
    };

    let mut ice_servers: Vec<Value> = vec![json!({ "urls": state.cfg.stun_urls })];

    if !state.cfg.turn_urls.is_empty() {
        if let (Some(user), Some(pass)) = (&state.cfg.turn_username, &state.cfg.turn_password) {
            // Static-credential TURN (e.g. the free Open Relay servers).
            ice_servers.push(json!({
                "urls": state.cfg.turn_urls,
                "username": user,
                "credential": pass,
            }));
        } else if let Some(secret) = &state.cfg.turn_secret {
            // coturn REST API: time-limited HMAC credentials.
            let expiry = Utc::now().timestamp() + 6 * 60 * 60;
            let username = format!("{expiry}:nexus");
            let mut mac = Hmac::<Sha1>::new_from_slice(secret.as_bytes()).expect("hmac key");
            mac.update(username.as_bytes());
            let credential =
                base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
            ice_servers.push(json!({
                "urls": state.cfg.turn_urls,
                "username": username,
                "credential": credential,
            }));
        }
    }

    debug!("ICE config requested by user: {}", user.username);
    Json(json!({ "iceServers": ice_servers })).into_response()
}

// ---------------------------------------------------------------------------
// WebSocket signaling
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
}

async fn ws_handler(
    State(state): State<Shared>,
    Query(q): Query<WsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let allowed = &state.cfg.allowed_origins;
    if !origin.is_empty() && !allowed.is_empty() && !allowed.iter().any(|o| o == origin) {
        warn!("WebSocket upgrade rejected - invalid origin: {origin}");
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }

    let Some(user) = q
        .token
        .as_deref()
        .and_then(|t| verify_token(&state.cfg, t))
    else {
        warn!("WebSocket upgrade rejected - invalid token");
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };

    ws.on_upgrade(move |socket| handle_socket(state, socket, user))
}

fn ws_json(tx: &mpsc::UnboundedSender<Message>, payload: &Value) {
    let _ = tx.send(Message::Text(payload.to_string()));
}

fn broadcast(room: &HashMap<Uuid, Peer>, payload: &Value, except: Option<Uuid>) {
    let text = payload.to_string();
    for (id, peer) in room.iter() {
        if Some(*id) != except {
            let _ = peer.tx.send(Message::Text(text.clone()));
        }
    }
}

async fn handle_socket(state: Shared, socket: WebSocket, user: AuthUser) {
    let conn_id = Uuid::new_v4();
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    let mut shutdown_rx = state.shutdown.subscribe();

    debug!("WebSocket connected: {} {}", user.username, conn_id);

    let mut current_room: Option<String> = None;
    let mut last_chat = Instant::now() - Duration::from_secs(1);
    let mut alive = true;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await; // consume the immediate first tick

    loop {
        tokio::select! {
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        alive = true;
                        handle_text(&state, conn_id, &user, &tx, &mut current_room, &mut last_chat, text).await;
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Ping(_))) => {
                        alive = true;
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
            outgoing = rx.recv() => {
                match outgoing {
                    Some(msg) => {
                        if sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = heartbeat.tick() => {
                if !alive {
                    debug!("Terminating inactive WebSocket: {}", user.username);
                    break;
                }
                alive = false;
                if sink.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
            _ = shutdown_rx.recv() => {
                let _ = sink.send(Message::Text(json!({
                    "type": "system",
                    "text": "Сервер перезагружается. Переподключение через несколько секунд..."
                }).to_string())).await;
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
        }
    }

    debug!("WebSocket disconnected: {} {}", user.username, conn_id);
    leave_room(&state, conn_id, &user, &mut current_room);
    state.ws_rate.lock().unwrap().remove(&conn_id);
}

#[allow(clippy::too_many_arguments)]
async fn handle_text(
    state: &Shared,
    conn_id: Uuid,
    user: &AuthUser,
    tx: &mpsc::UnboundedSender<Message>,
    current_room: &mut Option<String>,
    last_chat: &mut Instant,
    text: String,
) {
    if !allow_ws_message(state, conn_id) {
        ws_json(tx, &json!({ "type": "error", "message": "Слишком много сообщений. Подожди немного" }));
        return;
    }

    let Ok(msg) = serde_json::from_str::<Value>(&text) else {
        warn!("Invalid WebSocket message from: {}", user.username);
        return;
    };
    let Some(kind) = msg.get("type").and_then(|v| v.as_str()) else {
        return;
    };

    match kind {
        "join" => {
            let room_name = clean_text(msg.get("room").and_then(|v| v.as_str()).unwrap_or(""), 48);
            if !is_valid_room(&room_name) {
                ws_json(tx, &json!({
                    "type": "error",
                    "message": "Название комнаты: 2–48 символов (латиница, цифры, _ и -)"
                }));
                return;
            }
            if current_room.is_some() {
                ws_json(tx, &json!({ "type": "error", "message": "Ты уже находишься в комнате" }));
                return;
            }

            // Snapshot existing peers, enforce the member cap and add self.
            let peers_snapshot = {
                let mut rooms = state.rooms.lock().unwrap();
                let room = rooms.entry(room_name.clone()).or_default();
                if room.len() >= MAX_ROOM_MEMBERS {
                    drop(rooms);
                    ws_json(tx, &json!({
                        "type": "error",
                        "message": "В комнате достигнут лимит 8 участников"
                    }));
                    return;
                }
                let snapshot: Vec<Value> = room
                    .iter()
                    .map(|(id, p)| json!({
                        "id": id.to_string(),
                        "name": p.username,
                        "mic": p.mic,
                        "sharing": p.sharing,
                    }))
                    .collect();
                room.insert(
                    conn_id,
                    Peer {
                        username: user.username.clone(),
                        tx: tx.clone(),
                        mic: false,
                        sharing: false,
                    },
                );
                snapshot
            };
            *current_room = Some(room_name.clone());

            let history = sqlx::query(
                "SELECT id,username,body,created_at FROM messages WHERE room_name=$1 ORDER BY id DESC LIMIT 100",
            )
            .bind(&room_name)
            .fetch_all(&state.pool)
            .await;

            let history_json: Vec<Value> = match history {
                Ok(rows) => rows
                    .into_iter()
                    .rev()
                    .map(|r| {
                        let id: i64 = r.get("id");
                        let name: String = r.get("username");
                        let body: String = r.get("body");
                        let at: DateTime<Utc> = r.get("created_at");
                        json!({ "id": id, "name": name, "text": body, "at": at.to_rfc3339() })
                    })
                    .collect(),
                Err(e) => {
                    error!("Database error loading history: {e}");
                    leave_room(state, conn_id, user, current_room);
                    ws_json(tx, &json!({ "type": "error", "message": "Внутренняя ошибка сервера" }));
                    return;
                }
            };

            ws_json(tx, &json!({
                "type": "joined",
                "id": conn_id.to_string(),
                "room": room_name,
                "peers": peers_snapshot,
                "history": history_json,
            }));

            if let Some(room) = state.rooms.lock().unwrap().get(&room_name) {
                broadcast(room, &json!({
                    "type": "peer-joined",
                    "id": conn_id.to_string(),
                    "name": user.username,
                    "mic": false,
                    "sharing": false,
                }), Some(conn_id));
                broadcast(room, &json!({
                    "type": "system",
                    "text": format!("{} подключился", user.username),
                }), None);
            }
            info!("User joined room: {} {}", user.username, room_name);
        }

        "signal" => {
            let Some(room_name) = current_room.clone() else { return; };
            let Some(to) = msg.get("to").and_then(|v| v.as_str()).and_then(|s| Uuid::parse_str(s).ok()) else {
                return;
            };
            let Some(data) = msg.get("data") else { return; };
            if !data.is_object() {
                return;
            }
            let rooms = state.rooms.lock().unwrap();
            if let Some(room) = rooms.get(&room_name) {
                if let Some(target) = room.get(&to) {
                    ws_json(&target.tx, &json!({
                        "type": "signal",
                        "from": conn_id.to_string(),
                        "data": data,
                    }));
                }
            }
        }

        "chat" => {
            let Some(room_name) = current_room.clone() else { return; };
            let now = Instant::now();
            if now.duration_since(*last_chat).as_millis() < CHAT_MIN_INTERVAL_MS {
                return;
            }
            *last_chat = now;

            let body = sanitize_input(msg.get("text").and_then(|v| v.as_str()).unwrap_or(""), 1000);
            if body.is_empty() {
                return;
            }

            let user_uuid = match Uuid::parse_str(&user.id) {
                Ok(u) => u,
                Err(_) => return,
            };

            let inserted = sqlx::query(
                "INSERT INTO messages(room_name,user_id,username,body) VALUES($1,$2,$3,$4) RETURNING id,created_at",
            )
            .bind(&room_name)
            .bind(user_uuid)
            .bind(&user.username)
            .bind(&body)
            .fetch_one(&state.pool)
            .await;

            match inserted {
                Ok(row) => {
                    let message_id: i64 = row.get("id");
                    let at: DateTime<Utc> = row.get("created_at");
                    let rooms = state.rooms.lock().unwrap();
                    if let Some(room) = rooms.get(&room_name) {
                        broadcast(room, &json!({
                            "type": "chat",
                            "id": user.id,
                            "name": user.username,
                            "text": body,
                            "at": at.to_rfc3339(),
                            "messageId": message_id,
                        }), None);
                    }
                }
                Err(e) => {
                    error!("Message persistence error: {e}");
                    ws_json(tx, &json!({ "type": "error", "message": "Не удалось сохранить сообщение" }));
                }
            }
        }

        "state" => {
            let Some(room_name) = current_room.clone() else { return; };
            let mic = msg.get("mic").and_then(|v| v.as_bool()).unwrap_or(false);
            let sharing = msg.get("sharing").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut rooms = state.rooms.lock().unwrap();
            if let Some(room) = rooms.get_mut(&room_name) {
                if let Some(peer) = room.get_mut(&conn_id) {
                    peer.mic = mic;
                    peer.sharing = sharing;
                }
                broadcast(room, &json!({
                    "type": "state",
                    "id": conn_id.to_string(),
                    "mic": mic,
                    "sharing": sharing,
                }), Some(conn_id));
            }
        }

        "leave" => {
            leave_room(state, conn_id, user, current_room);
        }

        _ => {}
    }
}

fn leave_room(state: &AppState, conn_id: Uuid, user: &AuthUser, current_room: &mut Option<String>) {
    let Some(room_name) = current_room.take() else { return; };
    let mut rooms = state.rooms.lock().unwrap();
    if let Some(room) = rooms.get_mut(&room_name) {
        room.remove(&conn_id);
        broadcast(room, &json!({ "type": "peer-left", "id": conn_id.to_string() }), None);
        broadcast(room, &json!({
            "type": "system",
            "text": format!("{} отключился", user.username),
        }), None);
        if room.is_empty() {
            rooms.remove(&room_name);
            debug!("Room deleted (empty): {room_name}");
        }
    }
}
