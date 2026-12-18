use super::{
    authorize,
    library::{read, write, Failure, Library, IO},
    Reply, Service,
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{fs, sync::Arc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Metadata {
    language: String,
    feature: String,
    schema: u32,
    fingerprint: String,
    data: Option<Value>,
}

fn slug(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && s.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

pub(crate) fn handle(lib: &Library, req: Metadata) -> Result<Value, Failure> {
    if !slug(&req.language)
        || !slug(&req.feature)
        || req.schema == 0
        || req.fingerprint.len() != 64
        || !req
            .fingerprint
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid metadata key"));
    }
    let dir = lib.backups.join("metadata");
    let path = dir.join(format!(
        "{}.{}.v{}.{}.json",
        req.language, req.feature, req.schema, req.fingerprint
    ));
    let bytes = if let Some(ref data) = req.data {
        if !data.is_object() {
            return Err((StatusCode::BAD_REQUEST, "Expected a metadata object"));
        }
        let body = serde_json::to_vec(data).map_err(|_| IO)?;
        if body.len() > 512 * 1024 {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "Metadata exceeds 512 KiB"));
        }
        Some(body)
    } else {
        None
    };
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() && !m.is_symlink() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if bytes.is_none() {
                return Ok(json!({"data":null,"created":false}));
            }
            fs::create_dir(&dir).map_err(|_| IO)?;
        }
        _ => return Err(IO),
    }
    // A second computer always receives the existing record, never overwrites it.
    if let Some(old) = read(&path)? {
        let data: Value = serde_json::from_slice(&old).map_err(|_| IO)?;
        if !data.is_object() {
            return Err(IO);
        }
        return Ok(json!({"data":data,"created":false}));
    }
    if let Some(body) = bytes {
        write(&path, &body, false)?;
        return Ok(json!({"data":req.data,"created":true}));
    }
    Ok(json!({"data":null,"created":false}))
}

pub async fn metadata(
    State(state): State<Arc<Service>>,
    headers: HeaderMap,
    Json(req): Json<Metadata>,
) -> Reply {
    authorize(&headers, &state)?;
    tokio::task::spawn_blocking(move || {
        let lib = state.library.lock().map_err(|_| IO)?;
        handle(&lib, req).map(Json)
    })
    .await
    .map_err(|_| IO)?
}
