use crate::{
    emotions::{hash, load},
    library::{self, Failure, Library, IO},
};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path, process::Command};
const BAD: Failure = (
    StatusCode::BAD_REQUEST,
    "Use a standard MP3 without embedded timed lyrics or chapters",
);
const LRC: Failure = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "Expected simple synced UTF-8 LRC with at least one line inside the selection",
);
const STALE: Failure = (
    StatusCode::CONFLICT,
    "Audio, lyrics or backup changed. Check the recording again",
);
const CUT: Failure = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "MP3 cut failed. Check the selected duration and FFmpeg installation",
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Edit {
    lyric_mode: Option<LyricMode>,
    path: String,
    action: String,
    version: Option<String>,
    start_ms: Option<u64>,
    end_ms: Option<u64>,
    lyrics: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum LyricMode {
    Shift,
    Preserve,
    Detach,
}
fn version(mp3: &[u8], lrc: Option<&[u8]>) -> String {
    hash(format!("{}:{}", hash(mp3), lrc.map(hash).unwrap_or_default()).as_bytes())
}
fn shift(text: &str, start: u64, end: u64) -> Result<String, Failure> {
    let text = text.trim_start_matches('\u{feff}');
    if !library::valid(text) {
        return Err(LRC);
    }
    let mut out = String::new();
    for line in text.lines() {
        let (stamp, words) = line[1..].split_once(']').ok_or(LRC)?;
        if words.starts_with('[') || words.contains('<') {
            return Err(LRC);
        }
        let (m, rest) = stamp.split_once(':').ok_or(LRC)?;
        let n = |s: &str| s.parse::<u64>().map_err(|_| LRC);
        let time = n(m)? * 60000 + n(&rest[..2])? * 1000 + n(&rest[3..])? * 10;
        if (start..end).contains(&time) {
            let t = (time - start + 5) / 10;
            out.push_str(&format!(
                "[{:02}:{:02}.{:02}]{}\n",
                t / 6000,
                t / 100 % 60,
                t % 100,
                words
            ));
        }
    }
    if out.is_empty() {
        return Err(LRC);
    }
    Ok(out)
}
// Preserve ID3 bytes verbatim. Reject tags whose own time references would go stale.
fn tag_size(data: &[u8]) -> Result<usize, Failure> {
    if !data.starts_with(b"ID3") {
        return Ok(0);
    }
    if data.len() < 10
        || !matches!(data[3], 3 | 4)
        || data[5] != 0
        || data[6..10].iter().any(|&v| v >= 128)
    {
        return Err(BAD);
    }
    let size = 10
        + data[6..10]
            .iter()
            .fold(0usize, |s, &v| s * 128 + v as usize);
    let tag = data.get(..size).ok_or(BAD)?;
    if tag
        .windows(4)
        .any(|v| matches!(v, b"SYLT" | b"USLT" | b"CHAP" | b"CTOC" | b"ETCO" | b"TLEN"))
    {
        return Err(BAD);
    }
    Ok(size)
}
fn trim(mp3: &[u8], start: u64, end: u64, root: &Path) -> Result<Vec<u8>, Failure> {
    if end <= start + 999 || end > 86400000 {
        return Err(CUT);
    }
    let offset = tag_size(mp3)?;
    let tail = if mp3.len() >= 128 && mp3[mp3.len() - 128..].starts_with(b"TAG") {
        128
    } else {
        0
    };
    let stream = mp3.get(offset..mp3.len() - tail).ok_or(BAD)?;
    if stream.len() < 4
        || stream[0] != 255
        || stream[1] & 0xe6 != 0xe2
        || stream.windows(8).rev().take(256).any(|v| v == b"APETAGEX")
    {
        return Err(BAD);
    }
    let tmp = tempfile::tempdir_in(root).map_err(|_| IO)?;
    let input = tmp.path().join("source.mp3");
    let output = tmp.path().join("clip.mp3");
    fs::write(&input, stream).map_err(|_| IO)?;
    let result = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-f",
            "mp3",
            "-i",
        ])
        .arg(input)
        .args([
            "-ss",
            &format!("{:.3}", start as f64 / 1000.),
            "-t",
            &format!("{:.3}", (end - start) as f64 / 1000.),
            "-map",
            "0:a:0",
            "-c:a",
            "copy",
            "-map_metadata",
            "-1",
            "-id3v2_version",
            "0",
            "-progress",
            "pipe:1",
            "-nostats",
        ])
        .arg(&output)
        .output()
        .map_err(|_| CUT)?;
    if !result.status.success() {
        return Err(CUT);
    }
    // Stream-copy progress can report source timestamps. Measure the decoded clip.
    let result = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            "mp3",
            "-i",
        ])
        .arg(&output)
        .args(["-progress", "pipe:1", "-nostats", "-f", "null", "-"])
        .output()
        .map_err(|_| CUT)?;
    let actual = String::from_utf8_lossy(&result.stdout)
        .lines()
        .filter_map(|s| s.strip_prefix("out_time_us=")?.parse::<u64>().ok())
        .last()
        .ok_or(CUT)?
        / 1000;
    if !result.status.success() || actual.abs_diff(end - start) > 150 {
        return Err(CUT);
    }
    let cut = load(&output)?;
    if cut.len() < 4 || cut[0] != 255 || cut[1] & 0xe6 != 0xe2 || cut.len() >= stream.len() {
        return Err(CUT);
    }
    Ok([&mp3[..offset], &cut, &mp3[mp3.len() - tail..]].concat())
}
fn backup(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    if !path.try_exists().map_err(|_| IO)? {
        library::write(path, bytes, false)?
    }
    if load(path)? != bytes {
        return Err(STALE);
    }
    Ok(())
}

impl Library {
    pub fn edit_audio(&self, e: Edit) -> Result<Value, Failure> {
        let path = self.audio_path(&e.path)?;
        if !e.path.to_ascii_lowercase().ends_with(".mp3") {
            return Err(BAD);
        }
        let side = path.with_extension("lrc");
        let before = load(&path)?;
        let old = library::read(&side)?;
        let v = version(&before, old.as_deref());
        let key = hash(e.path.as_bytes());
        let file = |ver: &str, ext: &str| self.backups.join(format!("audio-{key}-{ver}.{ext}"));
        let parent = library::read(&file(&v, "previous"))?
            .map(|b| String::from_utf8(b).map_err(|_| STALE))
            .transpose()?;
        let read_pair = |ver: &str| -> Result<_, Failure> {
            if ver.len() != 64 || !ver.bytes().all(|v| v.is_ascii_hexdigit()) {
                return Err(STALE);
            }
            let audio = load(&file(ver, "mp3"))?;
            let words = library::read(&file(ver, "lrc"))?;
            if version(&audio, words.as_deref()) != ver {
                return Err(STALE);
            }
            Ok((audio, words))
        };
        if e.action == "inspect" {
            return Ok(
                json!({"lyricModes":["shift","preserve","detach"],"version":v,"canRestore":parent.is_some(),"lyrics":old.as_ref().map(|b|String::from_utf8_lossy(b).into_owned())}),
            );
        }
        if e.version.as_ref() != Some(&v) {
            return Err(STALE);
        }
        let (after, words) = match e.action.as_str() {
            "restore" => read_pair(parent.as_deref().ok_or(STALE)?)?,
            "trim" => {
                let (start, end) = (e.start_ms.ok_or(CUT)?, e.end_ms.ok_or(CUT)?);
                if start >= end || end > 86400000 {
                    return Err(CUT);
                }
                let words = match e.lyric_mode.unwrap_or(LyricMode::Shift) {
                    LyricMode::Preserve => old.clone(),
                    LyricMode::Detach => None,
                    LyricMode::Shift => {
                        let text = match old.as_deref() {
                            Some(b) => Some(std::str::from_utf8(b).map_err(|_| LRC)?),
                            None => e.lyrics.as_deref(),
                        };
                        text.map(|t| shift(t, start, end).map(String::into_bytes))
                            .transpose()?
                    }
                };
                (trim(&before, start, end, &self.backups)?, words)
            }
            _ => return Err(BAD),
        };
        let new = version(&after, words.as_deref());
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or(IO)?).map_err(|_| IO)?;
        #[cfg(unix)]
        let meta = crate::emotions::prepare_replacement(
            &path,
            tmp.as_file(),
            std::env::var("OTO_ALLOW_OWNERSHIP_CHANGE").as_deref() == Ok("true"),
        )?;
        if fs::metadata(&path)
            .map_err(|_| IO)?
            .permissions()
            .readonly()
        {
            return Err(STALE);
        }
        if old.is_some() {
            let info = fs::symlink_metadata(&side).map_err(|_| IO)?;
            if info.permissions().readonly() {
                return Err(STALE);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if info.nlink() != 1 {
                    return Err(STALE);
                }
            }
        }
        backup(&file(&v, "mp3"), &before)?;
        if let Some(l) = &old {
            backup(&file(&v, "lrc"), l)?
        }
        read_pair(&v)?;
        // Make the retained files identifiable even after unrelated library changes.
        let manifest = json!({"recording":e.path,"version":v,"audio":format!("audio-{key}-{v}.mp3"),"lyrics":old.as_ref().map(|_|format!("audio-{key}-{v}.lrc"))});
        backup(
            &file(&v, "json"),
            serde_json::to_string_pretty(&manifest)
                .map_err(|_| IO)?
                .as_bytes(),
        )?;
        if e.action == "trim" {
            backup(&file(&new, "previous"), v.as_bytes())?;
        }
        tmp.write_all(&after).map_err(|_| IO)?;
        tmp.as_file().sync_all().map_err(|_| IO)?;
        if self.audio_path(&e.path)? != path
            || load(&path)? != before
            || library::read(&side)? != old
        {
            return Err(STALE);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !crate::emotions::same_source(&meta, &fs::symlink_metadata(&path).map_err(|_| IO)?) {
                return Err(STALE);
            }
            tmp.as_file()
                .set_permissions(fs::Permissions::from_mode(
                    meta.permissions().mode() & 0o777,
                ))
                .map_err(|_| IO)?;
        }
        let replace = |next: &Option<Vec<u8>>, exists: bool| match next {
            Some(b) => library::write(&side, b, exists),
            None if exists => fs::remove_file(&side).map_err(|_| IO),
            None => Ok(()),
        };
        if old != words {
            replace(&words, old.is_some())?
        }
        if tmp.persist(&path).is_err() {
            if old != words && library::read(&side)? == words {
                replace(&old, words.is_some())?
            }
            return Err(IO);
        }
        Ok(
            json!({"version":new,"lyrics":words.map(|b|String::from_utf8_lossy(&b).into_owned()),"previous":v}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipping() {
        assert_eq!(
            shift("[00:00.00]intro\n[00:03.25]song\n[00:05.00]end", 2000, 5000).unwrap(),
            "[00:01.25]song\n"
        );
        assert!(shift("[offset:10]\n[00:03.00]x", 100, 5000).is_err());
    }
    #[test]
    fn roundtrip() {
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let music = tmp.path().join("music");
        fs::create_dir(&music).unwrap();
        let lib = Library::new(
            music.display().to_string(),
            tmp.path().join("backup").display().to_string(),
        )
        .unwrap();
        let path = music.join("song.mp3");
        assert!(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=6",
                "-metadata",
                "title=Keep Me"
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let side = path.with_extension("lrc");
        let text = "[00:00.00]intro\n[00:03.25]song\n[00:05.00]end";
        fs::write(&side, text).unwrap();
        let original = load(&path).unwrap();
        let req = |action: &str, v: Option<String>| Edit {
            path: "song.mp3".into(),
            action: action.into(),
            version: v,
            start_ms: Some(2000),
            end_ms: Some(5000),
            lyrics: None,
            lyric_mode: None,
        };
        let old = lib.edit_audio(req("inspect", None)).unwrap()["version"]
            .as_str()
            .unwrap()
            .to_owned();
        fs::write(&side, "[00:04.00]changed").unwrap();
        assert!(lib.edit_audio(req("trim", Some(old.clone()))).is_err());
        fs::write(&side, text).unwrap();
        let cut = lib.edit_audio(req("trim", Some(old.clone()))).unwrap();
        let audio = load(&path).unwrap();
        assert_eq!(
            &original[..tag_size(&original).unwrap()],
            &audio[..tag_size(&audio).unwrap()]
        );
        assert!(audio.len() < original.len());
        assert_eq!(fs::read_to_string(&side).unwrap(), "[00:01.25]song\n");
        let after = cut["version"].as_str().unwrap().to_owned();
        lib.edit_audio(req("restore", Some(after))).unwrap();
        assert_eq!(load(&path).unwrap(), original);
        assert_eq!(fs::read_to_string(&side).unwrap(), text);
        // All cues precede the selected audio. The default still guards against
        // accidental removal. Both explicit alternatives must be reversible.
        let early = "[00:01.00]earlier";
        fs::write(&side, early).unwrap();
        let ver = version(&original, Some(early.as_bytes()));
        assert!(lib.edit_audio(req("trim", Some(ver.clone()))).is_err());
        for detach in [false, true] {
            let mut edit = req("trim", Some(ver.clone()));
            edit.lyric_mode = Some(if detach {
                LyricMode::Detach
            } else {
                LyricMode::Preserve
            });
            let result = lib.edit_audio(edit).unwrap();
            if detach {
                assert!(!side.exists());
                assert!(result["lyrics"].is_null());
            } else {
                assert_eq!(fs::read_to_string(&side).unwrap(), early);
            }
            let next = result["version"].as_str().unwrap().to_owned();
            lib.edit_audio(req("restore", Some(next))).unwrap();
            assert_eq!(load(&path).unwrap(), original);
            assert_eq!(fs::read_to_string(&side).unwrap(), early);
        }
        fs::remove_file(&side).unwrap();
        let v = version(&original, None);
        let mut local = req("trim", Some(v));
        local.lyrics = Some(text.replace("song", "local"));
        let trimmed = lib.edit_audio(local).unwrap();
        let next = trimmed["version"].as_str().unwrap().to_owned();
        assert_eq!(fs::read_to_string(&side).unwrap(), "[00:01.25]local\n");
        assert!(lib.edit_audio(req("inspect", None)).unwrap()["canRestore"]
            .as_bool()
            .unwrap());
        lib.edit_audio(req("restore", Some(next))).unwrap();
        assert!(!side.exists());
        assert_eq!(load(&path).unwrap(), original);
    }
}
