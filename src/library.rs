use super::Request;
use axum::http::StatusCode;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
pub type Failure = (StatusCode, &'static str);
pub const IO: Failure = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Check library and backup permissions",
);
const PATH: Failure = (
    StatusCode::BAD_REQUEST,
    "Select an existing audio file relative to the music root",
);
const INVALID: Failure = (
    StatusCode::BAD_REQUEST,
    "Expected UTF-8 synced LRC in timestamp order",
);
const CONFLICT: Failure = (
    StatusCode::CONFLICT,
    "Lyrics changed. Preview again before saving",
);
const LIMIT: u64 = 512 * 1024;
pub struct Library {
    root: PathBuf,
    pub(crate) backups: PathBuf,
}
fn digest(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}
pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>, Failure> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.len() <= LIMIT => (),
        _ => {
            return Err((
                StatusCode::CONFLICT,
                "Unsupported file, link or file larger than 512 KiB",
            ))
        }
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut bytes))
        .map_err(|_| IO)?;
    if bytes.len() as u64 > LIMIT {
        return Err(INVALID);
    }
    Ok(Some(bytes))
}
pub(crate) fn write(path: &Path, data: &[u8], replace: bool) -> Result<(), Failure> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(PATH)?).map_err(|_| IO)?;
    file.write_all(data).map_err(|_| IO)?;
    #[cfg(unix)]
    if path.extension().is_some_and(|v| v == "lrc") {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o666)
            .unwrap_or(0o644);
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))
            .map_err(|_| IO)?;
    }
    file.as_file().sync_all().map_err(|_| IO)?;
    if replace {
        file.persist(path).map_err(|_| IO)?;
    } else {
        file.persist_noclobber(path).map_err(|_| CONFLICT)?;
    }
    Ok(())
}
pub(crate) fn valid(body: &str) -> bool {
    if body.trim().is_empty() || body.len() as u64 > LIMIT || body.contains('\0') {
        return false;
    }
    let mut previous = 0;
    body.lines().all(|l| {
        let Some((stamp, text)) = l.strip_prefix('[').and_then(|l| l.split_once(']')) else {
            return false;
        };
        let Some((m, rest)) = stamp.split_once(':') else {
            return false;
        };
        let Some((s, f)) = rest.split_once('.') else {
            return false;
        };
        if text.trim().is_empty()
            || !(2..=5).contains(&m.len())
            || s.len() != 2
            || f.len() != 2
            || ![m, s, f]
                .iter()
                .all(|v| v.bytes().all(|x| x.is_ascii_digit()))
        {
            return false;
        }
        let seconds = s.parse::<u64>().unwrap();
        let t = m.parse::<u64>().unwrap() * 6000 + seconds * 100 + f.parse::<u64>().unwrap();
        if seconds >= 60 || t < previous {
            return false;
        }
        previous = t;
        true
    })
}
impl Library {
    pub fn new(root: String, backups: String) -> std::io::Result<Self> {
        let root = fs::canonicalize(root)?;
        fs::create_dir_all(&backups)?;
        let backups = fs::canonicalize(backups)?;
        if !root.is_dir() || backups.starts_with(&root) || root.starts_with(&backups) {
            return Err(ErrorKind::InvalidInput.into());
        }
        Ok(Self { root, backups })
    }
    pub fn readiness(&self) -> (bool, bool) {
        fn accessible(path: &Path) -> bool {
            if !path.is_dir() || path.read_dir().is_err() {
                return false;
            }
            #[cfg(unix)]
            {
                // Avoid creating probe files that trigger music library scans.
                use rustix::fs::{access, Access};
                access(path, Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK).is_ok()
            }
            #[cfg(not(unix))]
            {
                tempfile::NamedTempFile::new_in(path)
                    .and_then(|file| file.close())
                    .is_ok()
            }
        }
        (accessible(&self.root), accessible(&self.backups))
    }
    // Match the middle 64 KiB of the original recording, never a transcoded stream.
    pub fn resolve(&self, size: u64, hash: &str) -> Result<Option<String>, Failure> {
        use std::io::{Seek, SeekFrom};
        if size == 0 || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PATH);
        }
        let len = size.min(65536);
        let mut stack = vec![self.root.clone()];
        let mut found = None;
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(dir).map_err(|_| IO)? {
                let entry = entry.map_err(|_| IO)?;
                let kind = entry.file_type().map_err(|_| IO)?;
                let path = entry.path();
                if kind.is_dir() {
                    stack.push(path);
                    continue;
                }
                if !kind.is_file() || entry.metadata().map_err(|_| IO)?.len() != size {
                    continue;
                }
                let Some(name) = path.strip_prefix(&self.root).ok().and_then(Path::to_str) else {
                    continue;
                };
                let name = name.replace(std::path::MAIN_SEPARATOR, "/");
                if self.destination(&name).is_err() {
                    continue;
                }
                let mut file = fs::File::open(path).map_err(|_| IO)?;
                file.seek(SeekFrom::Start((size - len) / 2))
                    .map_err(|_| IO)?;
                let mut bytes = vec![0; len as usize];
                file.read_exact(&mut bytes).map_err(|_| IO)?;
                if digest(&bytes) == hash && found.replace(name).is_some() {
                    return Ok(None);
                }
            }
        }
        Ok(found)
    }
    fn destination(&self, relative: &str) -> Result<PathBuf, Failure> {
        Ok(self.audio_path(relative)?.with_extension("lrc"))
    }
    pub(crate) fn audio_path(&self, relative: &str) -> Result<PathBuf, Failure> {
        let mut path = self.root.clone();
        if relative.len() > 4096
            || relative.contains(['\\', ':'])
            || relative.chars().any(char::is_control)
        {
            return Err(PATH);
        }
        for part in relative.split('/') {
            if part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' ']) {
                return Err(PATH);
            }
            path.push(part);
            let meta = fs::symlink_metadata(&path).map_err(|_| PATH)?;
            if meta.is_symlink() {
                return Err(PATH);
            }
        }
        if !path.is_file()
            || !path
                .canonicalize()
                .map_err(|_| PATH)?
                .starts_with(&self.root)
        {
            return Err(PATH);
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .ok_or(PATH)?
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "mp3"
                | "flac"
                | "m4a"
                | "aac"
                | "ogg"
                | "opus"
                | "wav"
                | "alac"
                | "aiff"
                | "wma"
                | "ape"
                | "wv"
                | "dsf"
                | "m4b"
        ) {
            return Err(PATH);
        }
        Ok(path)
    }
    pub fn handle(&self, req: Request) -> Result<Value, Failure> {
        let dest = self.destination(&req.path)?;
        let current = read(&dest)?;
        let version = current
            .as_ref()
            .map(|b| digest(b))
            .unwrap_or_else(|| "missing".into());
        let name = Path::new(&req.path)
            .with_extension("lrc")
            .to_str()
            .ok_or(PATH)?
            .replace('\\', "/");
        let prefix = format!("{}-", digest(name.as_bytes()));
        let backup_path = |hash: &str| self.backups.join(format!("{prefix}{hash}.bak"));
        let mut after = version.clone();
        if req.lyrics.is_some() || req.restore.is_some() || req.archive {
            if req.version.as_ref() != Some(&version) {
                return Err(CONFLICT);
            }
            if req.archive && (req.lyrics.is_some() || req.restore.is_some() || current.is_none()) {
                return Err(CONFLICT);
            }
            let data = match (req.lyrics, req.restore) {
                (None, None) if req.archive => Vec::new(),
                (Some(text), None) if valid(&text) => text.into_bytes(),
                (None, Some(hash))
                    if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    let bytes = read(&backup_path(&hash))?.ok_or(CONFLICT)?;
                    if digest(&bytes) != hash {
                        return Err(CONFLICT);
                    }
                    bytes
                }
                _ => return Err(INVALID),
            };
            after = if req.archive {
                "missing".into()
            } else {
                digest(&data)
            };
            if after != version {
                if let Some(old) = &current {
                    let backup = backup_path(&version);
                    match read(&backup)? {
                        Some(bytes) if bytes != *old => return Err(CONFLICT),
                        None => write(&backup, old, false)?,
                        _ => (),
                    }
                }
                if read(&dest)? != current {
                    return Err(CONFLICT);
                }
                if req.archive {
                    // Only withdraw the exact version after verifying a recoverable copy.
                    if read(&backup_path(&version))? != current || read(&dest)? != current {
                        return Err(CONFLICT);
                    }
                    fs::remove_file(&dest).map_err(|_| IO)?;
                } else {
                    write(&dest, &data, current.is_some())?;
                }
            }
        }
        Ok(
            json!({"path":name,"version":after,"previous":if after!=version && current.is_some(){Some(&version)}else{None},"changed":after!=version}),
        )
    }
}
