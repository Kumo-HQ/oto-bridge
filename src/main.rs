mod library;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use library::{Failure, Library};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    env,
    sync::{Arc, Mutex},
};
use subtle::ConstantTimeEq;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    path: String,
    version: Option<String>,
    lyrics: Option<String>,
    restore: Option<String>,
}

struct Service {
    key: String,
    library: Mutex<Library>,
}
type Reply = Result<Json<Value>, (StatusCode, &'static str)>;

fn authorize(headers: &HeaderMap, service: &Service) -> Result<(), Failure> {
    let provided = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("");
    if bool::from(provided.as_bytes().ct_eq(service.key.as_bytes())) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "Invalid bridge key"))
    }
}
async fn health(State(state): State<Arc<Service>>, headers: HeaderMap) -> Reply {
    authorize(&headers, &state)?;
    Ok(Json(json!({"bridge":1})))
}
async fn lyrics(
    State(state): State<Arc<Service>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Reply {
    authorize(&headers, &state)?;
    tokio::task::spawn_blocking(move || {
        let lib = state.library.lock().map_err(|_| library::IO)?;
        lib.handle(req).map(Json)
    })
    .await
    .map_err(|_| library::IO)?
}
#[tokio::main]
async fn main() {
    let key = env::var("OTO_API_KEY").expect("Set OTO_API_KEY");
    assert!(
        key.len() >= 32 && key.bytes().all(|b| b.is_ascii_graphic()),
        "Use at least 32 printable ASCII characters without spaces"
    );
    let library = Library::new(
        env::var("MUSIC_ROOT").unwrap_or("/music".into()),
        env::var("BACKUP_ROOT").unwrap_or("/backups".into()),
    )
    .expect("Check music and backup directories");
    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/lyrics", post(lyrics))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(Arc::new(Service {
            key,
            library: Mutex::new(library),
        }));
    let listener =
        tokio::net::TcpListener::bind(env::var("LISTEN").unwrap_or("127.0.0.1:4534".into()))
            .await
            .unwrap();
    println!("Oto Bridge listening on {}", listener.local_addr().unwrap());
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod tests;
