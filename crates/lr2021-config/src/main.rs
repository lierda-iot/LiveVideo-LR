mod model;
mod store;
mod web;

use anyhow::{bail, Result};
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    extract::{DefaultBodyLimit, Path as AxumPath, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use clap::{Parser, Subcommand};
use model::SystemConfig;
use rand::{rngs::OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use store::{
    agent_request, atomic_write_json, read_env, read_json_value, restart_service, service_active,
    wait_for_state, AgentSettings, PortalSettings, TransactionRequest, TransactionStore,
};
use subtle::ConstantTimeEq;

#[derive(Parser)]
#[command(
    version,
    about = "LR2021 captive portal and two-node configuration service"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Portal {
        #[arg(long, default_value = "0.0.0.0:80")]
        listen: SocketAddr,
        #[arg(long, default_value = "/etc/lr2021/config-portal.json")]
        settings: PathBuf,
    },
    Agent {
        #[arg(long, default_value = "0.0.0.0:8081")]
        listen: SocketAddr,
        #[arg(long, default_value = "/etc/lr2021/config-agent.json")]
        settings: PathBuf,
    },
    HashPassword,
}

#[derive(Clone)]
struct PortalState {
    settings: Arc<PortalSettings>,
    settings_path: PathBuf,
    admin_hash: Arc<Mutex<String>>,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    local_store: TransactionStore,
}

struct Session {
    csrf: String,
    last_seen: Instant,
}

#[derive(Clone)]
struct AgentState {
    settings: Arc<AgentSettings>,
    store: TransactionStore,
}

#[derive(Debug)]
struct AppError {
    status: StatusCode,
    message: String,
}

impl AppError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }
    fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: "authentication required".into(),
        }
    }
    fn internal(error: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: error.to_string(),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.message}))).into_response()
    }
}

type ApiResult<T> = std::result::Result<T, AppError>;

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Portal { listen, settings } => run_portal(listen, settings).await,
        Command::Agent { listen, settings } => run_agent(listen, settings).await,
        Command::HashPassword => {
            use std::io::{self, Read};
            let mut password = String::new();
            io::stdin().read_to_string(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            if password.len() < 10 {
                bail!("management password must contain at least 10 characters");
            }
            let salt = SaltString::generate(&mut OsRng);
            let hash = Argon2::default()
                .hash_password(password.as_bytes(), &salt)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            println!("{hash}");
            Ok(())
        }
    }
}

async fn run_portal(listen: SocketAddr, path: PathBuf) -> Result<()> {
    let settings = Arc::new(PortalSettings::load(&path)?);
    let state = PortalState {
        local_store: TransactionStore::new(settings.rx_env.clone(), "rx"),
        settings_path: path,
        admin_hash: Arc::new(Mutex::new(settings.admin_hash.clone())),
        settings,
        sessions: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = Router::new()
        .route("/", get(index))
        .route("/api/v1/login", post(login))
        .route("/api/v1/logout", post(logout))
        .route("/api/v1/password", post(change_password))
        .route("/api/v1/status", get(portal_status))
        .route("/api/v1/config", get(get_config).put(apply_config))
        .route("/api/v1/services/:role/restart", post(portal_restart))
        .route("/generate_204", get(captive))
        .route("/gen_204", get(captive))
        .route("/hotspot-detect.html", get(captive))
        .route("/library/test/success.html", get(captive))
        .route("/connecttest.txt", get(captive))
        .route("/ncsi.txt", get(captive))
        .route("/redirect", get(captive))
        .fallback(index)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(listen).await?;
    eprintln!("LR2021 configuration portal listening on http://{listen}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn run_agent(listen: SocketAddr, path: PathBuf) -> Result<()> {
    let settings = Arc::new(AgentSettings::load(&path)?);
    let state = AgentState {
        store: TransactionStore::new(settings.tx_env.clone(), "tx"),
        settings,
    };
    let app = Router::new()
        .route("/agent/v1/status", post(agent_status))
        .route("/agent/v1/env", post(agent_env))
        .route("/agent/v1/stage", post(agent_stage))
        .route("/agent/v1/commit", post(agent_commit))
        .route("/agent/v1/rollback", post(agent_rollback))
        .route("/agent/v1/finalize", post(agent_finalize))
        .route("/agent/v1/restart", post(agent_restart))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(listen).await?;
    eprintln!("LR2021 TX configuration agent listening on {listen}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn index() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        web::INDEX_HTML,
    )
}

async fn captive() -> Redirect {
    Redirect::temporary("http://192.168.4.1/")
}

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
}

async fn login(
    State(state): State<PortalState>,
    Json(request): Json<LoginRequest>,
) -> ApiResult<Response> {
    if request.username != "admin" {
        return Err(AppError::unauthorized());
    }
    let encoded_hash = state.admin_hash.lock().unwrap().clone();
    let hash = PasswordHash::new(&encoded_hash).map_err(AppError::internal)?;
    Argon2::default()
        .verify_password(request.password.as_bytes(), &hash)
        .map_err(|_| AppError::unauthorized())?;
    let session_id = random_token(32);
    let csrf = random_token(24);
    state.sessions.lock().unwrap().insert(
        session_id.clone(),
        Session {
            csrf: csrf.clone(),
            last_seen: Instant::now(),
        },
    );
    let mut response = Json(json!({"csrf": csrf})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "lr2021_session={session_id}; Path=/; HttpOnly; SameSite=Strict; Max-Age=900"
        ))
        .unwrap(),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct PasswordRequest {
    password: String,
}

async fn change_password(
    State(state): State<PortalState>,
    headers: HeaderMap,
    Json(request): Json<PasswordRequest>,
) -> ApiResult<Json<Value>> {
    authenticate(&state, &headers, true)?;
    if request.password.len() < 10 || request.password.len() > 128 {
        return Err(AppError::bad("password must contain 10-128 characters"));
    }
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(request.password.as_bytes(), &salt)
        .map_err(AppError::internal)?
        .to_string();
    let mut settings = (*state.settings).clone();
    settings.admin_hash = hash.clone();
    atomic_write_json(&state.settings_path, &settings).map_err(AppError::internal)?;
    *state.admin_hash.lock().unwrap() = hash;
    Ok(Json(json!({"ok": true})))
}

async fn logout(State(state): State<PortalState>, headers: HeaderMap) -> ApiResult<Response> {
    let session = authenticate(&state, &headers, true)?;
    state.sessions.lock().unwrap().remove(&session);
    let mut response = Json(json!({"ok": true})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("lr2021_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"),
    );
    Ok(response)
}

async fn get_config(
    State(state): State<PortalState>,
    headers: HeaderMap,
) -> ApiResult<Json<SystemConfig>> {
    authenticate(&state, &headers, false)?;
    let config = if state.settings.system_config.exists() {
        serde_json::from_slice(
            &std::fs::read(&state.settings.system_config).map_err(AppError::internal)?,
        )
        .map_err(AppError::internal)?
    } else {
        let remote = agent_request(
            &state.settings.agent_address,
            &state.settings.agent_token,
            "/agent/v1/env",
            &json!({}),
        )
        .map_err(AppError::internal)?;
        let tx = serde_json::from_value(remote.get("env").cloned().unwrap_or_default())
            .map_err(AppError::internal)?;
        SystemConfig::from_env(&tx, &read_env(&state.settings.rx_env))
    };
    Ok(Json(config))
}

async fn portal_status(
    State(state): State<PortalState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    authenticate(&state, &headers, false)?;
    let remote = agent_request(
        &state.settings.agent_address,
        &state.settings.agent_token,
        "/agent/v1/status",
        &json!({}),
    );
    Ok(Json(json!({
        "rx": {"active": service_active("lr2021-video-rx.service"), "runtime": read_json_value(&state.settings.rx_status)},
        "tx": remote.unwrap_or_else(|error| json!({"active": false, "error": error.to_string()})),
    })))
}

async fn apply_config(
    State(state): State<PortalState>,
    headers: HeaderMap,
    Json(config): Json<SystemConfig>,
) -> ApiResult<Json<Value>> {
    authenticate(&state, &headers, true)?;
    config
        .validate()
        .map_err(|error| AppError::bad(error.to_string()))?;
    let id = random_token(18).replace('_', "-");
    let local_request = TransactionRequest {
        id: id.clone(),
        env: config.rx_env(),
    };
    let remote_request = TransactionRequest {
        id: id.clone(),
        env: config.tx_env(),
    };
    let result = (|| -> Result<()> {
        agent_request(
            &state.settings.agent_address,
            &state.settings.agent_token,
            "/agent/v1/stage",
            &remote_request,
        )?;
        state.local_store.stage(&local_request)?;
        agent_request(
            &state.settings.agent_address,
            &state.settings.agent_token,
            "/agent/v1/commit",
            &json!({"id": id}),
        )?;
        state.local_store.commit(&id)?;
        restart_service("lr2021-video-rx.service")?;
        wait_for_state(
            &state.settings.rx_status,
            &["armed", "streaming"],
            Duration::from_secs(10),
        )?;
        agent_request(
            &state.settings.agent_address,
            &state.settings.agent_token,
            "/agent/v1/restart",
            &json!({}),
        )?;
        atomic_write_json(&state.settings.system_config, &config)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = state.local_store.rollback(&id);
        let _ = agent_request(
            &state.settings.agent_address,
            &state.settings.agent_token,
            "/agent/v1/rollback",
            &json!({"id": id}),
        );
        let _ = restart_service("lr2021-video-rx.service");
        let _ = agent_request(
            &state.settings.agent_address,
            &state.settings.agent_token,
            "/agent/v1/restart",
            &json!({}),
        );
        return Err(AppError::internal(format!(
            "configuration was rolled back: {error:#}"
        )));
    }
    let _ = state.local_store.finalize(&id);
    let _ = agent_request(
        &state.settings.agent_address,
        &state.settings.agent_token,
        "/agent/v1/finalize",
        &json!({"id": id}),
    );
    Ok(Json(
        json!({"ok": true, "message": "RX and TX configuration applied"}),
    ))
}

async fn portal_restart(
    State(state): State<PortalState>,
    headers: HeaderMap,
    AxumPath(role): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    authenticate(&state, &headers, true)?;
    match role.as_str() {
        "rx" => {
            restart_service("lr2021-video-rx.service").map_err(AppError::internal)?;
            wait_for_state(
                &state.settings.rx_status,
                &["armed", "streaming"],
                Duration::from_secs(10),
            )
            .map_err(AppError::internal)?;
        }
        "tx" => {
            agent_request(
                &state.settings.agent_address,
                &state.settings.agent_token,
                "/agent/v1/restart",
                &json!({}),
            )
            .map_err(AppError::internal)?;
        }
        _ => return Err(AppError::bad("role must be tx or rx")),
    }
    Ok(Json(json!({"ok": true})))
}

async fn agent_status(
    State(state): State<AgentState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    authenticate_agent(&state, &headers)?;
    Ok(Json(
        json!({"active": service_active("lr2021-video-tx.service"), "runtime": read_json_value(&state.settings.tx_status)}),
    ))
}

async fn agent_env(State(state): State<AgentState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    authenticate_agent(&state, &headers)?;
    Ok(Json(json!({"env": read_env(&state.settings.tx_env)})))
}

async fn agent_stage(
    State(state): State<AgentState>,
    headers: HeaderMap,
    Json(request): Json<TransactionRequest>,
) -> ApiResult<Json<Value>> {
    authenticate_agent(&state, &headers)?;
    state
        .store
        .stage(&request)
        .map_err(|error| AppError::bad(error.to_string()))?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct IdRequest {
    id: String,
}

async fn agent_commit(
    State(state): State<AgentState>,
    headers: HeaderMap,
    Json(request): Json<IdRequest>,
) -> ApiResult<Json<Value>> {
    authenticate_agent(&state, &headers)?;
    state
        .store
        .commit(&request.id)
        .map_err(AppError::internal)?;
    Ok(Json(json!({"ok": true})))
}

async fn agent_rollback(
    State(state): State<AgentState>,
    headers: HeaderMap,
    Json(request): Json<IdRequest>,
) -> ApiResult<Json<Value>> {
    authenticate_agent(&state, &headers)?;
    state
        .store
        .rollback(&request.id)
        .map_err(AppError::internal)?;
    Ok(Json(json!({"ok": true})))
}

async fn agent_finalize(
    State(state): State<AgentState>,
    headers: HeaderMap,
    Json(request): Json<IdRequest>,
) -> ApiResult<Json<Value>> {
    authenticate_agent(&state, &headers)?;
    state
        .store
        .finalize(&request.id)
        .map_err(AppError::internal)?;
    Ok(Json(json!({"ok": true})))
}

async fn agent_restart(
    State(state): State<AgentState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    authenticate_agent(&state, &headers)?;
    restart_service("lr2021-video-tx.service").map_err(AppError::internal)?;
    wait_for_state(
        &state.settings.tx_status,
        &["streaming"],
        Duration::from_secs(10),
    )
    .map_err(AppError::internal)?;
    Ok(Json(json!({"ok": true})))
}

fn authenticate(state: &PortalState, headers: &HeaderMap, require_csrf: bool) -> ApiResult<String> {
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let session_id = cookie
        .split(';')
        .find_map(|part| part.trim().strip_prefix("lr2021_session="))
        .ok_or_else(AppError::unauthorized)?
        .to_string();
    let mut sessions = state.sessions.lock().unwrap();
    sessions.retain(|_, session| session.last_seen.elapsed() < Duration::from_secs(900));
    let session = sessions
        .get_mut(&session_id)
        .ok_or_else(AppError::unauthorized)?;
    if require_csrf {
        let supplied = headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if supplied
            .as_bytes()
            .ct_eq(session.csrf.as_bytes())
            .unwrap_u8()
            != 1
        {
            return Err(AppError::unauthorized());
        }
    }
    session.last_seen = Instant::now();
    Ok(session_id)
}

fn authenticate_agent(state: &AgentState, headers: &HeaderMap) -> ApiResult<()> {
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    if supplied
        .as_bytes()
        .ct_eq(state.settings.token.as_bytes())
        .unwrap_u8()
        != 1
    {
        return Err(AppError::unauthorized());
    }
    Ok(())
}

fn random_token(length: usize) -> String {
    let mut bytes = vec![0_u8; length];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_tokens_are_url_safe_and_unique() {
        let first = random_token(24);
        let second = random_token(24);
        assert_ne!(first, second);
        assert!(first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')));
    }

    #[test]
    fn password_hash_round_trip() {
        let salt = SaltString::generate(&mut OsRng);
        let encoded = Argon2::default()
            .hash_password(b"correct horse battery", &salt)
            .unwrap()
            .to_string();
        let parsed = PasswordHash::new(&encoded).unwrap();
        assert!(Argon2::default()
            .verify_password(b"correct horse battery", &parsed)
            .is_ok());
        assert!(Argon2::default()
            .verify_password(b"wrong", &parsed)
            .is_err());
    }
}
