use super::*;
use tempfile::{tempdir, TempDir};
fn fixture() -> (TempDir, Library) {
    let dir = tempdir().unwrap();
    let music = dir.path().join("music");
    std::fs::create_dir(&music).unwrap();
    std::fs::write(music.join("夜.flac"), b"audio").unwrap();
    let lib = Library::new(
        music.to_str().unwrap().into(),
        dir.path().join("backup").to_str().unwrap().into(),
    )
    .unwrap();
    (dir, lib)
}
fn req(path: &str) -> Request {
    Request {
        path: path.into(),
        version: None,
        lyrics: None,
        restore: None,
        archive: false,
    }
}
fn save(version: &str, text: &str) -> Request {
    Request {
        version: Some(version.into()),
        lyrics: Some(text.into()),
        ..req("夜.flac")
    }
}
#[test]
fn rejects_wrong_key() {
    let (_dir, lib) = fixture();
    let service = Service {
        key: "private".into(),
        library: Mutex::new(lib),
    };
    let mut headers = HeaderMap::new();
    assert!(authorize(&headers, &service).is_err());
    headers.insert("authorization", "Bearer wrong".parse().unwrap());
    assert!(authorize(&headers, &service).is_err());
    headers.insert("authorization", "Bearer private".parse().unwrap());
    assert!(authorize(&headers, &service).is_ok());
}
#[test]
fn validates_paths_and_lrc() {
    let (dir, lib) = fixture();
    for p in [
        "../夜.flac",
        "/夜.flac",
        "C:/夜.flac",
        "sub\\夜.flac",
        "night.mp3",
        "夜.lrc",
        "./夜.flac",
    ] {
        assert!(lib.handle(req(p)).is_err());
    }
    for body in ["", "plain", "[00:60.00]bad", "[00:09.00]a\n[00:01.01]b"] {
        assert!(lib.handle(save("missing", body)).is_err());
    }
    assert!(!dir.path().join("music/夜.lrc").exists());
}
#[test]
fn versioned_backup_and_restore() {
    let (dir, lib) = fixture();
    let first = "[00:01.20]夜晚\n[00:01.20]テスト\n";
    let a = lib.handle(save("missing", first)).unwrap();
    let hash = a["version"].as_str().unwrap();
    assert_eq!(lib.handle(save(hash, first)).unwrap()["changed"], false);
    assert_eq!(
        lib.handle(save("missing", first)).unwrap_err().0,
        StatusCode::CONFLICT
    );
    let b = lib.handle(save(hash, "[00:02.00]edited")).unwrap();
    assert_eq!(b["previous"], hash);
    let restore = Request {
        version: Some(b["version"].as_str().unwrap().into()),
        restore: Some(hash.into()),
        ..req("夜.flac")
    };
    lib.handle(restore).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("music/夜.lrc")).unwrap(),
        first
    );
    assert_eq!(
        std::fs::read(dir.path().join("music/夜.flac")).unwrap(),
        b"audio"
    );
}
#[cfg(unix)]
#[test]
fn refuses_symbolic_links() {
    let (dir, lib) = fixture();
    let root = dir.path().join("music");
    std::os::unix::fs::symlink(root.join("夜.flac"), root.join("other.flac")).unwrap();
    std::os::unix::fs::symlink(root.join("夜.flac"), root.join("夜.lrc")).unwrap();
    assert!(lib.handle(req("other.flac")).is_err());
    assert!(lib.handle(save("missing", "[00:01.00]x")).is_err());
}

#[tokio::test]
async fn monitoring_requires_no_key_but_checks_supplied_credentials() {
    let (dir, lib) = fixture();
    let state = Arc::new(Service {
        key: "private".into(),
        library: Mutex::new(lib),
    });
    let mut headers = HeaderMap::new();
    let result = health(State(state.clone()), headers.clone()).await.unwrap();
    assert_eq!(result.0["bridge"], 1);
    assert_eq!(version().await.0["version"], env!("CARGO_PKG_VERSION"));
    headers.insert("authorization", "Bearer wrong".parse().unwrap());
    assert_eq!(
        health(State(state.clone()), headers.clone())
            .await
            .unwrap_err()
            .0,
        StatusCode::UNAUTHORIZED
    );
    headers.insert("authorization", "Bearer private".parse().unwrap());
    assert!(health(State(state.clone()), headers).await.is_ok());
    assert_eq!(ready(State(state.clone())).await.0, StatusCode::OK);
    std::fs::remove_dir(dir.path().join("backup")).unwrap();
    let (status, body) = ready(State(state)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.0["music"], true);
    assert_eq!(body.0["backups"], false);
}

#[test]
fn archive_and_recover() {
    let (dir, lib) = fixture();
    let text = "[00:01.00]Hello";
    let saved = lib.handle(save("missing", text)).unwrap();
    let hash = saved["version"].as_str().unwrap();
    let archive = |v: &str| Request {
        archive: true,
        version: Some(v.into()),
        ..req("夜.flac")
    };
    assert!(lib.handle(archive("stale")).is_err());
    assert!(lib
        .handle(Request {
            lyrics: Some(text.into()),
            ..archive(hash)
        })
        .is_err());
    let result = lib.handle(archive(hash)).unwrap();
    assert_eq!(result["version"], "missing");
    assert_eq!(result["previous"], hash);
    assert!(!dir.path().join("music/夜.lrc").exists());
    assert_eq!(
        std::fs::read(dir.path().join("music/夜.flac")).unwrap(),
        b"audio"
    );
    assert!(lib.handle(archive("missing")).is_err());
    lib.handle(Request {
        version: Some("missing".into()),
        restore: Some(hash.into()),
        ..req("夜.flac")
    })
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("music/夜.lrc")).unwrap(),
        text
    );
}
#[test]
fn resolves_only_unique_audio() {
    use sha2::{Digest, Sha256};
    let (dir, lib) = fixture();
    let hash = format!("{:x}", Sha256::digest(b"audio"));
    assert_eq!(lib.resolve(5, &hash).unwrap().as_deref(), Some("夜.flac"));
    assert_eq!(lib.resolve(6, &hash).unwrap(), None);
    std::fs::write(dir.path().join("music/copy.wav"), b"audio").unwrap();
    assert_eq!(lib.resolve(5, &hash).unwrap(), None);
}

fn metadata_req(language: &str, feature: &str, schema: u32, data: Value) -> metadata::Metadata {
    serde_json::from_value(json!({"language":language,"feature":feature,"schema":schema,"fingerprint":"a".repeat(64),"data":data})).unwrap()
}
#[test]
fn metadata_is_isolated_immutable_and_language_agnostic() {
    let (dir, lib) = fixture();
    let get = |lang: &str, feature: &str, schema: u32, data: Value| {
        metadata::handle(&lib, metadata_req(lang, feature, schema, data)).unwrap()
    };
    assert!(get("ja", "furigana", 1, Value::Null)["data"].is_null());
    let readings = json!({"lines":[[[0,1,"よる"]]]});
    assert_eq!(get("ja", "furigana", 1, readings.clone())["created"], true);
    assert_eq!(
        get("ja", "furigana", 1, json!({"other":1}))["data"],
        readings
    );
    assert_eq!(get("ja", "furigana", 1, Value::Null)["data"], readings);
    assert!(get("ja", "furigana", 2, Value::Null)["data"].is_null());
    assert!(get("ja", "translation", 1, Value::Null)["data"].is_null());
    assert_eq!(
        get("yue-hk", "jyutping", 1, json!({"romanized":["je6"]}))["created"],
        true
    );
    assert_eq!(
        std::fs::read(dir.path().join("music/夜.flac")).unwrap(),
        b"audio"
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("music")).unwrap().count(),
        1
    );
}
#[test]
fn metadata_rejects_bad_keys_and_payloads() {
    let (_dir, lib) = fixture();
    for req in [
        metadata_req("../escape", "test", 1, Value::Null),
        metadata_req("ja", "a/b", 1, Value::Null),
        metadata_req("ja", "test", 0, Value::Null),
        metadata_req("ja", "test", 1, json!([])),
        metadata_req("ja", "test", 1, json!({"s":"x".repeat(524288)})),
    ] {
        assert!(metadata::handle(&lib, req).is_err());
    }
}
#[cfg(unix)]
#[test]
fn metadata_rejects_symlinked_directory() {
    let (dir, lib) = fixture();
    std::os::unix::fs::symlink(dir.path().join("music"), lib.backups.join("metadata")).unwrap();
    assert!(metadata::handle(&lib, metadata_req("ja", "test", 1, json!({}))).is_err());
}
