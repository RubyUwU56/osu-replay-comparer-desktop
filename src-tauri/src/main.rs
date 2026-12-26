#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppSettings {
    osu_base_dir: String,
    osu_songs_dir: String,
    osu_skins_dir: String,
    osu_replays_dir: String,
    osu_client_id: String,
    osu_client_secret: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SkinListResponse {
    skins: Vec<String>,
    dirs: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DanserStatusResponse {
    exists: bool,
    danser_exe: String,
    settings: AppSettings,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct ReplayHits {
    count300: i16,
    count100: i16,
    count50: i16,
    count_geki: i16,
    count_katu: i16,
    count_miss: i16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplaySummary {
    player_name: String,
    file_name: String,
    file_path: String,
    mode: String,
    mode_index: u8,
    osu_version: String,
    beatmap_hash: String,
    replay_hash: String,
    timestamp_iso: String,
    timestamp_ticks: i64,
    total_score: i32,
    max_combo: i16,
    perfect: bool,
    mods: Vec<String>,
    mods_bitmask: i32,
    hits: ReplayHits,
    life_bar: Vec<serde_json::Value>,
    frames: Vec<serde_json::Value>,
    frame_count: usize,
    compressed_length: i32,
    seed: i32,
    online_score_id: i64,
    duration_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OsuProfile {
    username: String,
    avatar_url: String,
    country_code: String,
    global_rank: Option<u64>,
    country_rank: Option<u64>,
    pp: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DanserProgressPayload {
    slot: String,
    state: String,
    line: String,
    slot_percent: f64,
    has_percent: bool,
}

#[derive(Default)]
struct RenderRuntime {
    cancel_flag: Arc<AtomicBool>,
    child_pid: Option<u32>,
    slot_replays: [Option<String>; 2],
}

#[derive(Default)]
struct AppState {
    settings: Mutex<AppSettings>,
    runtime: Mutex<RenderRuntime>,
}

fn settings_file_path(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|dir| dir.join("settings.json"))
}

fn build_settings_from_base(base_dir: &str, existing: &AppSettings) -> AppSettings {
    let trimmed = base_dir.trim();
    if trimmed.is_empty() {
        return AppSettings {
            osu_client_id: existing.osu_client_id.clone(),
            osu_client_secret: existing.osu_client_secret.clone(),
            ..Default::default()
        };
    }
    let base = PathBuf::from(trimmed);
    AppSettings {
        osu_base_dir: base.to_string_lossy().to_string(),
        osu_songs_dir: base.join("Songs").to_string_lossy().to_string(),
        osu_skins_dir: base.join("Skins").to_string_lossy().to_string(),
        osu_replays_dir: base.join("Replays").to_string_lossy().to_string(),
        osu_client_id: existing.osu_client_id.clone(),
        osu_client_secret: existing.osu_client_secret.clone(),
    }
}

fn persist_settings(app: &tauri::AppHandle, settings: &AppSettings) {
    if let Some(path) = settings_file_path(app) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(raw) = serde_json::to_string_pretty(settings) {
            let _ = fs::write(path, raw);
        }
    }
}

/// The Mac app carries its own danser build in Resources/danser.
#[cfg(target_os = "macos")]
fn find_danser_exe(app: &tauri::AppHandle) -> PathBuf {
    let bundled = app
        .path()
        .resource_dir()
        .unwrap_or_default()
        .join("danser")
        .join("danser-cli");
    // Only in dev builds, so that no local path ends up in a release.
    #[cfg(debug_assertions)]
    {
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
        let dev = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mac-danser")
            .join(arch)
            .join("danser-cli");
        if !bundled.exists() && dev.exists() {
            return dev;
        }
    }
    bundled
}

/// danser must not write inside the app, that would break its signature.
#[cfg(target_os = "macos")]
fn mac_danser_data_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path().app_data_dir().ok().map(|d| d.join("danser"))
}

/// Settings passed to danser for one render: the user's osu! folders and where the video goes.
fn danser_patch(settings: &AppSettings, out_dir: &Path) -> String {
    let mut general = serde_json::Map::new();
    for (key, dir) in [
        ("OsuSongsDir", &settings.osu_songs_dir),
        ("OsuSkinsDir", &settings.osu_skins_dir),
        ("OsuReplaysDir", &settings.osu_replays_dir),
    ] {
        if !dir.is_empty() {
            general.insert(key.into(), dir.as_str().into());
        }
    }
    // The ffmpeg in the Mac app only has Apple's H.264 encoder, not libx264.
    #[cfg(target_os = "macos")]
    let recording = serde_json::json!({
        "OutputDir": out_dir,
        "Encoder": "h264_videotoolbox",
        "custom": { "CustomOptions": "-b:v 12M -allow_sw 1" },
        "PixelFormat": "nv12",
        "AudioCodec": "aac"
    });
    #[cfg(not(target_os = "macos"))]
    let recording = serde_json::json!({ "OutputDir": out_dir });
    serde_json::json!({ "General": general, "Recording": recording }).to_string()
}

/// Starts a program without opening a console window on Windows.
fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// The Linux packages are read-only, but danser writes next to itself. So the app carries it as an
/// archive and unpacks it into the user's data folder.
#[cfg(target_os = "linux")]
fn find_danser_exe(app: &tauri::AppHandle) -> PathBuf {
    let dir = app.path().app_data_dir().unwrap_or_default().join("danser");
    let archive = app
        .path()
        .resource_dir()
        .unwrap_or_default()
        .join("danser-linux.tar.gz");
    if let Err(e) = unpack_danser(&archive, &dir) {
        eprintln!("danser could not be unpacked: {e}");
    }
    dir.join("danser-cli")
}

/// Unpacks danser on the first start and after an update of the app.
#[cfg(target_os = "linux")]
fn unpack_danser(archive: &Path, dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let meta = fs::metadata(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let version = format!("{} {} {}", env!("CARGO_PKG_VERSION"), meta.len(), meta.mtime());
    let marker = dir.join(".unpacked");
    if fs::read_to_string(&marker).is_ok_and(|v| v == version) {
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let out = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    fs::write(&marker, version).map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn find_danser_exe(app: &tauri::AppHandle) -> PathBuf {
    // The installer puts danser next to the app.
    if let Ok(resources) = app.path().resource_dir() {
        // danser and ffmpeg cannot work with Windows' long path prefix.
        let resources = resources.to_string_lossy();
        let resources = Path::new(resources.strip_prefix(r"\\?\").unwrap_or(&resources));
        let bundled = resources.join("danser").join("danser-cli.exe");
        if bundled.exists() {
            return bundled;
        }
    }

    let candidates = [
        Some(PathBuf::from("danser/danser-cli.exe")),
        Some(PathBuf::from("danser/danser.exe")),
        Some(PathBuf::from("F:/osu-replay-desktop/danser/danser-cli.exe")),
        Some(PathBuf::from("F:/osu-replay-desktop/danser/danser.exe")),
        Some(PathBuf::from("src-tauri/binaries/danser-cli-x86_64-pc-windows-msvc.exe")),
        Some(PathBuf::from("src-tauri/binaries/danser-cli.exe")),
        app.path()
            .resource_dir()
            .ok()
            .map(|d| d.join("binaries").join("danser-cli-x86_64-pc-windows-msvc.exe")),
        app.path()
            .resource_dir()
            .ok()
            .map(|d| d.join("binaries").join("danser-cli.exe")),
    ];

    for c in candidates.into_iter().flatten() {
        if c.exists() {
            return c;
        }
    }

    for dir in ["danser", "F:/osu-replay-desktop/danser", "src-tauri/binaries"] {
        let p = Path::new(dir);
        if let Ok(entries) = fs::read_dir(p) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("exe"))
                    == Some(true)
                {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    if name.contains("danser") {
                        return path;
                    }
                }
            }
        }
    }

    PathBuf::from("danser/danser-cli.exe")
}

fn read_danser_log_tail(exe_dir: Option<&Path>) -> String {
    let Some(dir) = exe_dir else {
        return String::new();
    };
    let log_path = dir.join("danser.log");
    let Ok(raw) = fs::read_to_string(log_path) else {
        return String::new();
    };
    let mut lines: Vec<String> = raw.lines().rev().take(4).map(str::to_string).collect();
    lines.reverse();
    lines.join(" | ")
}

fn decode_mods(mask: i32) -> Vec<String> {
    let table = [
        (1 << 0, "NF"),
        (1 << 1, "EZ"),
        (1 << 3, "HD"),
        (1 << 4, "HR"),
        (1 << 5, "SD"),
        (1 << 6, "DT"),
        (1 << 7, "RX"),
        (1 << 8, "HT"),
        (1 << 9, "NC"),
        (1 << 10, "FL"),
        (1 << 12, "SO"),
        (1 << 14, "PF"),
    ];
    table
        .iter()
        .filter(|(bit, _)| (mask & bit) != 0)
        .map(|(_, label)| (*label).to_string())
        .collect()
}

struct OsrReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> OsrReader<'a> {
    fn read_byte(&mut self) -> Result<u8, String> {
        let b = *self.data.get(self.pos).ok_or("Unexpected EOF in .osr")?;
        self.pos += 1;
        Ok(b)
    }
    fn read_i16(&mut self) -> Result<i16, String> {
        let s = self.data.get(self.pos..self.pos + 2).ok_or("Unexpected EOF in .osr")?;
        self.pos += 2;
        Ok(i16::from_le_bytes([s[0], s[1]]))
    }
    fn read_i32(&mut self) -> Result<i32, String> {
        let s = self.data.get(self.pos..self.pos + 4).ok_or("Unexpected EOF in .osr")?;
        self.pos += 4;
        Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn read_i64(&mut self) -> Result<i64, String> {
        let s = self.data.get(self.pos..self.pos + 8).ok_or("Unexpected EOF in .osr")?;
        self.pos += 8;
        Ok(i64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
    }
    fn read_uleb128(&mut self) -> Result<usize, String> {
        let mut res = 0usize;
        let mut shift = 0;
        loop {
            let b = self.read_byte()?;
            res |= ((b & 0x7f) as usize) << shift;
            if (b & 0x80) == 0 {
                break;
            }
            shift += 7;
        }
        Ok(res)
    }
    fn read_osu_string(&mut self) -> Result<String, String> {
        let marker = self.read_byte()?;
        if marker == 0x00 {
            return Ok(String::new());
        }
        if marker != 0x0b {
            return Err("Invalid string marker in .osr".into());
        }
        let len = self.read_uleb128()?;
        let s = self.data.get(self.pos..self.pos + len).ok_or("Invalid string length")?;
        self.pos += len;
        Ok(String::from_utf8_lossy(s).to_string())
    }
}

fn parse_osr_file(path: &Path) -> Result<ReplaySummary, String> {
    let bytes = fs::read(path).map_err(|e| format!("Failed to read replay: {e}"))?;
    let mut r = OsrReader { data: &bytes, pos: 0 };
    let mode_index = r.read_byte()?;
    let osu_version = r.read_i32()?.to_string();
    let beatmap_hash = r.read_osu_string()?;
    let player_name = r.read_osu_string()?;
    let replay_hash = r.read_osu_string()?;
    let count300 = r.read_i16()?;
    let count100 = r.read_i16()?;
    let count50 = r.read_i16()?;
    let count_geki = r.read_i16()?;
    let count_katu = r.read_i16()?;
    let count_miss = r.read_i16()?;
    let total_score = r.read_i32()?;
    let max_combo = r.read_i16()?;
    let perfect = r.read_byte()? != 0;
    let mods_bitmask = r.read_i32()?;
    let _life_bar_raw = r.read_osu_string()?;
    let timestamp_ticks = r.read_i64()?;
    let compressed_length = r.read_i32()?;
    let online_score_id = if r.pos + 8 <= bytes.len() {
        r.read_i64().unwrap_or(0)
    } else {
        0
    };

    let mode = match mode_index {
        0 => "osu!standard",
        1 => "osu!taiko",
        2 => "osu!catch",
        3 => "osu!mania",
        _ => "unknown",
    }
    .to_string();

    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    Ok(ReplaySummary {
        player_name,
        file_name,
        file_path: path.to_string_lossy().to_string(),
        mode,
        mode_index,
        osu_version,
        beatmap_hash,
        replay_hash,
        timestamp_iso: String::new(),
        timestamp_ticks,
        total_score,
        max_combo,
        perfect,
        mods: decode_mods(mods_bitmask),
        mods_bitmask,
        hits: ReplayHits {
            count300,
            count100,
            count50,
            count_geki,
            count_katu,
            count_miss,
        },
        life_bar: Vec::new(),
        frames: Vec::new(),
        frame_count: 0,
        compressed_length,
        seed: 0,
        online_score_id,
        duration_ms: 0.0,
    })
}

#[tauri::command]
fn get_danser_status(app: tauri::AppHandle, state: State<'_, AppState>) -> DanserStatusResponse {
    let settings = state.settings.lock().unwrap().clone();
    let exe_path = find_danser_exe(&app);
    DanserStatusResponse {
        exists: exe_path.exists(),
        danser_exe: exe_path.to_string_lossy().to_string(),
        settings,
    }
}

#[tauri::command]
fn set_osu_base_dir(app: tauri::AppHandle, state: State<'_, AppState>, path: String) -> AppSettings {
    let mut guard = state.settings.lock().unwrap();
    let updated = build_settings_from_base(&path, &guard);
    *guard = updated.clone();
    persist_settings(&app, &updated);
    updated
}

#[tauri::command]
fn pick_folder(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key: Option<String>,
) -> Result<AppSettings, String> {
    let picked = app.dialog().file().blocking_pick_folder();
    let mut guard = state.settings.lock().unwrap();
    if let Some(folder) = picked {
        let path_str = folder.to_string();
        if key.as_deref() == Some("osuBaseDir") || key.is_none() {
            let updated = build_settings_from_base(&path_str, &guard);
            *guard = updated.clone();
            persist_settings(&app, &updated);
            return Ok(updated);
        }
    }
    Ok(guard.clone())
}

#[tauri::command]
fn list_skins(state: State<'_, AppState>) -> SkinListResponse {
    let settings = state.settings.lock().unwrap().clone();
    let mut skins = vec!["default".to_string()];
    let mut dirs = Vec::new();
    if !settings.osu_skins_dir.is_empty() {
        let skin_dir = PathBuf::from(&settings.osu_skins_dir);
        if skin_dir.is_dir() {
            dirs.push(settings.osu_skins_dir.clone());
            if let Ok(entries) = fs::read_dir(&skin_dir) {
                for entry in entries.flatten() {
                    if entry.path().is_dir() {
                        if let Some(name) = entry.file_name().to_str() {
                            if name != "default" {
                                skins.push(name.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    SkinListResponse { skins, dirs }
}

#[tauri::command]
fn pick_and_parse_replay(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    slot: Option<String>,
) -> Result<Option<ReplaySummary>, String> {
    let replays_dir = state.settings.lock().unwrap().osu_replays_dir.clone();
    let mut builder = app.dialog().file().add_filter("osu! Replay", &["osr"]);
    if !replays_dir.is_empty() && Path::new(&replays_dir).is_dir() {
        builder = builder.set_directory(&replays_dir);
    }
    let Some(file) = builder.blocking_pick_file() else {
        return Ok(None);
    };
    let path = file.into_path().map_err(|e| format!("Invalid replay path: {e}"))?;
    let summary = parse_osr_file(&path)?;

    let slot_idx = if slot.as_deref() == Some("B") { 1 } else { 0 };
    state.runtime.lock().unwrap().slot_replays[slot_idx] = Some(summary.file_path.clone());

    Ok(Some(summary))
}

#[tauri::command]
fn pick_avatar(app: tauri::AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
        .blocking_pick_file()
        .and_then(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
fn get_osu_api_config(state: State<'_, AppState>) -> serde_json::Value {
    let s = state.settings.lock().unwrap();
    serde_json::json!({
        "clientId": s.osu_client_id,
        "hasSecret": !s.osu_client_secret.is_empty()
    })
}

#[tauri::command]
fn save_osu_api_config(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    client_id: String,
    client_secret: String,
) -> serde_json::Value {
    let mut s = state.settings.lock().unwrap();
    s.osu_client_id = client_id;
    if !client_secret.is_empty() {
        s.osu_client_secret = client_secret;
    }
    let has_secret = !s.osu_client_secret.is_empty();
    persist_settings(&app, &s);
    serde_json::json!({ "ok": true, "hasSecret": has_secret })
}

#[tauri::command]
async fn fetch_osu_profile(
    state: State<'_, AppState>,
    username: String,
) -> Result<serde_json::Value, String> {
    let (client_id, client_secret) = {
        let s = state.settings.lock().unwrap();
        (s.osu_client_id.clone(), s.osu_client_secret.clone())
    };
    if client_id.trim().is_empty() || client_secret.trim().is_empty() {
        return Ok(serde_json::json!({
            "ok": false,
            "error": "osu! API v2 Client ID / Secret fehlt."
        }));
    }

    let client = reqwest::Client::new();
    let token_res: serde_json::Value = client
        .post("https://osu.ppy.sh/oauth/token")
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("grant_type", "client_credentials"),
            ("scope", "public"),
        ])
        .send()
        .await
        .map_err(|e| format!("Token request failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Token parse failed: {e}"))?;

    let Some(token) = token_res.get("access_token").and_then(|v| v.as_str()) else {
        return Ok(serde_json::json!({
            "ok": false,
            "error": "osu! OAuth Token fehlgeschlagen."
        }));
    };

    let encoded_user = username.trim().replace(' ', "%20");
    let url = format!("https://osu.ppy.sh/api/v2/users/{encoded_user}/osu?key=username");
    let user_res: serde_json::Value = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| format!("User request failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("User parse failed: {e}"))?;

    let Some(uname) = user_res.get("username").and_then(|v| v.as_str()) else {
        return Ok(serde_json::json!({
            "ok": false,
            "error": format!("Spieler '{username}' nicht gefunden.")
        }));
    };

    let stats = user_res.get("statistics");
    let profile = OsuProfile {
        username: uname.to_string(),
        avatar_url: user_res
            .get("avatar_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        country_code: user_res
            .get("country_code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        global_rank: stats.and_then(|s| s.get("global_rank")).and_then(|v| v.as_u64()),
        country_rank: stats.and_then(|s| s.get("country_rank")).and_then(|v| v.as_u64()),
        pp: stats.and_then(|s| s.get("pp")).and_then(|v| v.as_f64()),
    };

    Ok(serde_json::json!({ "ok": true, "profile": profile }))
}

fn execute_danser_slot_blocking(
    app: &tauri::AppHandle,
    state: &AppState,
    slot: &str,
    force: bool,
    skin: &str,
) -> serde_json::Value {
    let slot_idx = if slot == "B" { 1 } else { 0 };
    let (replay_path, cancel_flag) = {
        let rt = state.runtime.lock().unwrap();
        let flag = rt.cancel_flag.clone();
        flag.store(false, Ordering::SeqCst);
        (rt.slot_replays[slot_idx].clone(), flag)
    };

    let Some(replay) = replay_path else {
        return serde_json::json!({
            "ok": false,
            "error": format!("Kein .osr-Replay für Slot {slot} geladen.")
        });
    };

    let exe = find_danser_exe(app);
    if !exe.exists() {
        return serde_json::json!({
            "ok": false,
            "error": format!("danser nicht gefunden unter: {}", exe.display())
        });
    }

    let out_dir = app
        .path()
        .app_cache_dir()
        .unwrap_or_else(|_| PathBuf::from("renders"))
        .join("renders");
    let _ = fs::create_dir_all(&out_dir);
    let out_name = format!("replay_{slot}");
    let out_file = out_dir.join(format!("{out_name}.mp4"));

    if out_file.exists() && !force {
        let _ = app.emit(
            "danser-progress",
            DanserProgressPayload {
                slot: slot.to_string(),
                state: "done".into(),
                line: "Cached render loaded".into(),
                slot_percent: 100.0,
                has_percent: true,
            },
        );
        return serde_json::json!({
            "ok": true,
            "cached": true,
            "videoPath": out_file.to_string_lossy().to_string()
        });
    }

    let _ = app.emit(
        "danser-progress",
        DanserProgressPayload {
            slot: slot.to_string(),
            state: "starting".into(),
            line: format!("Starting {} ...", exe.display()),
            slot_percent: 1.0,
            has_percent: true,
        },
    );

    let mut cmd = hidden_command(&exe);
    cmd.arg("-replay")
        .arg(&replay)
        .arg("-record")
        .arg("-noupdatecheck")
        .arg("-nodbcheck")
        .arg("-preciseprogress")
        .arg("-out")
        .arg(&out_name)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if !skin.trim().is_empty() && skin != "default" {
        cmd.arg("-skin").arg(skin);
    }

    let exe_dir = exe.parent();
    if let Some(parent) = exe_dir {
        if parent.exists() {
            cmd.current_dir(parent);
        }
    }

    let settings = state.settings.lock().unwrap().clone();
    cmd.arg("-sPatch").arg(danser_patch(&settings, &out_dir));

    // danser's ffmpeg needs the libraries next to it. This also keeps the AppImage's own ones out.
    #[cfg(target_os = "linux")]
    if let Some(dir) = exe_dir {
        cmd.env("LD_LIBRARY_PATH", dir.join("ffmpeg").join("lib"));
    }

    #[cfg(target_os = "macos")]
    let mac_data_dir = mac_danser_data_dir(app);
    #[cfg(target_os = "macos")]
    let exe_dir = {
        if let Some(data) = &mac_data_dir {
            let _ = fs::create_dir_all(data);
            cmd.env("DANSER_DATA_DIR", data);
        }
        // danser.log is written to the data folder
        mac_data_dir.as_deref()
    };

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "error": format!("danser Start fehlgeschlagen: {e}")
            });
        }
    };

    {
        let mut rt = state.runtime.lock().unwrap();
        rt.child_pid = Some(child.id());
    }

    let collected_lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let err_lines = collected_lines.clone();
    let app_err = app.clone();
    let slot_err = slot.to_string();
    let stderr_thread = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                err_lines.lock().unwrap().push(line.clone());
                let _ = app_err.emit(
                    "danser-progress",
                    DanserProgressPayload {
                        slot: slot_err.clone(),
                        state: "stderr".into(),
                        line,
                        slot_percent: 0.0,
                        has_percent: false,
                    },
                );
            }
        })
    });

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if cancel_flag.load(Ordering::SeqCst) {
                let _ = child.kill();
                return serde_json::json!({ "ok": false, "error": "Render abgebrochen." });
            }
            collected_lines.lock().unwrap().push(line.clone());
            let _ = app.emit(
                "danser-progress",
                DanserProgressPayload {
                    slot: slot.to_string(),
                    state: "running".into(),
                    line,
                    slot_percent: 0.0,
                    has_percent: false,
                },
            );
        }
    }

    let status = child.wait();
    if let Some(t) = stderr_thread {
        let _ = t.join();
    }
    {
        let mut rt = state.runtime.lock().unwrap();
        rt.child_pid = None;
    }

    if cancel_flag.load(Ordering::SeqCst) {
        return serde_json::json!({ "ok": false, "error": "Render abgebrochen." });
    }

    match status {
        Ok(st) if st.success() => {
            let _ = app.emit(
                "danser-progress",
                DanserProgressPayload {
                    slot: slot.to_string(),
                    state: "done".into(),
                    line: "Render completed".into(),
                    slot_percent: 100.0,
                    has_percent: true,
                },
            );
            serde_json::json!({
                "ok": true,
                "cached": false,
                "videoPath": out_file.to_string_lossy().to_string()
            })
        }
        Ok(st) => {
            let log_tail = read_danser_log_tail(exe_dir);
            let tail = if !log_tail.is_empty() {
                log_tail
            } else {
                let mut lines: Vec<String> = collected_lines
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .take(3)
                    .cloned()
                    .collect();
                lines.reverse();
                lines.join(" | ")
            };
            serde_json::json!({
                "ok": false,
                "error": if tail.is_empty() {
                    format!("danser beendet mit Code: {st}")
                } else {
                    format!("danser beendet mit Code {st}: {tail}")
                }
            })
        }
        Err(e) => serde_json::json!({
            "ok": false,
            "error": format!("Fehler beim Warten auf danser: {e}")
        }),
    }
}

#[tauri::command]
async fn render_slot(
    app: tauri::AppHandle,
    slot: String,
    force: bool,
    skin: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        execute_danser_slot_blocking(&app, &state, &slot, force, &skin)
    })
    .await
    .map_err(|e| format!("Render-Task abgestürzt: {e}"))
}

#[tauri::command]
async fn render_queue(
    app: tauri::AppHandle,
    force: bool,
    skin_a: String,
    skin_b: String,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let res_a = execute_danser_slot_blocking(&app, &state, "A", force, &skin_a);
        let video_a = res_a.get("videoPath").and_then(|v| v.as_str()).map(String::from);
        if !res_a.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            return serde_json::json!({
                "ok": false,
                "videoA": video_a,
                "error": res_a.get("error").cloned().unwrap_or(serde_json::json!("Slot A fehlgeschlagen"))
            });
        }

        let res_b = execute_danser_slot_blocking(&app, &state, "B", force, &skin_b);
        let video_b = res_b.get("videoPath").and_then(|v| v.as_str()).map(String::from);
        if !res_b.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            return serde_json::json!({
                "ok": false,
                "videoA": video_a,
                "videoB": video_b,
                "error": res_b.get("error").cloned().unwrap_or(serde_json::json!("Slot B fehlgeschlagen"))
            });
        }

        serde_json::json!({
            "ok": true,
            "videoA": video_a,
            "videoB": video_b
        })
    })
    .await
    .map_err(|e| format!("Queue-Task abgestürzt: {e}"))
}

#[tauri::command]
fn cancel_render(state: State<'_, AppState>) -> serde_json::Value {
    let pid = {
        let mut rt = state.runtime.lock().unwrap();
        rt.cancel_flag.store(true, Ordering::SeqCst);
        rt.child_pid.take()
    };
    if let Some(id) = pid {
        #[cfg(windows)]
        let _ = hidden_command("taskkill")
            .args(["/PID", &id.to_string(), "/F", "/T"])
            .output();
        #[cfg(not(windows))]
        let _ = hidden_command("/bin/kill")
            .args(["-KILL", &id.to_string()])
            .output();
    }
    serde_json::json!({ "ok": true })
}

#[tauri::command]
fn set_dual_fullscreen(window: tauri::Window, enabled: bool) -> Result<(), String> {
    window
        .set_decorations(!enabled)
        .map_err(|e| e.to_string())?;
    window
        .set_fullscreen(enabled)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(|app| {
            if let Some(path) = settings_file_path(app.handle()) {
                if let Ok(raw) = fs::read_to_string(path) {
                    if let Ok(loaded) = serde_json::from_str::<AppSettings>(&raw) {
                        let st = app.state::<AppState>();
                        *st.settings.lock().unwrap() = loaded;
                    }
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_danser_status,
            set_osu_base_dir,
            pick_folder,
            list_skins,
            pick_and_parse_replay,
            pick_avatar,
            get_osu_api_config,
            save_osu_api_config,
            fetch_osu_profile,
            render_slot,
            render_queue,
            cancel_render
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}