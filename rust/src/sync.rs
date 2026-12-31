// Tailnet 内同期 (src/sync.js 相当): selfmark と同じ片方向ミラー方式。
// 設定ファイルはワークスペース外 (/opt/shoppinglist-data/sync-config.json) に保存する。

use crate::{
    chmod, export_data, json_response, local_stamp, parse_body, replace_all_data,
    Shared,
};
use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::Response,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const ROLE_SOURCE: &str = "source";
const ROLE_DEST: &str = "destination";
const DEFAULT_PORT: u16 = 3368;

#[derive(Clone)]
struct SyncConfig {
    role: String,
    peer: String,
    peer_name: String,
    sync_time: String,
    last_sync: String,
    last_result: String,
}

impl Default for SyncConfig {
    fn default() -> Self {
        SyncConfig {
            role: ROLE_SOURCE.to_string(),
            peer: String::new(),
            peer_name: String::new(),
            sync_time: "03:00".to_string(),
            last_sync: String::new(),
            last_result: String::new(),
        }
    }
}

impl SyncConfig {
    fn to_json(&self) -> Value {
        json!({
            "role": self.role,
            "peer": self.peer,
            "peer_name": self.peer_name,
            "sync_time": self.sync_time,
            "last_sync": self.last_sync,
            "last_result": self.last_result,
        })
    }
}

fn config_file(data_dir: &Path) -> PathBuf {
    data_dir.join("sync-config.json")
}

fn is_time_pattern(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() != 5 || b[2] != b':' {
        return false;
    }
    let hour = &text[0..2];
    let minute = &text[3..5];
    matches!(hour.parse::<u32>(), Ok(h) if h <= 23)
        && matches!(minute.parse::<u32>(), Ok(m) if m <= 59)
        && hour.chars().all(|c| c.is_ascii_digit())
        && minute.chars().all(|c| c.is_ascii_digit())
}

fn read_config(data_dir: &Path) -> SyncConfig {
    let mut config = SyncConfig::default();
    if let Ok(text) = std::fs::read_to_string(config_file(data_dir)) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
            if let Some(obj) = parsed.as_object() {
                let get = |key: &str| {
                    obj.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
                };
                if let Some(v) = get("role") {
                    config.role = v;
                }
                if let Some(v) = get("peer") {
                    config.peer = v;
                }
                if let Some(v) = get("peer_name") {
                    config.peer_name = v;
                }
                if let Some(v) = get("sync_time") {
                    config.sync_time = v;
                }
                if let Some(v) = get("last_sync") {
                    config.last_sync = v;
                }
                if let Some(v) = get("last_result") {
                    config.last_result = v;
                }
            }
        }
    }
    if config.role != ROLE_SOURCE && config.role != ROLE_DEST {
        config.role = ROLE_SOURCE.to_string();
    }
    if !is_time_pattern(&config.sync_time) {
        config.sync_time = "03:00".to_string();
    }
    config
}

fn write_config(data_dir: &Path, config: &SyncConfig) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    chmod(data_dir, 0o700);
    let file = config_file(data_dir);
    let temp = data_dir.join(format!("sync-config.json.{}.tmp", std::process::id()));
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&config.to_json()).unwrap_or_else(|_| "{}".to_string())
    );
    std::fs::write(&temp, text).map_err(|e| e.to_string())?;
    chmod(&temp, 0o600);
    std::fs::rename(&temp, &file).map_err(|e| e.to_string())?;
    Ok(())
}

fn mark_result(data_dir: &Path, ok: bool, message: &str) {
    let mut config = read_config(data_dir);
    if ok {
        config.last_sync = local_stamp();
    }
    config.last_result = message.chars().take(300).collect();
    let _ = write_config(data_dir, &config);
}

/* ---------- Tailnet のピア一覧 ---------- */

fn self_port() -> u16 {
    std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|p| *p > 0 && *p <= 65535)
        .map(|p| p as u16)
        .unwrap_or(DEFAULT_PORT)
}

async fn tailscale_status() -> Option<Value> {
    let child = tokio::process::Command::new("tailscale")
        .args(["status", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&output.stdout).ok()?;
    if parsed.is_object() {
        Some(parsed)
    } else {
        None
    }
}

fn clean_dns(value: Option<&Value>) -> String {
    let text = value.and_then(|v| v.as_str()).unwrap_or("");
    text.strip_suffix('.').unwrap_or(text).to_string()
}

#[allow(dead_code)]
struct SelfInfo {
    dns: String,
    name: String,
    url: String,
}

async fn get_self_info() -> SelfInfo {
    let status = tailscale_status().await;
    let self_obj = status
        .as_ref()
        .and_then(|s| s.get("Self"))
        .cloned()
        .unwrap_or(Value::Null);
    let dns = clean_dns(self_obj.get("DNSName"));
    let name = self_obj
        .get("HostName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let url = if dns.is_empty() {
        String::new()
    } else {
        format!("https://{}:{}", dns, self_port())
    };
    SelfInfo { dns, name, url }
}

async fn get_peer_list() -> Vec<Value> {
    let status = match tailscale_status().await {
        Some(s) => s,
        None => return Vec::new(),
    };
    let self_dns = clean_dns(status.get("Self").and_then(|s| s.get("DNSName")));
    let port = self_port();
    let mut result: Vec<Value> = Vec::new();
    if let Some(peers) = status.get("Peer").and_then(|v| v.as_object()) {
        for peer in peers.values() {
            if !peer.is_object() {
                continue;
            }
            let dns = clean_dns(peer.get("DNSName"));
            if dns.is_empty() || dns == self_dns {
                continue;
            }
            let name = peer
                .get("HostName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&dns)
                .to_string();
            let ip = peer
                .get("TailscaleIPs")
                .and_then(|v| v.as_array())
                .and_then(|items| items.first())
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let online = peer.get("Online").and_then(|v| v.as_bool()).unwrap_or(false);
            result.push(json!({
                "name": name,
                "dns": dns,
                "url": format!("https://{}:{}", dns, port),
                "ip": ip,
                "online": online,
            }));
        }
    }
    result.sort_by(|a, b| {
        let a_online = a["online"].as_bool().unwrap_or(false);
        let b_online = b["online"].as_bool().unwrap_or(false);
        if a_online != b_online {
            return if a_online {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
        a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or(""))
    });
    result
}

/* ---------- HTTP (Tailnet の自己署名証明書を許容) ---------- */

async fn http_json(
    url: &str,
    method: &str,
    body: Option<&Value>,
    timeout_ms: u64,
) -> Result<Value, String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "URL が不正です".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("URL は http(s) で指定してください".to_string());
    }
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|e| e.to_string())?;
    let mut request = match method {
        "POST" => client.post(parsed),
        _ => client.get(parsed),
    };
    request = request
        .header(reqwest::header::USER_AGENT, "shoppinglist-sync")
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_string(body).unwrap_or_else(|_| "{}".to_string()));
    }
    let response = request.send().await.map_err(|e| {
        if e.is_timeout() {
            "タイムアウトしました".to_string()
        } else if e.is_connect() {
            "接続に失敗しました".to_string()
        } else {
            "通信に失敗しました".to_string()
        }
    })?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|_| "応答の取得に失敗しました".to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    if text.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&text).map_err(|_| "JSON 応答を取得できませんでした".to_string())
}

fn is_valid_peer_url(value: &str) -> bool {
    if value.is_empty() || value.len() > 500 {
        return false;
    }
    match reqwest::Url::parse(value) {
        Ok(url) => {
            (url.scheme() == "http" || url.scheme() == "https") && url.host_str().is_some()
        }
        Err(_) => false,
    }
}

fn endpoint(peer_url: &str, name: &str) -> String {
    format!("{}/api/sync/{}", peer_url.trim_end_matches('/'), name)
}

fn body_string(body: &Value, key: &str) -> String {
    body.get(key)
        .map(|v| crate::js_string(Some(v)))
        .unwrap_or_default()
}

/* ---------- 設定の保存・役割連動 ---------- */

async fn save_config(state: &Shared, body: &Value) -> Result<Value, String> {
    let role = body_string(body, "role");
    let peer = body_string(body, "peer").trim().to_string();
    let peer_name: String = body_string(body, "peer_name")
        .trim()
        .chars()
        .take(100)
        .collect();
    let sync_time = body_string(body, "sync_time").trim().to_string();
    if role != ROLE_SOURCE && role != ROLE_DEST {
        return Err("同期元・同期先のいずれかを指定してください".to_string());
    }
    if !peer.is_empty() && !is_valid_peer_url(&peer) {
        return Err("同期相手の URL が不正です".to_string());
    }
    if !is_time_pattern(&sync_time) {
        return Err("同期時刻は HH:MM 形式で指定してください".to_string());
    }

    let mut config = read_config(&state.data_dir);
    let old_time = config.sync_time.clone();
    config.role = role;
    config.peer = peer;
    config.peer_name = peer_name;
    config.sync_time = sync_time;
    if config.sync_time != old_time {
        config.last_sync = String::new();
        config.last_result =
            "同期時刻を変更したため、当日の同期済みフラグをリセットしました".to_string();
    }
    write_config(&state.data_dir, &config)?;

    let mut peer_notified = false;
    let mut peer_message = String::new();
    let notify_peer = body.get("notify_peer") != Some(&Value::Bool(false));
    if !config.peer.is_empty() && notify_peer {
        let opposite = if config.role == ROLE_SOURCE { ROLE_DEST } else { ROLE_SOURCE };
        let self_info = get_self_info().await;
        let payload = json!({
            "role": opposite,
            "peer_url": self_info.url,
            "peer_name": self_info.name,
            "sync_time": config.sync_time,
        });
        match http_json(&endpoint(&config.peer, "role"), "POST", Some(&payload), 10000).await {
            Ok(_) => {
                peer_notified = true;
                peer_message = format!(
                    "相手側を「{}」に切り替え、同期時刻（{}）を共有しました",
                    if opposite == ROLE_DEST { "同期先" } else { "同期元" },
                    config.sync_time
                );
            }
            Err(e) => {
                peer_message = format!(
                    "相手側への通知に失敗しました（相手も最新版に更新してください）: {}",
                    e
                );
            }
        }
    }
    Ok(json!({
        "peer_notified": peer_notified,
        "peer_message": peer_message,
        "config": read_config(&state.data_dir).to_json(),
    }))
}

fn apply_peer_role(state: &Shared, body: &Value) -> Result<Value, String> {
    let role = body_string(body, "role");
    if role != ROLE_SOURCE && role != ROLE_DEST {
        return Err("役割が不正です".to_string());
    }
    let peer_url = body_string(body, "peer_url").trim().to_string();
    if !peer_url.is_empty() && !is_valid_peer_url(&peer_url) {
        return Err("peer_url が不正です".to_string());
    }
    let mut config = read_config(&state.data_dir);
    let old_time = config.sync_time.clone();
    config.role = role;
    if !peer_url.is_empty() {
        config.peer = peer_url;
        config.peer_name = body_string(body, "peer_name")
            .trim()
            .chars()
            .take(100)
            .collect();
    }
    let sync_time = body_string(body, "sync_time").trim().to_string();
    if is_time_pattern(&sync_time) {
        config.sync_time = sync_time;
        if config.sync_time != old_time {
            config.last_sync = String::new();
            config.last_result =
                "同期時刻を変更したため、当日の同期済みフラグをリセットしました".to_string();
        }
    }
    write_config(&state.data_dir, &config)?;
    Ok(json!({ "role": config.role, "sync_time": config.sync_time }))
}

async fn stop_sync(state: &Shared, body: &Value) -> Result<Value, String> {
    let mut config = read_config(&state.data_dir);
    let old_peer = config.peer.clone();
    config.peer = String::new();
    config.peer_name = String::new();
    config.last_result = format!("同期を停止しました（{}）", local_stamp());
    write_config(&state.data_dir, &config)?;

    let mut peer_notified = false;
    let mut peer_message = String::new();
    let notify_peer = body.get("notify_peer") != Some(&Value::Bool(false));
    if !old_peer.is_empty() && notify_peer {
        let self_info = get_self_info().await;
        let payload = json!({ "peer_url": self_info.url });
        match http_json(&endpoint(&old_peer, "unlink"), "POST", Some(&payload), 10000).await {
            Ok(result) => {
                peer_notified =
                    result.get("unlinked").and_then(|v| v.as_bool()).unwrap_or(false);
                peer_message = if peer_notified {
                    "相手側の同期設定も解除しました".to_string()
                } else {
                    "相手側への通知は届きましたが、相手の相手指定は既に外れていました".to_string()
                };
            }
            Err(e) => {
                peer_message =
                    format!("相手側への通知に失敗しました（相手側でも停止してください）: {}", e);
            }
        }
    }
    Ok(json!({
        "peer_notified": peer_notified,
        "peer_message": peer_message,
        "config": read_config(&state.data_dir).to_json(),
    }))
}

fn unlink(state: &Shared, body: &Value) -> Value {
    let peer_url = body_string(body, "peer_url")
        .trim()
        .trim_end_matches('/')
        .to_string();
    let mut config = read_config(&state.data_dir);
    let mut unlinked = false;
    if !peer_url.is_empty() && config.peer.trim_end_matches('/') == peer_url {
        config.peer = String::new();
        config.peer_name = String::new();
        config.last_result = "相手側で同期が停止されたため、相手指定を解除しました".to_string();
        let _ = write_config(&state.data_dir, &config);
        unlinked = true;
    }
    json!({ "unlinked": unlinked })
}

/* ---------- バンドルの送受信 ---------- */

fn build_bundle(state: &Shared) -> Value {
    let data = {
        let conn = state.db.lock().unwrap();
        export_data(&conn)
    };
    json!({
        "version": 1,
        "exported_at": local_stamp(),
        "data": { "purchases": data["purchases"], "stores": data["stores"] },
    })
}

fn apply_bundle(state: &Shared, bundle: &Value) -> Result<(), String> {
    if !bundle.is_object() {
        return Err("不正な同期データです".to_string());
    }
    let data = bundle.get("data");
    let valid = data
        .map(|d| d.is_object() && d.get("purchases").map(|p| p.is_array()).unwrap_or(false))
        .unwrap_or(false);
    if !valid {
        return Err("不正な同期データです".to_string());
    }
    let data = data.unwrap().clone();
    let mut conn = state.db.lock().unwrap();
    replace_all_data(&mut conn, &data).map(|_| ())
}

async fn push(state: &Shared, peer_url: &str) -> Result<String, String> {
    if !is_valid_peer_url(peer_url) {
        return Err("同期先が未設定です".to_string());
    }
    let bundle = build_bundle(state);
    let exported_at = bundle["exported_at"].as_str().unwrap_or("").to_string();
    http_json(&endpoint(peer_url, "import"), "POST", Some(&bundle), 60000)
        .await
        .map_err(|e| format!("送信に失敗しました: {}", e))?;
    mark_result(
        &state.data_dir,
        true,
        &format!("同期しました（送信・{}）", exported_at),
    );
    Ok(exported_at)
}

async fn pull(state: &Shared, peer_url: &str) -> Result<String, String> {
    if !is_valid_peer_url(peer_url) {
        return Err("同期元が未設定です".to_string());
    }
    let bundle = http_json(&endpoint(peer_url, "export"), "GET", None, 60000)
        .await
        .map_err(|e| format!("取得に失敗しました: {}", e))?;
    apply_bundle(state, &bundle)?;
    let exported_at = bundle
        .get("exported_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    mark_result(
        &state.data_dir,
        true,
        &format!("同期しました（受信・{}）", exported_at),
    );
    Ok(exported_at)
}

fn try_acquire_sync(state: &Shared) -> bool {
    let mut running = state.sync_running.lock().unwrap();
    if *running {
        false
    } else {
        *running = true;
        true
    }
}

fn release_sync(state: &Shared) {
    *state.sync_running.lock().unwrap() = false;
}

async fn run_now(state: &Shared) -> Result<Value, String> {
    let config = read_config(&state.data_dir);
    if config.peer.is_empty() {
        return Err("同期相手が未設定です。先に相手を選択して保存してください".to_string());
    }
    if !try_acquire_sync(state) {
        return Err("同期を実行中です。しばらく待ってください".to_string());
    }
    let result = async {
        if config.role == ROLE_SOURCE {
            let at = push(state, &config.peer).await?;
            Ok(json!({
                "ok": true,
                "direction": "push",
                "message": format!("同期先へ送信しました（{}）", at),
            }))
        } else if config.role == ROLE_DEST {
            let at = pull(state, &config.peer).await?;
            Ok(json!({
                "ok": true,
                "direction": "pull",
                "message": format!("同期元から取得しました（{}）", at),
            }))
        } else {
            Err("役割が不正です".to_string())
        }
    }
    .await;
    if let Err(e) = &result {
        mark_result(&state.data_dir, false, &format!("手動同期に失敗しました: {}", e));
    }
    release_sync(state);
    result
}

/* ---------- 自動同期 ---------- */

async fn scheduler_tick(state: &Shared) -> bool {
    let config = read_config(&state.data_dir);
    if config.peer.is_empty() || !is_valid_peer_url(&config.peer) {
        return false;
    }
    let stamp = local_stamp();
    let current_time = &stamp[11..16];
    if current_time < config.sync_time.as_str() {
        return false;
    }
    let last_date: String = config.last_sync.chars().take(10).collect();
    if last_date == stamp[0..10] {
        return false;
    }
    if !try_acquire_sync(state) {
        return false;
    }
    let result = if config.role == ROLE_SOURCE {
        push(state, &config.peer).await.map(|_| ())
    } else if config.role == ROLE_DEST {
        pull(state, &config.peer).await.map(|_| ())
    } else {
        release_sync(state);
        return false;
    };
    let ok = match result {
        Ok(_) => true,
        Err(e) => {
            mark_result(&state.data_dir, false, &format!("自動同期に失敗しました: {}", e));
            false
        }
    };
    release_sync(state);
    ok
}

pub fn start_scheduler(state: Shared) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            scheduler_tick(&state).await;
        }
    });
}

/* ---------- ルートハンドラ ---------- */

pub async fn get_config(State(state): State<Shared>) -> Response {
    json_response(StatusCode::OK, read_config(&state.data_dir).to_json())
}

pub async fn post_config(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    match save_config(&state, &body).await {
        Ok(result) => {
            let mut merged = serde_json::Map::new();
            merged.insert("ok".to_string(), json!(true));
            if let Value::Object(map) = result {
                for (k, v) in map {
                    merged.insert(k, v);
                }
            }
            json_response(StatusCode::OK, Value::Object(merged))
        }
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "ok": false, "error": e }),
        ),
    }
}

pub async fn post_role(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    match apply_peer_role(&state, &body) {
        Ok(result) => {
            let mut merged = serde_json::Map::new();
            merged.insert("ok".to_string(), json!(true));
            if let Value::Object(map) = result {
                for (k, v) in map {
                    merged.insert(k, v);
                }
            }
            json_response(StatusCode::OK, Value::Object(merged))
        }
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "ok": false, "error": e }),
        ),
    }
}

pub async fn get_peers() -> Response {
    let (peers, self_info) = tokio::join!(get_peer_list(), get_self_info());
    json_response(
        StatusCode::OK,
        json!({
            "peers": peers,
            "self_url": self_info.url,
            "self_name": self_info.name,
        }),
    )
}

pub async fn get_export(State(state): State<Shared>) -> Response {
    json_response(StatusCode::OK, build_bundle(&state))
}

pub async fn post_import(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    match apply_bundle(&state, &body) {
        Ok(_) => json_response(StatusCode::OK, json!({ "ok": true })),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "ok": false, "error": e }),
        ),
    }
}

pub async fn post_run(State(state): State<Shared>) -> Response {
    match run_now(&state).await {
        Ok(result) => json_response(StatusCode::OK, result),
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "ok": false, "error": e }),
        ),
    }
}

pub async fn post_stop(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    match stop_sync(&state, &body).await {
        Ok(result) => {
            let mut merged = serde_json::Map::new();
            merged.insert("ok".to_string(), json!(true));
            if let Value::Object(map) = result {
                for (k, v) in map {
                    merged.insert(k, v);
                }
            }
            json_response(StatusCode::OK, Value::Object(merged))
        }
        Err(e) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "ok": false, "error": e }),
        ),
    }
}

pub async fn post_unlink(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let result = unlink(&state, &body);
    let mut merged = serde_json::Map::new();
    merged.insert("ok".to_string(), json!(true));
    if let Value::Object(map) = result {
        for (k, v) in map {
            merged.insert(k, v);
        }
    }
    json_response(StatusCode::OK, Value::Object(merged))
}

