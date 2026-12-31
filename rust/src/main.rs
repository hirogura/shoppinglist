// 買い物リスト管理シート (Rust版)
// Node版 (server.js / src/*.js) と同じ API・同じ SQLite スキーマ・同じ設定ファイル形式を維持する。
// フロントエンドは ../public をそのまま配信する (外置き)。

mod search;
mod sync;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Router,
};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct AppState {
    pub db: Mutex<Connection>,
    pub app_root: PathBuf,
    pub data_dir: PathBuf,
    pub version: String,
    pub last_credits: Mutex<Option<Value>>,
    pub sync_running: Mutex<bool>,
}

pub type Shared = Arc<AppState>;

/* ---------- 共通ヘルパー ---------- */

pub fn today_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub fn local_stamp() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn now_iso() -> String {
    // JS の Date#toISOString() と同じ形式
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// JS の Number を JSON に出すときと同じ見た目にする (1000.0 -> 1000)
pub fn js_number(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() <= 9_007_199_254_740_991.0 {
        json!(v as i64)
    } else if v.is_finite() {
        json!(v)
    } else {
        Value::Null
    }
}

/// JS の (value || '').toString() 相当
pub fn js_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => {
            if *b {
                "true".to_string()
            } else {
                String::new() // false || '' は ''
            }
        }
        Some(Value::Number(n)) => {
            if let Some(f) = n.as_f64() {
                if f == 0.0 {
                    String::new() // 0 || '' は ''
                } else if f.fract() == 0.0 && f.abs() < 1e21 {
                    format!("{}", f as i64)
                } else {
                    format!("{}", f)
                }
            } else {
                n.to_string()
            }
        }
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// JS の Number(value) 相当。変換できない場合は NaN。
pub fn js_number_from(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                return 0.0;
            }
            if t == "Infinity" || t == "+Infinity" {
                return f64::INFINITY;
            }
            if t == "-Infinity" {
                return f64::NEG_INFINITY;
            }
            // 16進数表記
            if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                return i64::from_str_radix(hex, 16).map(|n| n as f64).unwrap_or(f64::NAN);
            }
            t.parse::<f64>().unwrap_or(f64::NAN)
        }
        Some(Value::Array(items)) => {
            if items.is_empty() {
                0.0
            } else if items.len() == 1 {
                js_number_from(items.first())
            } else {
                f64::NAN
            }
        }
        Some(Value::Object(_)) => f64::NAN,
    }
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn json_response(status: StatusCode, value: Value) -> Response {
    let body = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
    (
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body,
    )
        .into_response()
}

pub fn error_response(status: StatusCode, message: &str) -> Response {
    json_response(status, json!({ "error": message }))
}

/// express.json() 相当。空ボディは {}、壊れた JSON は 500。
pub fn parse_body(bytes: &Bytes) -> Result<Value, Response> {
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => Ok(v),
        Err(_) => Err(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "サーバー内部でエラーが発生しました",
        )),
    }
}

pub fn query_params(uri: &Uri) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(query) = uri.query() {
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            map.entry(percent_decode(k, true))
                .or_insert_with(|| percent_decode(v, true));
        }
    }
    map
}

pub fn percent_decode(text: &str, plus_as_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(n) = u8::from_str_radix(hex, 16) {
                    out.push(n);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// JS の encodeURIComponent 相当
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~'
            | b'*' | b'\'' | b'(' | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// URLSearchParams の直列化 (application/x-www-form-urlencoded) 相当
pub fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(unix)]
pub fn chmod(path: &FsPath, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}
#[cfg(not(unix))]
pub fn chmod(_path: &FsPath, _mode: u32) {}

/* ---------- DB (src/db.js 相当) ---------- */

pub const DEFAULT_STORES: [&str; 4] = ["Amazon", "楽天", "ヨドバシ", "たのめーる"];

pub fn open_db(data_dir: &FsPath) -> Connection {
    std::fs::create_dir_all(data_dir).expect("データディレクトリを作成できません");
    chmod(data_dir, 0o700);
    let db_path = data_dir.join("shoppinglist.db");
    let conn = Connection::open(&db_path).expect("SQLite データベースを開けません");
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS purchases (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            date       TEXT    NOT NULL,
            name       TEXT    NOT NULL,
            memo       TEXT    NOT NULL DEFAULT '',
            store      TEXT    NOT NULL DEFAULT '',
            price      REAL    NOT NULL DEFAULT 0,
            url        TEXT    NOT NULL DEFAULT '',
            created_at TEXT    NOT NULL DEFAULT (datetime('now', 'localtime'))
        );
        CREATE INDEX IF NOT EXISTS idx_purchases_name ON purchases(name);
        CREATE INDEX IF NOT EXISTS idx_purchases_date ON purchases(date);
        CREATE TABLE IF NOT EXISTS stores (
            id   INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE
        );",
    )
    .expect("テーブルを作成できません");

    // 既存データベースへのスキーマ変更 (memo カラムの追加)
    let has_memo = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(purchases)")
            .expect("PRAGMA を実行できません");
        let names: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default();
        names.iter().any(|n| n == "memo")
    };
    if !has_memo {
        let _ = conn.execute_batch("ALTER TABLE purchases ADD COLUMN memo TEXT NOT NULL DEFAULT ''");
    }

    seed_stores(&conn);
    chmod(&db_path, 0o600);
    conn
}

pub fn seed_stores(conn: &Connection) {
    for name in DEFAULT_STORES {
        let _ = conn.execute("INSERT OR IGNORE INTO stores (name) VALUES (?1)", params![name]);
    }
}

fn purchase_row(row: &rusqlite::Row) -> rusqlite::Result<Value> {
    let price: f64 = row.get("price")?;
    Ok(json!({
        "id": row.get::<_, i64>("id")?,
        "date": row.get::<_, String>("date")?,
        "name": row.get::<_, String>("name")?,
        "memo": row.get::<_, String>("memo")?,
        "store": row.get::<_, String>("store")?,
        "price": js_number(price),
        "url": row.get::<_, String>("url")?,
        "created_at": row.get::<_, String>("created_at")?,
    }))
}

pub fn list_purchases(conn: &Connection, name: &str) -> Vec<Value> {
    let target = name.trim();
    let mut stmt = if target.is_empty() {
        conn.prepare("SELECT * FROM purchases ORDER BY date DESC, id DESC")
    } else {
        conn.prepare("SELECT * FROM purchases WHERE name = ?1 ORDER BY date DESC, id DESC")
    }
    .expect("クエリを準備できません");
    let rows = if target.is_empty() {
        stmt.query_map([], purchase_row)
    } else {
        stmt.query_map(params![target], purchase_row)
    };
    match rows {
        Ok(iter) => iter.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    }
}

pub struct PurchaseInput {
    pub date: String,
    pub name: String,
    pub memo: String,
    pub store: String,
    pub price: f64,
    pub url: String,
}

pub fn get_purchase(conn: &Connection, id: i64) -> Option<Value> {
    conn.query_row("SELECT * FROM purchases WHERE id = ?1", params![id], purchase_row)
        .ok()
}

pub fn add_purchase(conn: &Connection, input: &PurchaseInput) -> Result<Value, String> {
    conn.execute(
        "INSERT INTO purchases (date, name, memo, store, price, url) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![input.date, input.name, input.memo, input.store, input.price, input.url],
    )
    .map_err(|e| e.to_string())?;
    let id = conn.last_insert_rowid();
    get_purchase(conn, id).ok_or_else(|| "登録した記録を取得できません".to_string())
}

pub fn update_purchase(
    conn: &Connection,
    id: i64,
    input: &PurchaseInput,
) -> Result<Option<Value>, String> {
    let changes = conn
        .execute(
            "UPDATE purchases SET date = ?1, name = ?2, memo = ?3, store = ?4, price = ?5, url = ?6 WHERE id = ?7",
            params![input.date, input.name, input.memo, input.store, input.price, input.url, id],
        )
        .map_err(|e| e.to_string())?;
    if changes == 0 {
        return Ok(None);
    }
    Ok(get_purchase(conn, id))
}

pub fn delete_purchase(conn: &Connection, id: i64) -> bool {
    conn.execute("DELETE FROM purchases WHERE id = ?1", params![id])
        .map(|n| n > 0)
        .unwrap_or(false)
}

pub fn stats_for(conn: &Connection, name: &str) -> Value {
    let target = name.trim();
    if target.is_empty() {
        return Value::Null;
    }
    let row = conn.query_row(
        "SELECT COUNT(*) AS count, MIN(price) AS min, MAX(price) AS max, AVG(price) AS avg,
                MIN(date) AS firstDate, MAX(date) AS lastDate
         FROM purchases WHERE name = ?1",
        params![target],
        |row| {
            Ok((
                row.get::<_, i64>("count")?,
                row.get::<_, Option<f64>>("min")?,
                row.get::<_, Option<f64>>("max")?,
                row.get::<_, Option<f64>>("avg")?,
                row.get::<_, Option<String>>("firstDate")?,
                row.get::<_, Option<String>>("lastDate")?,
            ))
        },
    );
    match row {
        Ok((count, min, max, avg, first, last)) if count > 0 => {
            let avg = avg.unwrap_or(0.0);
            json!({
                "count": count,
                "min": js_number(min.unwrap_or(0.0)),
                "max": js_number(max.unwrap_or(0.0)),
                "avg": js_number((avg * 100.0).round() / 100.0),
                "firstDate": first,
                "lastDate": last,
            })
        }
        _ => Value::Null,
    }
}

pub fn list_product_names(conn: &Connection) -> Vec<Value> {
    let mut stmt = match conn.prepare(
        "SELECT name, MAX(date) AS lastDate, COUNT(*) AS count
         FROM purchases GROUP BY name ORDER BY lastDate DESC, name ASC",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = stmt.query_map([], |row| {
        Ok(json!({
            "name": row.get::<_, String>("name")?,
            "lastDate": row.get::<_, String>("lastDate")?,
            "count": row.get::<_, i64>("count")?,
        }))
    });
    match rows {
        Ok(iter) => iter.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn list_stores(conn: &Connection) -> Vec<Value> {
    let mut stmt = match conn.prepare("SELECT id, name FROM stores ORDER BY id ASC") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = stmt.query_map([], |row| {
        Ok(json!({
            "id": row.get::<_, i64>("id")?,
            "name": row.get::<_, String>("name")?,
        }))
    });
    match rows {
        Ok(iter) => iter.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn add_store(conn: &Connection, name: &str) -> Result<Value, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("店名が空です".to_string());
    }
    if let Ok(existing) = conn.query_row(
        "SELECT id, name FROM stores WHERE name = ?1",
        params![trimmed],
        |row| {
            Ok(json!({
                "id": row.get::<_, i64>("id")?,
                "name": row.get::<_, String>("name")?,
            }))
        },
    ) {
        return Ok(existing);
    }
    conn.execute("INSERT INTO stores (name) VALUES (?1)", params![trimmed])
        .map_err(|e| e.to_string())?;
    let id = conn.last_insert_rowid();
    Ok(json!({ "id": id, "name": trimmed }))
}

/* ---------- エクスポート / インポート ---------- */

pub fn export_data(conn: &Connection) -> Value {
    let purchases = {
        let mut stmt = conn
            .prepare("SELECT * FROM purchases ORDER BY id ASC")
            .expect("クエリを準備できません");
        let rows = stmt.query_map([], purchase_row);
        match rows {
            Ok(iter) => iter.filter_map(|r| r.ok()).collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        }
    };
    json!({ "purchases": purchases, "stores": list_stores(conn) })
}

fn is_date_pattern(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

struct NormalizedPurchase {
    id: Option<i64>,
    date: String,
    name: String,
    memo: String,
    store: String,
    price: f64,
    url: String,
    created_at: String,
}

fn normalize_purchase(row: &Value) -> Option<NormalizedPurchase> {
    let obj = row.as_object()?;
    let name = js_string(obj.get("name")).trim().to_string();
    if name.is_empty() {
        return None;
    }
    let date = js_string(obj.get("date")).trim().to_string();
    if !is_date_pattern(&date) {
        return None;
    }
    let price = js_number_from(obj.get("price"));
    if !price.is_finite() || price < 0.0 {
        return None;
    }
    let id_num = js_number_from(obj.get("id"));
    let id = if id_num.is_finite() && id_num.fract() == 0.0 && id_num > 0.0 {
        Some(id_num as i64)
    } else {
        None
    };
    Some(NormalizedPurchase {
        id,
        date,
        name,
        memo: js_string(obj.get("memo")).trim().to_string(),
        store: js_string(obj.get("store")).trim().to_string(),
        price,
        url: js_string(obj.get("url")).trim().to_string(),
        created_at: js_string(obj.get("created_at")).trim().to_string(),
    })
}

fn normalize_store(row: &Value) -> Option<String> {
    match row {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Object(obj) => {
            let t = js_string(obj.get("name")).trim().to_string();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        }
        _ => None,
    }
}

fn run_import(
    conn: &mut Connection,
    purchases: &[Value],
    stores: &[Value],
    mode: &str,
) -> Result<Map<String, Value>, String> {
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let mut inserted = 0i64;
    let mut updated = 0i64;
    let mut skipped = 0i64;

    if mode == "replace" {
        tx.execute_batch(
            "DELETE FROM purchases;
             DELETE FROM stores;
             DELETE FROM sqlite_sequence WHERE name IN ('purchases', 'stores');",
        )
        .map_err(|e| e.to_string())?;
    }

    for row in purchases {
        let purchase = match normalize_purchase(row) {
            Some(p) => p,
            None => {
                skipped += 1;
                continue;
            }
        };
        let exists = match purchase.id {
            Some(id) => tx
                .query_row("SELECT id FROM purchases WHERE id = ?1", params![id], |r| {
                    r.get::<_, i64>(0)
                })
                .is_ok(),
            None => false,
        };
        if exists {
            tx.execute(
                "UPDATE purchases SET date = ?1, name = ?2, memo = ?3, store = ?4, price = ?5, url = ?6 WHERE id = ?7",
                params![
                    purchase.date,
                    purchase.name,
                    purchase.memo,
                    purchase.store,
                    purchase.price,
                    purchase.url,
                    purchase.id.unwrap()
                ],
            )
            .map_err(|e| e.to_string())?;
            updated += 1;
        } else if let Some(id) = purchase.id {
            tx.execute(
                "INSERT INTO purchases (id, date, name, memo, store, price, url, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                         COALESCE(NULLIF(?8, ''), datetime('now', 'localtime')))",
                params![
                    id,
                    purchase.date,
                    purchase.name,
                    purchase.memo,
                    purchase.store,
                    purchase.price,
                    purchase.url,
                    purchase.created_at
                ],
            )
            .map_err(|e| e.to_string())?;
            inserted += 1;
        } else {
            tx.execute(
                "INSERT INTO purchases (date, name, memo, store, price, url, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                         COALESCE(NULLIF(?7, ''), datetime('now', 'localtime')))",
                params![
                    purchase.date,
                    purchase.name,
                    purchase.memo,
                    purchase.store,
                    purchase.price,
                    purchase.url,
                    purchase.created_at
                ],
            )
            .map_err(|e| e.to_string())?;
            inserted += 1;
        }
    }

    let mut store_count = 0i64;
    for row in stores {
        if let Some(name) = normalize_store(row) {
            let changes = tx
                .execute("INSERT OR IGNORE INTO stores (name) VALUES (?1)", params![name])
                .map_err(|e| e.to_string())?;
            if changes > 0 {
                store_count += 1;
            }
        }
    }

    // 既定の購入店は常に残す
    for name in DEFAULT_STORES {
        let _ = tx.execute("INSERT OR IGNORE INTO stores (name) VALUES (?1)", params![name]);
    }

    tx.commit().map_err(|e| e.to_string())?;

    let mut result = Map::new();
    result.insert("inserted".to_string(), json!(inserted));
    result.insert("updated".to_string(), json!(updated));
    result.insert("skipped".to_string(), json!(skipped));
    result.insert("stores".to_string(), json!(store_count));
    Ok(result)
}

pub fn import_data(
    conn: &mut Connection,
    payload: &Value,
    mode: &str,
) -> Result<Value, String> {
    let (raw_purchases, raw_stores): (Vec<Value>, Vec<Value>) = match payload {
        Value::Array(items) => (items.clone(), Vec::new()),
        Value::Object(obj) => (
            obj.get("purchases")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default(),
            obj.get("stores")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default(),
        ),
        _ => (Vec::new(), Vec::new()),
    };
    if raw_purchases.is_empty() && raw_stores.is_empty() {
        return Err("インポートするデータがありません".to_string());
    }
    let effective_mode = if mode == "replace" { "replace" } else { "merge" };
    let mut result = run_import(conn, &raw_purchases, &raw_stores, effective_mode)?;
    let total = result["inserted"].as_i64().unwrap_or(0) + result["updated"].as_i64().unwrap_or(0);
    let count: i64 = conn
        .query_row("SELECT COUNT(*) AS count FROM purchases", [], |r| r.get(0))
        .unwrap_or(0);
    result.insert("mode".to_string(), json!(mode));
    result.insert("total".to_string(), json!(total));
    result.insert("purchases".to_string(), json!(count));
    Ok(Value::Object(result))
}

// 同期バンドルの反映用 (空のデータでもミラーできるよう import_data とは分ける)
pub fn replace_all_data(conn: &mut Connection, payload: &Value) -> Result<Value, String> {
    let purchases = payload
        .get("purchases")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let stores = payload
        .get("stores")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut result = run_import(conn, &purchases, &stores, "replace")?;
    let total = result["inserted"].as_i64().unwrap_or(0) + result["updated"].as_i64().unwrap_or(0);
    result.insert("mode".to_string(), json!("replace"));
    result.insert("total".to_string(), json!(total));
    Ok(Value::Object(result))
}

/* ---------- ルート (src/routes.js 相当) ---------- */

async fn health(State(state): State<Shared>) -> Response {
    json_response(StatusCode::OK, json!({ "ok": true, "version": state.version }))
}

async fn get_state(State(state): State<Shared>, uri: Uri) -> Response {
    let params = query_params(&uri);
    let name = params.get("name").cloned().unwrap_or_default().trim().to_string();
    let conn = state.db.lock().unwrap();
    json_response(
        StatusCode::OK,
        json!({
            "version": state.version,
            "today": today_string(),
            "purchases": list_purchases(&conn, &name),
            "stats": stats_for(&conn, &name),
            "productNames": list_product_names(&conn),
            "stores": list_stores(&conn),
        }),
    )
}

async fn get_purchases(State(state): State<Shared>, uri: Uri) -> Response {
    let params = query_params(&uri);
    let name = params.get("name").cloned().unwrap_or_default().trim().to_string();
    let conn = state.db.lock().unwrap();
    json_response(
        StatusCode::OK,
        json!({
            "purchases": list_purchases(&conn, &name),
            "stats": stats_for(&conn, &name),
        }),
    )
}

async fn get_stats(State(state): State<Shared>, uri: Uri) -> Response {
    let params = query_params(&uri);
    let name = params.get("name").cloned().unwrap_or_default().trim().to_string();
    let conn = state.db.lock().unwrap();
    json_response(StatusCode::OK, json!({ "stats": stats_for(&conn, &name) }))
}

async fn get_settings(State(state): State<Shared>) -> Response {
    json_response(StatusCode::OK, search::get_settings(&state.data_dir))
}

async fn put_settings(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    match search::save_settings(&state.data_dir, &body) {
        Ok(settings) => json_response(StatusCode::OK, json!({ "ok": true, "settings": settings })),
        Err(message) => error_response(StatusCode::BAD_REQUEST, &message),
    }
}

async fn get_search_providers(State(state): State<Shared>) -> Response {
    json_response(StatusCode::OK, search::get_status(&state))
}

async fn get_search(State(state): State<Shared>, uri: Uri) -> Response {
    let params = query_params(&uri);
    let q = params.get("q").cloned().unwrap_or_default().trim().to_string();
    let provider = params
        .get("provider")
        .cloned()
        .unwrap_or_else(|| "all".to_string())
        .trim()
        .to_string();
    json_response(StatusCode::OK, search::search(&state, &q, &provider).await)
}

fn parse_purchase_body(body: &Value) -> Result<PurchaseInput, String> {
    let obj = body.as_object();
    let get = |key: &str| obj.and_then(|o| o.get(key));
    let name = js_string(get("name")).trim().to_string();
    let date_raw = js_string(get("date")).trim().to_string();
    let date = if date_raw.is_empty() { today_string() } else { date_raw };
    let memo = js_string(get("memo")).trim().to_string();
    let store = js_string(get("store")).trim().to_string();
    let url = js_string(get("url")).trim().to_string();
    let price = js_number_from(get("price"));

    if name.is_empty() {
        return Err("商品名を入力してください".to_string());
    }
    if !price.is_finite() || price < 0.0 {
        return Err("値段を正しく入力してください".to_string());
    }
    if !url.is_empty() {
        let lower = url.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            return Err("URLは http(s) で始まる必要があります".to_string());
        }
    }
    if utf16_len(&memo) > 500 {
        return Err("メモは500文字以内で入力してください".to_string());
    }
    Ok(PurchaseInput { date, name, memo, store, price, url })
}

async fn post_purchase(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let input = match parse_purchase_body(&body) {
        Ok(v) => v,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
    };
    let conn = state.db.lock().unwrap();
    if !input.store.is_empty() {
        if let Err(e) = add_store(&conn, &input.store) {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("登録に失敗しました: {}", e),
            );
        }
    }
    match add_purchase(&conn, &input) {
        Ok(purchase) => json_response(
            StatusCode::CREATED,
            json!({ "purchase": purchase, "stats": stats_for(&conn, &input.name) }),
        ),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("登録に失敗しました: {}", e),
        ),
    }
}

fn parse_id(raw: &str) -> Option<i64> {
    // JS: Number(req.params.id) が整数かどうか
    let n: f64 = raw.trim().parse().ok()?;
    if n.is_finite() && n.fract() == 0.0 {
        Some(n as i64)
    } else {
        None
    }
}

async fn put_purchase(
    State(state): State<Shared>,
    Path(id_raw): Path<String>,
    body: Bytes,
) -> Response {
    let id = match parse_id(&id_raw) {
        Some(id) => id,
        None => return error_response(StatusCode::BAD_REQUEST, "不正なIDです"),
    };
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let input = match parse_purchase_body(&body) {
        Ok(v) => v,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
    };
    let conn = state.db.lock().unwrap();
    if !input.store.is_empty() {
        if let Err(e) = add_store(&conn, &input.store) {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("更新に失敗しました: {}", e),
            );
        }
    }
    match update_purchase(&conn, id, &input) {
        Ok(Some(purchase)) => json_response(
            StatusCode::OK,
            json!({ "purchase": purchase, "stats": stats_for(&conn, &input.name) }),
        ),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "該当する記録がありません"),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("更新に失敗しました: {}", e),
        ),
    }
}

async fn delete_purchase_route(State(state): State<Shared>, Path(id_raw): Path<String>) -> Response {
    let id = match parse_id(&id_raw) {
        Some(id) => id,
        None => return error_response(StatusCode::BAD_REQUEST, "不正なIDです"),
    };
    let conn = state.db.lock().unwrap();
    if !delete_purchase(&conn, id) {
        return error_response(StatusCode::NOT_FOUND, "該当する記録がありません");
    }
    json_response(StatusCode::OK, json!({ "ok": true, "id": id }))
}

async fn get_stores(State(state): State<Shared>) -> Response {
    let conn = state.db.lock().unwrap();
    json_response(StatusCode::OK, json!({ "stores": list_stores(&conn) }))
}

async fn post_store(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let name = body
        .as_object()
        .and_then(|o| o.get("name"))
        .map(|v| js_string(Some(v)))
        .unwrap_or_default()
        .trim()
        .to_string();
    if name.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "店名を入力してください");
    }
    let conn = state.db.lock().unwrap();
    match add_store(&conn, &name) {
        Ok(store) => json_response(
            StatusCode::CREATED,
            json!({ "store": store, "stores": list_stores(&conn) }),
        ),
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e),
    }
}

fn csv_cell(value: &Value) -> String {
    let text = match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.abs() < 1e21 {
                    format!("{}", f as i64)
                } else {
                    format!("{}", f)
                }
            } else {
                n.to_string()
            }
        }
        other => other.to_string(),
    };
    if text.contains('"') || text.contains(',') || text.contains('\r') || text.contains('\n') {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

fn to_csv(purchases: &[Value]) -> String {
    let header = ["日付", "商品名", "メモ", "購入店", "値段", "URL"];
    let mut rows = vec![header.join(",")];
    for p in purchases {
        let cells = [
            csv_cell(p.get("date").unwrap_or(&Value::Null)),
            csv_cell(p.get("name").unwrap_or(&Value::Null)),
            csv_cell(p.get("memo").unwrap_or(&Value::Null)),
            csv_cell(p.get("store").unwrap_or(&Value::Null)),
            csv_cell(p.get("price").unwrap_or(&Value::Null)),
            csv_cell(p.get("url").unwrap_or(&Value::Null)),
        ];
        rows.push(cells.join(","));
    }
    format!("{}\r\n", rows.join("\r\n"))
}

async fn get_export(State(state): State<Shared>, uri: Uri) -> Response {
    let params = query_params(&uri);
    let format = params
        .get("format")
        .cloned()
        .unwrap_or_else(|| "json".to_string())
        .to_lowercase();
    let stamp = chrono::Utc::now().format("%Y%m%d").to_string();
    let data = {
        let conn = state.db.lock().unwrap();
        export_data(&conn)
    };
    if format == "csv" {
        let purchases = data["purchases"].as_array().cloned().unwrap_or_default();
        let body = format!("\u{feff}{}", to_csv(&purchases));
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"shoppinglist-{}.csv\"", stamp),
                ),
            ],
            body,
        )
            .into_response();
    }
    let payload = json!({
        "app": "shoppinglist",
        "version": state.version,
        "exportedAt": now_iso(),
        "purchases": data["purchases"],
        "stores": data["stores"],
    });
    let body = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"shoppinglist-{}.json\"", stamp),
            ),
        ],
        body,
    )
        .into_response()
}

async fn post_import(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let (mode, payload) = match body.as_object() {
        Some(obj) => {
            let mode_raw = js_string(obj.get("mode"));
            let mode = if mode_raw == "replace" { "replace" } else { "merge" }.to_string();
            let payload = obj.get("data").cloned().unwrap_or_else(|| body.clone());
            (mode, payload)
        }
        None => ("merge".to_string(), body.clone()),
    };
    let mut conn = state.db.lock().unwrap();
    match import_data(&mut conn, &payload, &mode) {
        Ok(result) => {
            let mut merged = Map::new();
            merged.insert("ok".to_string(), json!(true));
            if let Value::Object(map) = result {
                for (k, v) in map {
                    merged.insert(k, v);
                }
            }
            json_response(StatusCode::OK, Value::Object(merged))
        }
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e),
    }
}

/* ---------- アップデート / 再起動 (src/git.js / src/service.js 相当) ---------- */

pub fn service_unit() -> String {
    std::env::var("SHOPPINGLIST_SERVICE_UNIT").unwrap_or_else(|_| "shoppinglist.service".to_string())
}

pub fn schedule_restart(delay_ms: u64) -> String {
    let unit = service_unit();
    let unit_for_task = unit.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        let _ = tokio::process::Command::new("systemctl")
            .args(["restart", &unit_for_task])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    });
    unit
}

struct CommandResult {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn run_command(
    app_root: &FsPath,
    command: &str,
    args: &[&str],
    timeout_secs: u64,
) -> CommandResult {
    let child = tokio::process::Command::new(command)
        .args(args)
        .current_dir(app_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let child = match child {
        Ok(c) => c,
        Err(e) => {
            return CommandResult { code: 1, stdout: String::new(), stderr: e.to_string() };
        }
    };
    match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output()).await {
        Ok(Ok(output)) => CommandResult {
            code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        },
        Ok(Err(e)) => CommandResult { code: 1, stdout: String::new(), stderr: e.to_string() },
        Err(_) => CommandResult {
            code: 1,
            stdout: String::new(),
            stderr: "コマンドがタイムアウトしました".to_string(),
        },
    }
}

async fn update_from_github(state: &Shared, force: bool) -> Value {
    let app_root = state.app_root.clone();
    let mut steps: Vec<String> = Vec::new();

    let remote = run_command(&app_root, "git", &["remote", "get-url", "origin"], 120).await;
    let repo_url = if remote.code == 0 { remote.stdout.clone() } else { String::new() };
    if repo_url.is_empty() {
        return json!({
            "ok": false,
            "message": "アップデート元の origin リモートが設定されていません。git remote add origin <リポジトリURL> で設定してください。",
            "steps": steps,
        });
    }

    let branch_result =
        run_command(&app_root, "git", &["rev-parse", "--abbrev-ref", "HEAD"], 120).await;
    let branch = if branch_result.code != 0
        || branch_result.stdout.is_empty()
        || branch_result.stdout == "HEAD"
    {
        "main".to_string()
    } else {
        branch_result.stdout.clone()
    };
    steps.push(format!("取得元: {} ({})", repo_url, branch));

    let before = run_command(&app_root, "git", &["rev-parse", "HEAD"], 120).await;
    steps.push(format!(
        "更新前: {}",
        if before.stdout.is_empty() { "(不明)" } else { &before.stdout }
    ));

    let status = run_command(&app_root, "git", &["status", "--porcelain"], 120).await;
    if !status.stdout.is_empty() {
        steps.push(format!(
            "注意: ローカルの未コミット変更があります ({} 件)",
            status.stdout.split('\n').count()
        ));
    }

    let fetch = run_command(&app_root, "git", &["fetch", "--prune", "origin", &branch], 180).await;
    if fetch.code != 0 {
        let detail = if fetch.stderr.is_empty() { fetch.stdout.clone() } else { fetch.stderr.clone() };
        return json!({
            "ok": false,
            "message": format!("取得に失敗しました: {}", detail),
            "steps": steps,
        });
    }
    steps.push(format!("取得完了: {}", branch));

    // ローカルに未 push のコミットがある場合は自動的に破棄しない
    let ancestor = run_command(
        &app_root,
        "git",
        &["merge-base", "--is-ancestor", "HEAD", "FETCH_HEAD"],
        120,
    )
    .await;
    if ancestor.code != 0 && !force {
        let local =
            run_command(&app_root, "git", &["log", "--oneline", "FETCH_HEAD..HEAD"], 120).await;
        if !local.stdout.is_empty() {
            steps.push(format!("未 push のコミット:\n{}", local.stdout));
        }
        return json!({
            "ok": false,
            "message": "ローカルのコミットがリモートに含まれていないため自動更新できません。先に push するか、強制更新でローカルの変更を破棄してください。",
            "steps": steps,
        });
    }
    if ancestor.code != 0 {
        steps.push("強制更新: ローカルのコミットを破棄します".to_string());
    }

    let reset = run_command(&app_root, "git", &["reset", "--hard", "FETCH_HEAD"], 120).await;
    if reset.code != 0 {
        let detail = if reset.stderr.is_empty() { reset.stdout.clone() } else { reset.stderr.clone() };
        return json!({
            "ok": false,
            "message": format!("更新の適用に失敗しました: {}", detail),
            "steps": steps,
        });
    }
    steps.push(format!("適用完了: {}", reset.stdout));

    // Rust バイナリ (rust/shoppinglist) は未追跡ファイルだが、消すと起動できなくなるため保持する
    let clean = run_command(
        &app_root,
        "git",
        &["clean", "-fd", "-e", "rust/shoppinglist"],
        120,
    )
    .await;
    if clean.code == 0 && !clean.stdout.is_empty() {
        steps.push(format!("不要ファイル削除: {}", clean.stdout));
    }

    // cargo があれば Rust バイナリを再ビルドする。無ければ現在のバイナリを保持する。
    let cargo_check = run_command(&app_root, "cargo", &["--version"], 30).await;
    if cargo_check.code == 0 && app_root.join("rust").join("Cargo.toml").exists() {
        let build = run_command(
            &app_root,
            "cargo",
            &["build", "--release", "--manifest-path", "rust/Cargo.toml"],
            900,
        )
        .await;
        if build.code != 0 {
            let detail =
                if build.stderr.is_empty() { build.stdout.clone() } else { build.stderr.clone() };
            return json!({
                "ok": false,
                "message": format!("Rust バイナリのビルドに失敗しました: {}", detail),
                "steps": steps,
            });
        }
        let built = app_root.join("rust").join("target").join("release").join("shoppinglist");
        let dest = app_root.join("rust").join("shoppinglist");
        let tmp = app_root.join("rust").join("shoppinglist.new");
        match std::fs::copy(&built, &tmp).and_then(|_| std::fs::rename(&tmp, &dest)) {
            Ok(_) => {
                chmod(&dest, 0o755);
                steps.push("Rust バイナリ更新完了".to_string());
            }
            Err(e) => {
                return json!({
                    "ok": false,
                    "message": format!("Rust バイナリの配置に失敗しました: {}", e),
                    "steps": steps,
                });
            }
        }
    } else {
        steps.push(
            "cargo が無いため現在の Rust バイナリを保持しました (ソース更新分は再ビルド後に反映されます)"
                .to_string(),
        );
    }

    let after = run_command(&app_root, "git", &["rev-parse", "HEAD"], 120).await;
    steps.push(format!(
        "更新後: {}",
        if after.stdout.is_empty() { "(不明)" } else { &after.stdout }
    ));

    let changed =
        !before.stdout.is_empty() && !after.stdout.is_empty() && before.stdout != after.stdout;
    json!({
        "ok": true,
        "changed": changed,
        "message": if changed { "アップデートを適用しました" } else { "すでに最新の状態です" },
        "steps": steps,
    })
}

async fn post_update(State(state): State<Shared>, body: Bytes) -> Response {
    let body = match parse_body(&body) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let force = body.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    let restart = body.get("restart").map(|v| v != &Value::Bool(false)).unwrap_or(true);
    let mut result = update_from_github(&state, force).await;
    let ok = result["ok"].as_bool().unwrap_or(false);
    if ok && restart {
        schedule_restart(2000);
        if let Value::Object(map) = &mut result {
            map.insert("restarted".to_string(), json!(true));
        }
    }
    json_response(
        if ok { StatusCode::OK } else { StatusCode::INTERNAL_SERVER_ERROR },
        result,
    )
}

async fn post_restart() -> Response {
    let unit = schedule_restart(800);
    json_response(
        StatusCode::OK,
        json!({ "ok": true, "message": "再起動を実行しました", "unit": unit }),
    )
}

/* ---------- 静的ファイル配信 (express.static 相当) ---------- */

fn content_type(path: &FsPath) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn fallback(State(state): State<Shared>, method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return error_response(StatusCode::NOT_FOUND, "Not found");
    }
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            format!("Cannot {} {}", method, path),
        )
            .into_response();
    }
    let decoded = percent_decode(path, false);
    let relative = if decoded == "/" {
        "index.html".to_string()
    } else {
        decoded.trim_start_matches('/').to_string()
    };
    // パストラバーサル防止: .. や絶対パス成分を拒否する
    if relative.split('/').any(|part| part == ".." || part.is_empty()) {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            format!("Cannot GET {}", path),
        )
            .into_response();
    }
    let public_dir = state.app_root.join("public");
    let file_path = public_dir.join(&relative);
    match std::fs::read(&file_path) {
        Ok(bytes) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, content_type(&file_path).parse().unwrap());
            (StatusCode::OK, headers, bytes).into_response()
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            format!("Cannot GET {}", path),
        )
            .into_response(),
    }
}

/* ---------- 起動 ---------- */

fn detect_app_root() -> PathBuf {
    if let Ok(dir) = std::env::var("SHOPPINGLIST_APP_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    // バイナリは <app>/rust/shoppinglist に置かれる想定
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.file_name().map(|n| n == "rust").unwrap_or(false) {
                if let Some(grand) = parent.parent() {
                    if grand.join("public").is_dir() {
                        return grand.to_path_buf();
                    }
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("public").is_dir() {
            return cwd;
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn detect_version(app_root: &FsPath) -> String {
    // Node版と同じく package.json の version を表示する
    if let Ok(text) = std::fs::read_to_string(app_root.join("package.json")) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
            if let Some(version) = parsed.get("version").and_then(|v| v.as_str()) {
                if !version.is_empty() {
                    return version.to_string();
                }
            }
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}

#[tokio::main]
async fn main() {
    let app_root = detect_app_root();
    let data_dir = PathBuf::from(
        std::env::var("SHOPPINGLIST_DATA_DIR").unwrap_or_else(|_| "/opt/shoppinglist-data".to_string()),
    );
    let version = detect_version(&app_root);
    let conn = open_db(&data_dir);

    let state: Shared = Arc::new(AppState {
        db: Mutex::new(conn),
        app_root,
        data_dir,
        version: version.clone(),
        last_credits: Mutex::new(None),
        sync_running: Mutex::new(false),
    });

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/state", get(get_state))
        .route("/api/purchases", get(get_purchases).post(post_purchase))
        .route("/api/purchases/{id}", put(put_purchase).delete(delete_purchase_route))
        .route("/api/stats", get(get_stats))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/search/providers", get(get_search_providers))
        .route("/api/search", get(get_search))
        .route("/api/stores", get(get_stores).post(post_store))
        .route("/api/export", get(get_export))
        .route("/api/import", post(post_import))
        .route("/api/sync/config", get(sync::get_config).post(sync::post_config))
        .route("/api/sync/role", post(sync::post_role))
        .route("/api/sync/peers", get(sync::get_peers))
        .route("/api/sync/export", get(sync::get_export))
        .route("/api/sync/import", post(sync::post_import))
        .route("/api/sync/run", post(sync::post_run))
        .route("/api/sync/stop", post(sync::post_stop))
        .route("/api/sync/unlink", post(sync::post_unlink))
        .route("/api/update", post(post_update))
        .route("/api/restart", post(post_restart))
        .fallback(fallback)
        .with_state(state.clone());

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3368);
    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    let addr = format!("{}:{}", host, port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("{} で待受できません: {}", addr, e));
    println!("買い物リスト管理シート v{}", version);
    println!("listening on http://{}:{}", host, port);
    sync::start_scheduler(state.clone());

    let shutdown = async {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM ハンドラを設定できません");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = sigterm.recv() => {},
        }
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .expect("サーバーが異常終了しました");
}
