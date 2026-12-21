# Oto Bridge

Publish time-synced lyrics from [Oto](https://github.com/Kumo-HQ/oto) to a mounted music library. A small Rust service writes a UTF-8 LRC file next to an existing audio file. It does not need a Navidrome login, a database, a music index or a background scan.

## Container image

[GitHub Actions](https://github.com/Kumo-HQ/oto-bridge/actions/workflows/container.yml) tests pull requests and publishes Linux amd64 images to GitHub Container Registry after the Rust tests and release build pass. Pushes to main update `latest` and `sha-<full commit SHA>`. Version tags such as `v0.1.0` publish the matching tag without moving `latest`. Run the workflow manually on main to rebuild.

```sh
docker pull ghcr.io/kumo-hq/oto-bridge:latest
```

To use a published image in Compose, replace `build: .` with `image: ghcr.io/kumo-hq/oto-bridge:latest`. Pin a SHA tag for reproducible deployments. If the package is private, authenticate with GHCR before pulling.

## Run with Docker Compose

1. Clone this repository. Copy `.env.example` to `.env`. Set `OTO_API_KEY` to a random secret, for example the output of `openssl rand -hex 32`.
2. Set absolute paths for the existing music directory and a separate private backup directory. Run the service as a non-root UID/GID with write access to both. Navidrome can mount the music directory read-only. New lyrics are readable by other users of the music filesystem.
3. Run `docker compose up -d --build`. This builds from source. The example defaults to loopback. To allow access from your trusted LAN, set `BRIDGE_BIND_IP` in `.env` to the Docker host’s LAN IPv4 address before starting Compose. For example, `BRIDGE_BIND_IP=192.168.1.50` makes the Oto base URL `http://192.168.1.50:4534`. Restrict access to trusted devices. HTTP sends the key and lyrics unencrypted.
4. With the default binding use `http://127.0.0.1:4534`. For a remote server use an HTTPS reverse proxy with a trusted certificate. Pass the Authorization header through. Keep this service private. Anyone with the key can replace lyrics throughout the mounted library.
5. Sign into Navidrome in Oto. Open **Settings → Oto Bridge**, enter the bridge URL, key and Navidrome music root, then choose **Test and save**. The key is separate from your Navidrome credentials.

## Publish a song

Open **Lyrics Studio**, save timing edits locally, choose **Publish lyrics**, and confirm the exact relative audio filename. For example, `Artist/Album/01 - Song.flac` gives `Artist/Album/01 - Song.lrc`. Choose **Preview** before confirming. Oto checks the result using Navidrome's getLyricsBySongId. If the returned lyrics differ, check competing lyric files and [LyricsPriority](https://www.navidrome.org/docs/usage/configuration-options/).

Navidrome may report a virtual path. Only configure a prefix matching the real folder seen by Navidrome (e.g. `/music`). Oto strips it from the reported path. Leave the prefix empty to enter paths manually. The service checks existence but cannot confirm recording identity. Check the filename, especially for live versions, multiple libraries or songs sharing a stem.

Existing lyrics are backed up before replacement. **Restore previous** in the confirmation dialog restores the prior file while leaving local edits intact. First-time creation has no previous version. Backups are retained until the operator removes them.

## Optional MP3 emotion tags (v0.4.0)

Disabled by default. Set `OTO_ENABLE_EMOTIONS=true` only on a backed-up library after testing copies. This gives holders of the bridge key write access to supported MP3 metadata. The audio mount must be writable for the bridge. Navidrome can keep a read-only mount. Use one writer and allow time for a scan after edits.

Authenticated POST `/v1/emotions` takes a relative audio path. The endpoint returns the current file SHA-256 as `version`, Oto names as `emotions`, unrelated TMOO entries as `otherMoods`, `changed` and the previous hash for an edit.

- Preview with `{"path":"Album/Song.mp3"}`.
- Replace only the Oto values with `{"path":"Album/Song.mp3","version":"<current hash>","emotions":["happy","upbeat"]}`. Names are lowercase ASCII slugs up to 48 characters. Send an empty array to clear them. Navidrome reads `oto-emotion:happy` and `oto-emotion:upbeat` as individual moods.
- Restore a previous full file with `{"path":"Album/Song.mp3","version":"<current hash>","restore":"<previous hash>"}`. A stale hash returns 409. Keep backup space available for a full copy of each distinct edited version. Backups contain audio and are retained until manually removed.

Supports regular ID3v2.4 MP3s up to 128 MiB with no tag flags and at most one plain UTF-8 or ASCII TMOO frame. Unsupported or ambiguous tags are rejected. The writer verifies the audio payload and all non-mood frame bytes before atomic replacement. Linux requires writable single-link files and a writable parent directory. By default the original and replacement must have matching UID/GID. Replacement changes modification time and can change size and inode. Extended filesystem attributes and ACLs are not copied. Refresh cached file fingerprints after a write.

### Mixed ownership on Linux (0.4.1)

If a song belongs to another user, first consider running the bridge with the matching non-root UID and GID. If replacing writable files under the bridge account is acceptable, set both `OTO_ENABLE_EMOTIONS=true` and `OTO_ALLOW_OWNERSHIP_CHANGE=true` in the container environment and recreate the container. Both default to false. No root privileges or extra capabilities are needed.

The opt-in applies only to emotion edits and restores. The bridge checks write access without truncating the original, attempts to preserve the group and owner on a temporary file and copies the ordinary permission bits. A writable root-owned MP3 can become owned by the bridge account. Restoring a backup restores its bytes, not its original filesystem ownership. Hard links and read-only files remain protected. The parent directory must allow replacement, including any sticky-bit or ACL restrictions. Avoid concurrent writers.

## Monitoring

Use an HTTP(S) monitor in Uptime Kuma with method GET, expected status 200 and no authentication. Replace the example host with your reverse proxy or use the service name inside a shared Docker network.

| Endpoint | Checks | Example response |
| --- | --- | --- |
| `GET /health` | The HTTP service is responding | `{"bridge":1,"status":"ok"}` |
| `GET /ready` | The music and backup directories are accessible | `{"status":"ready","music":true,"backups":true}` |
| `GET /version` | Installed release and API version | `{"bridge":1,"version":"0.2.0"}` |

```sh
curl -fsS http://127.0.0.1:4534/health
curl -fsS http://127.0.0.1:4534/ready
curl -fsS http://127.0.0.1:4534/version
```

For a single uptime monitor use `/health`. Add a second monitor for `/ready` to alert on HTTP 503 when either folder fails. Docker checks `/ready` every 30 seconds. On Linux this checks directory listing and read, write and traversal permissions without creating probe files. It does not check individual album permissions, free space or Navidrome connectivity. The Windows native build tests temporary file creation and removal.

Oto sends its key to `/health` during setup. If an Authorization header is supplied, an invalid credential returns 401. Keep the bridge itself private or expose only monitoring routes through your reverse proxy.

## Protocol

Authenticated POST `/v1/resolve` accepts `size` in bytes and `sha256` of the middle 65536 bytes (or the whole file if smaller), starting at floor((size − sample length) / 2). It walks the mounted library, skips symlinks and returns a relative audio `path` only for a unique match. No match or duplicates return a null path. This read-only fallback supports virtual paths without a persistent index.

POST `/v1/lyrics` requires `Authorization: Bearer <key>` and accepts JSON.

- Preview with `{"path":"Artist/Song.flac"}`. The response includes the destination and its SHA-256 version or `missing`.
- Save with the same path, the preview's `version` and `lyrics`, for example `"[00:01.00]First line\n[00:04.50]Second line\n"`. Use minutes, seconds, and hundredths, one timed line per row in chronological order. The limit is 512 KiB.
- Restore with the audio path, the current version and `restore` set to the previous hash returned by the save. Backup filenames are SHA256(relative LRC path), a hyphen, SHA256(original contents) and `.bak`.
- From 0.3.0, archive a mistaken upload with the audio path, exact current version and `"archive":true`. The bridge verifies a backup before removing the sidecar and returns version `missing`. To undo, send the same path, version `missing` and `restore` set to the archived hash returned in `previous`.
- A stale version returns HTTP 409. Preview and review again. Identical writes do nothing.

Use one instance per trusted library. File operations are serialized in-process. Writes use temporary files and atomic publication. The bridge rejects traversal and symbolic links and checks for changes before writing. It cannot protect against another process replacing directories during a write. Avoid concurrent external writers and do not mount untrusted, user-writable trees. Back up your library independently.

## Development

Run `cargo test --locked`. For native execution configure `MUSIC_ROOT`, `BACKUP_ROOT` and `OTO_API_KEY`. The native listener defaults to `127.0.0.1:4534`. The container listens on all interfaces inside Docker.

## Supplementary metadata (0.6.0)

Use authenticated `POST /v1/metadata` with the same bearer key as lyrics. The service stores private JSON objects under `BACKUP_ROOT/metadata/`. Keep this directory when moving or pruning backups. Nothing is added to the music library. All clients with the same Bridge key share these records.

```json
{
  "language": "ja",
  "feature": "furigana",
  "schema": 1,
  "fingerprint": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
}
```

Omit `data` to look up a record. Include a JSON object in `data` to create it if absent. Responses contain `created` and `data` (null for a lookup miss). If another client saved first, the existing object is returned unchanged. The endpoint does not overwrite or delete records. A new generation can use a new schema version.

Language and feature are independent lowercase alphanumeric identifiers with optional internal hyphens, up to 48 characters each. Schema is a positive 32-bit integer. Fingerprint is a lowercase SHA-256 hex digest. The client defines its inputs and validates the response for each feature. Payloads are limited to 512 KiB of serialized data and 1 MiB per request. No server change is needed for another language or feature.

For Japanese Furigana v1, hash the UTF-8 bytes of `JSON.stringify([title, ...lyricLineTexts])` excluding timing. Store `{kana, lines}` where kana is the title reading and lines contains one array per lyric line. Each reading is `[start, end, hiragana]` with UTF-16 offsets and an exclusive end. Oto uses the local lyrics to reconstruct the display. Retiming or moving the file preserves the key.

## Audio Studio (0.5.0)

Disabled by default. Set `OTO_ENABLE_AUDIO=true` in the container environment and recreate the bridge to allow authenticated MP3 replacement. Use one writer and test with copies first. Keep the backup mount persistent, writable, separate from all music libraries and large enough for originals, intermediate audio and retained edits. The image includes FFmpeg. For native runs put ffmpeg on PATH. The same MP3 permission and ownership restrictions as emotion editing apply.

POST /v1/audio with the existing bearer key and relative path. Action `inspect` returns the current combined version, optional sidecar text and restore availability. Action `trim` requires that version and integer `startMs` and `endMs` for a single kept interval of at least one second. It stream-copies MP3 frames and keeps supported ID3 tags. A matching lowercase .lrc file is shifted, dropping line starts outside [start, end). If absent, optional `lyrics` supplies the original synced LRC. Only simple UTF-8 [mm:ss.xx] lines in timestamp order are supported. Do not use language-specific sidecars, multiple recordings sharing one lyric file or other competing lyric sources. Embedded lyrics, chapter frames, some tag variants and MP3s above 128 MiB are unsupported.

The inspect response advertises `lyricModes`. For trim, omit `lyricMode` or choose `shift` for the original behavior. Choose `preserve` to cut only the MP3 and leave the LRC byte-for-byte unchanged, or `detach` to back up and remove the matching LRC. Both allow zero overlapping cues and ignore supplied lyrics.

Action `restore` requires the current version. It restores the previous MP3 and sidecar, removing a sidecar created by the trim. Backups include an audio-*.json manifest with the relative recording path, MP3 and optional LRC filename. The bridge verifies both originals before writing. Each file is replaced separately with rollback on audio rename failure. A crash between replacements can require manual recovery. Stop other writers and use the matching manifest to recover both files if needed. Edits made later, including automatic tag writes, can invalidate one-click restore. Backups remain until manually removed. Navidrome must rescan to see the new duration or lyrics.
