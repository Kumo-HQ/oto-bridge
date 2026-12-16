use crate::library::{Failure, Library, IO};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const BAD: Failure = (
    StatusCode::BAD_REQUEST,
    "Use an MP3 with a regular ID3v2.4 tag and simple lowercase emotion names",
);
const STALE: Failure = (
    StatusCode::CONFLICT,
    "Song or backup changed. Preview again",
);
const LIMIT: u64 = 128 * 1024 * 1024;
const PREFIX: &str = "oto-emotion:";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub path: String,
    pub version: Option<String>,
    pub emotions: Option<Vec<String>>,
    pub restore: Option<String>,
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn load(path: &Path) -> Result<Vec<u8>, Failure> {
    let meta = fs::symlink_metadata(path).map_err(|_| IO)?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(BAD);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(path)
        .map_err(|_| IO)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| IO)?;
    if bytes.len() as u64 != meta.len() {
        return Err(STALE);
    }
    Ok(bytes)
}
fn decode(b: &[u8]) -> Result<usize, Failure> {
    if b.len() != 4 || b.iter().any(|x| *x > 127) {
        return Err(BAD);
    }
    Ok(b.iter().fold(0, |v, n| (v << 7) + *n as usize))
}
fn encode(n: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|s| ((n >> s) & 127) as u8)
}
struct Tag<'a> {
    audio: &'a [u8],
    frames: Vec<u8>,
    other: Vec<String>,
    own: Vec<String>,
    size: usize,
}
fn parse(data: &[u8]) -> Result<Tag<'_>, Failure> {
    if data.len() < 10 || !data.starts_with(b"ID3\x04\x00\x00") {
        return Err(BAD);
    }
    let size = decode(&data[6..10])?;
    let mut frames = data.get(10..10 + size).ok_or(BAD)?;
    let audio = &data[10 + size..];
    if audio.len() < 4 || audio[0] != 255 || audio[1] & 0xe0 != 0xe0 {
        return Err(BAD);
    }
    let mut tag = Tag {
        audio,
        frames: vec![],
        other: vec![],
        own: vec![],
        size,
    };
    let mut mood = false;
    while !frames.is_empty() && frames[0] != 0 {
        if frames.len() < 10
            || !frames[..4]
                .iter()
                .all(|x| x.is_ascii_uppercase() || x.is_ascii_digit())
        {
            return Err(BAD);
        }
        let len = decode(&frames[4..8])?;
        if len == 0 || len + 10 > frames.len() {
            return Err(BAD);
        }
        let (frame, rest) = frames.split_at(10 + len);
        frames = rest;
        if &frame[..4] != b"TMOO" {
            tag.frames.extend_from_slice(frame);
            continue;
        }
        if mood || frame[8..10] != [0, 0] || !matches!(frame[10], 0 | 3) {
            return Err(BAD);
        }
        mood = true;
        if frame[10] == 0 && !frame[11..].is_ascii() {
            return Err(BAD);
        }
        let text = std::str::from_utf8(&frame[11..]).map_err(|_| BAD)?;
        // Keep each non-Oto ID3 value intact, including punctuation and whitespace.
        // Refuse ambiguous mixed Oto/personal values instead of guessing boundaries.
        for v in text.split('\0').filter(|v| !v.is_empty()) {
            if v.contains(PREFIX) && (v.contains([';', ',', '/']) || !v.starts_with(PREFIX)) {
                return Err(BAD);
            }
            if let Some(name) = v.strip_prefix(PREFIX) {
                tag.own.push(name.into())
            } else {
                tag.other.push(v.into())
            }
        }
    }
    if frames.iter().any(|x| *x != 0) {
        return Err(BAD);
    }
    Ok(tag)
}
impl Tag<'_> {
    fn update(&self, names: &[String]) -> Result<Vec<u8>, Failure> {
        if names.len() > 56 {
            return Err(BAD);
        }
        for (i, s) in names.iter().enumerate() {
            if s.is_empty()
                || s.len() > 48
                || !s.as_bytes()[0].is_ascii_lowercase()
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || names[..i].contains(s)
            {
                return Err(BAD);
            }
        }
        let mut out = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
        out.extend_from_slice(&self.frames);
        let values = self
            .other
            .iter()
            .cloned()
            .chain(names.iter().map(|x| format!("{PREFIX}{x}")))
            .collect::<Vec<_>>()
            .join("\0");
        if !values.is_empty() {
            out.extend_from_slice(b"TMOO");
            out.extend_from_slice(&encode(values.len() + 1));
            out.extend_from_slice(&[0, 0, 3]);
            out.extend_from_slice(values.as_bytes());
        }
        let size = self.size.max(out.len() - 10);
        if size + 10 + self.audio.len() > LIMIT as usize {
            return Err(BAD);
        }
        out[6..10].copy_from_slice(&encode(size));
        out.resize(10 + size, 0);
        out.extend_from_slice(self.audio);
        Ok(out)
    }
}
impl Library {
    pub fn emotions(&self, edit: Edit) -> Result<Value, Failure> {
        let path = self.audio_path(&edit.path)?;
        if !edit.path.to_lowercase().ends_with(".mp3") {
            return Err(BAD);
        }
        let before = load(&path)?;
        let current = parse(&before)?;
        let version = hash(&before);
        let reply = |tag: &Tag, v: &str, previous: Option<&str>| json!({"version":v,"previous":previous,"changed":previous.is_some(),"emotions":tag.own,"otherMoods":tag.other});
        if edit.emotions.is_none() && edit.restore.is_none() {
            return Ok(reply(&current, &version, None));
        }
        if edit.version.as_ref() != Some(&version) {
            return Err(STALE);
        }
        let key = hash(edit.path.as_bytes());
        let backup = |v: &str| self.backups.join(format!("emotion-{key}-{v}.bak"));
        let after = match (edit.emotions, edit.restore) {
            (Some(names), None) => {
                if current.own == names {
                    return Ok(reply(&current, &version, None));
                }
                current.update(&names)?
            }
            (None, Some(v)) if v.len() == 64 && v.bytes().all(|x| x.is_ascii_hexdigit()) => {
                let bytes = load(&backup(&v))?;
                if hash(&bytes) != v {
                    return Err(STALE);
                }
                bytes
            }
            _ => return Err(BAD),
        };
        let new = parse(&after)?;
        if current.audio != new.audio || current.frames != new.frames || current.other != new.other
        {
            return Err(STALE);
        }
        let dest = backup(&version);
        if !dest.try_exists().map_err(|_| IO)? {
            crate::library::write(&dest, &before, false)?;
        }
        if load(&dest)? != before {
            return Err(STALE);
        }
        let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(IO)?).map_err(|_| IO)?;
        file.write_all(&after).map_err(|_| IO)?;
        let meta = fs::metadata(&path).map_err(|_| IO)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let tmp = file.as_file().metadata().map_err(|_| IO)?;
            if meta.nlink() != 1
                || meta.uid() != tmp.uid()
                || meta.gid() != tmp.gid()
                || meta.mode() & 0o222 == 0
            {
                return Err((
                    StatusCode::CONFLICT,
                    "Use a writable single-link song owned by the bridge UID and GID",
                ));
            }
            file.as_file()
                .set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777))
                .map_err(|_| IO)?;
        }
        #[cfg(not(unix))]
        if meta.permissions().readonly() {
            return Err(IO);
        }
        file.as_file().sync_all().map_err(|_| IO)?;
        if self.audio_path(&edit.path)? != path || load(&path)? != before {
            return Err(STALE);
        }
        file.persist(&path).map_err(|_| IO)?;
        Ok(reply(&new, &hash(&after), Some(&version)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Vec<u8> {
        let frames = b"TIT2\0\0\0\x05\0\0\x03songTMOO\0\0\0\x0e\0\0\x03Calm\0Personal";
        let mut data = b"ID3\x04\0\0".to_vec();
        data.extend(encode(frames.len()));
        data.extend(frames);
        data.extend(b"\xff\xfb\x90\0original audio");
        data
    }
    #[test]
    fn preserve_existing_moods_and_reject_malformed_frames() {
        let file = sample();
        let tag = parse(&file).unwrap();
        let updated = tag.update(&["happy".into(), "calm".into()]).unwrap();
        let result = parse(&updated).unwrap();
        assert_eq!(result.other, ["Calm", "Personal"]);
        assert_eq!(result.own, ["happy", "calm"]);
        assert_eq!(tag.audio, result.audio);
        assert_eq!(tag.frames, result.frames);
        let cleared = result.update(&[]).unwrap();
        let t = parse(&cleared).unwrap();
        assert_eq!(t.other, tag.other);
        assert!(t.own.is_empty());
        assert_eq!(tag.frames, t.frames);
        assert_eq!(tag.audio, t.audio);
        for name in ["bad;other", "a/b", "x\0evil", ""] {
            assert!(tag.update(&[name.into()]).is_err())
        }
        for n in 0..file.len() - 14 {
            assert!(parse(&file[..n]).is_err())
        }
        let mut invalid = file.clone();
        invalid[3] = 3;
        assert!(parse(&invalid).is_err());
    }
    #[test]
    fn version_check_backup_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("music");
        fs::create_dir(&root).unwrap();
        let p = root.join("test.mp3");
        fs::write(&p, sample()).unwrap();
        let lib = Library::new(
            root.display().to_string(),
            dir.path().join("backups").display().to_string(),
        )
        .unwrap();
        let request = |version, emotions, restore| Edit {
            path: "test.mp3".into(),
            version,
            emotions,
            restore,
        };
        let v = hash(&sample());
        let saved = lib
            .emotions(request(Some(v.clone()), Some(vec!["happy".into()]), None))
            .unwrap();
        assert!(lib
            .emotions(request(Some(v.clone()), Some(vec![]), None))
            .is_err());
        lib.emotions(request(
            Some(saved["version"].as_str().unwrap().into()),
            None,
            Some(v),
        ))
        .unwrap();
        assert_eq!(fs::read(p).unwrap(), sample());
    }
}
