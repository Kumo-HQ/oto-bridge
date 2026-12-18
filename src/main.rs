mod audio;
mod emotions;
mod library;
mod metadata;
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
    #[serde(default)]
    archive: bool,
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
    // Oto also uses this route to verify a supplied key during setup.
    if headers.contains_key("authorization") {
        authorize(&headers, &state)?;
    }
    Ok(Json(json!({"bridge":1,"status":"ok"})))
}
async fn version() -> Json<Value> {
    Json(json!({"bridge":1,"version":env!("CARGO_PKG_VERSION")}))
}

async fn ready(State(state): State<Arc<Service>>) -> (StatusCode, Json<Value>) {
    let (music, backups) = tokio::task::spawn_blocking(move || {
        state
            .library
            .lock()
            .map(|lib| lib.readiness())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    let ok = music && backups;
    (
        if ok {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(json!({"status":if ok{"ready"}else{"unavailable"},"music":music,"backups":backups})),
    )
}

// Docker can run the probe without installing curl or exposing a credential.
fn probe(listen: &str) -> std::io::Result<bool> {
    use std::{
        io::{BufRead, BufReader, Write},
        net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
        time::Duration,
    };
    let mut addr: SocketAddr = listen
        .parse()
        .map_err(|_| std::io::ErrorKind::InvalidInput)?;
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() {
            Ipv4Addr::LOCALHOST.into()
        } else {
            Ipv6Addr::LOCALHOST.into()
        });
    }
    let timeout = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET /ready HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )?;
    let mut status = String::new();
    BufReader::new(stream).read_line(&mut status)?;
    Ok(status.split_whitespace().nth(1) == Some("200"))
}

#[derive(Deserialize)]
struct Fingerprint {
    size: u64,
    sha256: String,
}

async fn resolve(
    State(state): State<Arc<Service>>,
    headers: HeaderMap,
    Json(input): Json<Fingerprint>,
) -> Reply {
    authorize(&headers, &state)?;
    tokio::task::spawn_blocking(move || {
        let lib = state.library.lock().map_err(|_| library::IO)?;
        let path = lib.resolve(input.size, &input.sha256)?;
        Ok(Json(json!({"path":path})))
    })
    .await
    .map_err(|_| library::IO)?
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
async fn emotions(
    State(state): State<Arc<Service>>,
    headers: HeaderMap,
    Json(req): Json<emotions::Edit>,
) -> Reply {
    authorize(&headers, &state)?;
    if env::var("OTO_ENABLE_EMOTIONS").as_deref() != Ok("true") {
        return Err((StatusCode::FORBIDDEN, "Emotion editing disabled"));
    }
    tokio::task::spawn_blocking(move || {
        let lib = state.library.lock().map_err(|_| library::IO)?;
        lib.emotions(req).map(Json)
    })
    .await
    .map_err(|_| library::IO)?
}
async fn audio_edit(
    State(state): State<Arc<Service>>,
    headers: HeaderMap,
    Json(req): Json<audio::Edit>,
) -> Reply {
    authorize(&headers, &state)?;
    if env::var("OTO_ENABLE_AUDIO").as_deref() != Ok("true") {
        return Err((StatusCode::FORBIDDEN, "Audio editing disabled"));
    }
    tokio::task::spawn_blocking(move || {
        state
            .library
            .lock()
            .map_err(|_| library::IO)?
            .edit_audio(req)
            .map(Json)
    })
    .await
    .map_err(|_| library::IO)?
}
#[tokio::main]
async fn main() {
    let listen = env::var("LISTEN").unwrap_or("127.0.0.1:4534".into());
    if env::args().nth(1).as_deref() == Some("healthcheck") {
        if !probe(&listen).unwrap_or(false) {
            std::process::exit(1)
        }
        return;
    }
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
        .route("/ready", get(ready))
        .route("/version", get(version))
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    "cache-control",
                    axum::http::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
        .route("/v1/metadata", post(metadata::metadata))
        .route("/v1/audio", post(audio_edit))
        .route("/v1/emotions", post(emotions))
        .route("/v1/lyrics", post(lyrics))
        .route("/v1/resolve", post(resolve))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(Arc::new(Service {
            key,
            library: Mutex::new(library),
        }));
    let listener = tokio::net::TcpListener::bind(listen).await.unwrap();
    println!("Oto Bridge listening on {}", listener.local_addr().unwrap());
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod tests;
