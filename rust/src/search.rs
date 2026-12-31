// 通販検索と検索設定 (src/search.js / src/search-config.js 相当)
// 認証情報はサーバー側でのみ保持し、レスポンスにはマスク済みの値だけを返す。

use crate::{
    chmod, encode_uri_component, form_encode, js_number, js_number_from, js_string, now_iso,
    utf16_len, Shared,
};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/* ---------- 設定ファイル (search-config.js) ---------- */

const FILE_NAME: &str = "search-config.json";
const KEY_MAX_LENGTH: usize = 256;

#[derive(Clone)]
pub struct StoredSettings {
    pub easyparser_key: String,
    pub rakuten_app_id: String,
    pub usd_jpy: f64,
    pub timeout: f64,
    pub show_images: bool,
    pub yodobashi_via_jina: bool,
    pub updated_at: Option<String>,
}

impl Default for StoredSettings {
    fn default() -> Self {
        StoredSettings {
            easyparser_key: String::new(),
            rakuten_app_id: String::new(),
            usd_jpy: 160.0,
            timeout: 45000.0,
            show_images: false,
            yodobashi_via_jina: false,
            updated_at: None,
        }
    }
}

fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

pub fn load_settings(data_dir: &Path) -> StoredSettings {
    let parsed = std::fs::read_to_string(config_path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let obj = match parsed.as_ref().and_then(|v| v.as_object()) {
        Some(obj) => obj,
        None => return StoredSettings::default(),
    };
    let defaults = StoredSettings::default();
    let usd_jpy = js_number_from(obj.get("usdJpy"));
    let timeout = js_number_from(obj.get("timeout"));
    StoredSettings {
        easyparser_key: obj
            .get("easyparserKey")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        rakuten_app_id: obj
            .get("rakutenAppId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        usd_jpy: if usd_jpy > 0.0 { usd_jpy } else { defaults.usd_jpy },
        timeout: if timeout >= 1000.0 { timeout } else { defaults.timeout },
        show_images: obj.get("showImages") == Some(&Value::Bool(true)),
        yodobashi_via_jina: obj.get("yodobashiViaJina") == Some(&Value::Bool(true)),
        updated_at: obj
            .get("updatedAt")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    }
}

fn normalize_key(value: Option<&Value>) -> Result<String, String> {
    let text: String = js_string(value)
        .chars()
        .filter(|c| !matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'))
        .collect();
    let text = text.trim().to_string();
    if utf16_len(&text) > KEY_MAX_LENGTH {
        return Err(format!("キーは {} 文字以内で入力してください", KEY_MAX_LENGTH));
    }
    Ok(text)
}

fn positive_number(
    value: Option<&Value>,
    min: f64,
    max: f64,
    label: &str,
) -> Result<f64, String> {
    let num = js_number_from(value);
    if !num.is_finite() || num < min || num > max {
        return Err(format!(
            "{} は {} 〜 {} の数値で入力してください",
            label,
            js_number(min),
            js_number(max)
        ));
    }
    Ok(num)
}

fn normalize_boolean(value: Option<&Value>, label: &str) -> Result<bool, String> {
    if let Some(Value::Bool(b)) = value {
        return Ok(*b);
    }
    let text = js_string(value).trim().to_lowercase();
    match text.as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" | "" => Ok(false),
        _ => Err(format!("{}の設定が不正です", label)),
    }
}

pub fn save_settings(data_dir: &Path, values: &Value) -> Result<Value, String> {
    let current = load_settings(data_dir);
    let mut next = current.clone();
    let obj = values.as_object();
    let has = |key: &str| obj.map(|o| o.contains_key(key)).unwrap_or(false);
    let get = |key: &str| obj.and_then(|o| o.get(key));

    // 送信された項目だけ更新する。空文字は「削除」として扱う。
    if has("easyparserKey") {
        next.easyparser_key = normalize_key(get("easyparserKey"))?;
    }
    if has("rakutenAppId") {
        next.rakuten_app_id = normalize_key(get("rakutenAppId"))?;
    }
    if has("usdJpy") {
        next.usd_jpy = positive_number(get("usdJpy"), 1.0, 10000.0, "円換算レート")?;
    }
    if has("timeout") {
        next.timeout = positive_number(get("timeout"), 1000.0, 300000.0, "タイムアウト")?;
    }
    if has("showImages") {
        next.show_images = normalize_boolean(get("showImages"), "画像表示")?;
    }
    if has("yodobashiViaJina") {
        next.yodobashi_via_jina = normalize_boolean(get("yodobashiViaJina"), "ヨドバシ接続")?;
    }
    next.updated_at = Some(now_iso());

    let stored = json!({
        "easyparserKey": next.easyparser_key,
        "rakutenAppId": next.rakuten_app_id,
        "usdJpy": js_number(next.usd_jpy),
        "timeout": js_number(next.timeout),
        "showImages": next.show_images,
        "yodobashiViaJina": next.yodobashi_via_jina,
        "updatedAt": next.updated_at,
    });
    let file = config_path(data_dir);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        chmod(parent, 0o700);
    }
    let temp = data_dir.join(format!("{}.{}.tmp", FILE_NAME, std::process::id()));
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&stored).unwrap_or_else(|_| "{}".to_string())
    );
    std::fs::write(&temp, text).map_err(|e| e.to_string())?;
    chmod(&temp, 0o600);
    std::fs::rename(&temp, &file).map_err(|e| e.to_string())?;
    Ok(get_settings(data_dir))
}

fn mask(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 4 {
        "****".to_string()
    } else {
        format!("****{}", chars[chars.len() - 4..].iter().collect::<String>())
    }
}

pub fn get_settings(data_dir: &Path) -> Value {
    let stored = load_settings(data_dir);
    let env_key = std::env::var("EASYPARSER_API_KEY")
        .unwrap_or_default()
        .trim()
        .to_string();
    let env_rakuten = std::env::var("RAKUTEN_APP_ID")
        .unwrap_or_default()
        .trim()
        .to_string();
    let env_usd_jpy: f64 = std::env::var("SHOPPINGLIST_USD_JPY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(f64::NAN);
    let env_timeout: f64 = std::env::var("SHOPPINGLIST_SEARCH_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(f64::NAN);

    let effective_key = if env_key.is_empty() {
        stored.easyparser_key.clone()
    } else {
        env_key.clone()
    };
    let effective_rakuten = if env_rakuten.is_empty() {
        stored.rakuten_app_id.clone()
    } else {
        env_rakuten.clone()
    };
    let usd_jpy = if env_usd_jpy.is_finite() && env_usd_jpy > 0.0 {
        env_usd_jpy
    } else {
        stored.usd_jpy
    };
    let timeout = if env_timeout.is_finite() && env_timeout >= 1000.0 {
        env_timeout
    } else {
        stored.timeout
    };

    json!({
        "easyparserKey": {
            "configured": !effective_key.is_empty(),
            "masked": mask(&effective_key),
            "source": if !env_key.is_empty() { json!("env") }
                      else if !stored.easyparser_key.is_empty() { json!("file") }
                      else { Value::Null },
        },
        "rakutenAppId": {
            "configured": !effective_rakuten.is_empty(),
            "masked": mask(&effective_rakuten),
            "source": if !env_rakuten.is_empty() { json!("env") }
                      else if !stored.rakuten_app_id.is_empty() { json!("file") }
                      else { Value::Null },
        },
        "usdJpy": js_number(usd_jpy),
        "timeout": js_number(timeout),
        "showImages": stored.show_images,
        "yodobashiViaJina": stored.yodobashi_via_jina,
        "updatedAt": stored.updated_at,
        "storagePath": config_path(data_dir).to_string_lossy(),
    })
}

/* ---------- 検索本体 (search.js) ---------- */

const DEFAULT_ENDPOINT: &str = "https://realtime.easyparser.com/v1/request";
const RAKUTEN_ENDPOINT: &str =
    "https://app.rakuten.co.jp/services/api/IchibaItem/Search/20170706";
const RESULT_LIMIT: usize = 24;
const JINA_BASE: &str = "https://r.jina.ai/";
const YODOBASHI_SEARCH_BASE: &str = "https://www.yodobashi.com/?word=";

#[derive(Clone)]
struct Provider {
    id: &'static str,
    label: &'static str,
    store: &'static str,
    color: &'static str,
}

const PROVIDERS: [Provider; 3] = [
    Provider { id: "amazon", label: "Amazon", store: "Amazon", color: "#ff9900" },
    Provider { id: "rakuten", label: "楽天", store: "楽天", color: "#bf0000" },
    Provider { id: "yodobashi", label: "ヨドバシ.com", store: "ヨドバシ", color: "#e60012" },
];

#[derive(Clone)]
struct SearchConfig {
    key: String,
    rakuten_app_id: String,
    endpoint: String,
    rakuten_endpoint: String,
    usd_jpy: f64,
    timeout: f64,
    yodobashi_via_jina: bool,
}

fn get_config(data_dir: &Path) -> SearchConfig {
    let stored = load_settings(data_dir);
    let env_key = std::env::var("EASYPARSER_API_KEY").unwrap_or_default();
    let key = {
        let trimmed = env_key.trim();
        if trimmed.is_empty() {
            stored.easyparser_key.clone()
        } else {
            trimmed.to_string()
        }
    };
    let env_rakuten = std::env::var("RAKUTEN_APP_ID").unwrap_or_default();
    let rakuten_app_id = {
        let trimmed = env_rakuten.trim();
        if trimmed.is_empty() {
            stored.rakuten_app_id.clone()
        } else {
            trimmed.to_string()
        }
    };
    let env_usd: f64 = std::env::var("SHOPPINGLIST_USD_JPY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(f64::NAN);
    let env_timeout: f64 = std::env::var("SHOPPINGLIST_SEARCH_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(f64::NAN);
    SearchConfig {
        key,
        rakuten_app_id,
        endpoint: std::env::var("EASYPARSER_ENDPOINT")
            .unwrap_or_else(|_| DEFAULT_ENDPOINT.to_string()),
        rakuten_endpoint: std::env::var("RAKUTEN_ENDPOINT")
            .unwrap_or_else(|_| RAKUTEN_ENDPOINT.to_string()),
        usd_jpy: if env_usd.is_finite() && env_usd > 0.0 {
            env_usd
        } else if stored.usd_jpy != 0.0 {
            stored.usd_jpy
        } else {
            160.0
        },
        timeout: if env_timeout.is_finite() && env_timeout >= 1000.0 {
            env_timeout
        } else if stored.timeout != 0.0 {
            stored.timeout
        } else {
            45000.0
        },
        yodobashi_via_jina: stored.yodobashi_via_jina,
    }
}

fn direct_search_url(provider_id: &str, q: &str) -> String {
    let keyword = encode_uri_component(q.trim());
    match provider_id {
        "amazon" => format!("https://www.amazon.co.jp/s?k={}", keyword),
        "yodobashi" => format!("https://www.yodobashi.com/?word={}", keyword),
        "rakuten" => {
            let base = std::env::var("RAKUTEN_SEARCH_BASE")
                .unwrap_or_else(|_| "https://search.rakuten.co.jp/search/mall/".to_string());
            format!("{}{}/", base, keyword)
        }
        _ => String::new(),
    }
}

fn provider_configured(provider: &Provider, cfg: &SearchConfig) -> bool {
    match provider.id {
        "amazon" => !cfg.key.is_empty(),
        "rakuten" => !cfg.rakuten_app_id.is_empty(),
        "yodobashi" => cfg.yodobashi_via_jina,
        _ => false,
    }
}

fn providers_json(cfg: &SearchConfig, q: &str, include_search_url: bool) -> Vec<Value> {
    PROVIDERS
        .iter()
        .map(|p| {
            let configured = provider_configured(p, cfg);
            let mut obj = Map::new();
            obj.insert("id".to_string(), json!(p.id));
            obj.insert("label".to_string(), json!(p.label));
            obj.insert("store".to_string(), json!(p.store));
            obj.insert("color".to_string(), json!(p.color));
            obj.insert(
                "kind".to_string(),
                json!(if configured { "api" } else { "link" }),
            );
            obj.insert("configured".to_string(), json!(configured));
            if include_search_url {
                obj.insert("searchUrl".to_string(), json!(direct_search_url(p.id, q)));
            }
            Value::Object(obj)
        })
        .collect()
}

pub fn get_status(state: &Shared) -> Value {
    let cfg = get_config(&state.data_dir);
    let mut notices: Vec<String> = Vec::new();
    if cfg.key.is_empty() {
        notices.push("EASYPARSER_API_KEY を設定すると Amazon の商品検索が利用できます。".to_string());
    }
    if cfg.rakuten_app_id.is_empty() {
        notices.push("RAKUTEN_APP_ID を設定すると 楽天 の商品検索が利用できます。".to_string());
    }
    if cfg.yodobashi_via_jina {
        notices.push(
            "ヨドバシ.com は r.jina.ai 経由で検索結果を取得します (接続できなかった場合は直接検索リンクを表示します)。"
                .to_string(),
        );
    } else {
        notices.push(
            "ヨドバシ.com は設定で「r.jina.ai 経由でヨドバシ.comに接続する」を有効にすると検索結果を取得できます。"
                .to_string(),
        );
    }
    let credits = state.last_credits.lock().unwrap().clone();
    json!({
        "configured": {
            "amazon": !cfg.key.is_empty(),
            "rakuten": !cfg.rakuten_app_id.is_empty(),
            "yodobashi": cfg.yodobashi_via_jina,
        },
        "providers": providers_json(&cfg, "", false),
        "credits": credits,
        "showImages": get_settings(&state.data_dir)["showImages"],
        "notices": notices,
    })
}

fn redact(text: &str, cfg: &SearchConfig) -> String {
    let mut out = text.to_string();
    for secret in [&cfg.key, &cfg.rakuten_app_id] {
        if !secret.is_empty() {
            out = out.replace(secret.as_str(), "***");
        }
    }
    out
}

async fn fetch_text(url: &str, cfg: &SearchConfig, accept_json: bool) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(cfg.timeout.max(0.0) as u64))
        .build()
        .map_err(|e| e.to_string())?;
    let mut request = client.get(url);
    if accept_json {
        request = request.header(reqwest::header::ACCEPT, "application/json");
    }
    let response = request.send().await.map_err(|e| {
        // URL (キー含む) がエラー文に混ざらないよう、種別だけを返す
        if e.is_timeout() {
            "タイムアウトしました".to_string()
        } else if e.is_connect() {
            "接続に失敗しました".to_string()
        } else {
            "通信に失敗しました".to_string()
        }
    })?;
    let status = response.status();
    let text = response.text().await.map_err(|_| "応答の取得に失敗しました".to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    Ok(text)
}

async fn fetch_json(url: &str, cfg: &SearchConfig) -> Result<Value, String> {
    let text = fetch_text(url, cfg, true).await?;
    let parsed: Option<Value> = if text.is_empty() {
        None
    } else {
        serde_json::from_str(&text).ok()
    };
    match parsed {
        Some(v) if v.is_object() => Ok(v),
        _ => Err("JSON 応答を取得できませんでした".to_string()),
    }
}

/* ---------- 値の取り出し ---------- */

fn pick<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let map = obj.as_object()?;
    for key in keys {
        if let Some(value) = map.get(*key) {
            if !value.is_null() && value != &Value::String(String::new()) {
                return Some(value);
            }
        }
    }
    None
}

fn number_from(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()),
        Some(Value::String(s)) => {
            let cleaned = s.replace(',', "");
            // -?\d+(?:\.\d+)? の最初のマッチ
            let bytes = cleaned.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                let start = i;
                if bytes[i] == b'-' {
                    i += 1;
                }
                let digits_start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i > digits_start {
                    let mut end = i;
                    if i < bytes.len() && bytes[i] == b'.' {
                        let mut j = i + 1;
                        while j < bytes.len() && bytes[j].is_ascii_digit() {
                            j += 1;
                        }
                        if j > i + 1 {
                            end = j;
                        }
                    }
                    return cleaned[start..end].parse::<f64>().ok();
                }
                i = start + 1;
            }
            None
        }
        _ => None,
    }
}

fn safe_external_url(value: Option<&Value>) -> Option<String> {
    let text = js_string(value).trim().to_string();
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(text)
    } else {
        None
    }
}

fn extract_asin(value: Option<&Value>) -> Option<String> {
    let text = js_string(value);
    let lower = text.to_ascii_lowercase();
    for marker in ["/dp/", "/gp/product/", "/asin/"] {
        if let Some(pos) = lower.find(marker) {
            let rest = &text[pos + marker.len()..];
            let candidate: String = rest.chars().take(10).collect();
            let after = rest.chars().nth(10);
            if candidate.len() == 10
                && candidate.chars().all(|c| c.is_ascii_alphanumeric())
                && matches!(after, None | Some('/') | Some('?') | Some('#'))
            {
                return Some(candidate.to_uppercase());
            }
        }
    }
    for marker in ["?asin=", "&asin="] {
        if let Some(pos) = lower.find(marker) {
            let rest = &text[pos + marker.len()..];
            let candidate: String = rest.chars().take(10).collect();
            let after = rest.chars().nth(10);
            if candidate.len() == 10
                && candidate.chars().all(|c| c.is_ascii_alphanumeric())
                && matches!(after, None | Some('&') | Some('#'))
            {
                return Some(candidate.to_uppercase());
            }
        }
    }
    let trimmed = text.trim();
    if trimmed.len() == 10 && trimmed.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(trimmed.to_uppercase());
    }
    None
}

struct PriceInfo {
    jpy: Option<i64>,
}

fn price_info(row: &Value, cfg: &SearchConfig) -> PriceInfo {
    let candidate = pick(
        row,
        &[
            "price",
            "price_info",
            "buybox_winner",
            "buyBox",
            "buybox",
            "lowest_price",
            "offer",
            "offers",
        ],
    );
    let mut raw: Option<Value> = candidate.cloned();
    let mut currency = "JPY".to_string();
    if let Some(Value::Object(_)) = candidate {
        let obj = candidate.unwrap();
        raw = pick(
            obj,
            &["value", "raw", "amount", "price", "min", "lowest", "formatted", "display"],
        )
        .cloned();
        currency = js_string(pick(obj, &["currency", "currency_code", "currencyCode", "symbol"]));
        if currency.is_empty() {
            currency = "JPY".to_string();
        }
    }
    let mut from_usd_field = false;
    if raw.is_none() {
        raw = pick(row, &["price_value", "priceValue", "price_usd", "priceUsd", "priceJpy"])
            .cloned();
        from_usd_field = pick(row, &["price_usd", "priceUsd"]).is_some();
    }
    let value = number_from(raw.as_ref());
    let raw_text = js_string(raw.as_ref());
    let is_usd = from_usd_field || currency.to_uppercase() == "USD" || raw_text.contains('$');
    let jpy = value.map(|v| {
        if is_usd {
            (v * cfg.usd_jpy).round() as i64
        } else {
            v.round() as i64
        }
    });
    PriceInfo { jpy }
}

fn resolve_image_url(value: Option<&Value>) -> Option<String> {
    let text = js_string(value).trim().to_string();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(text);
    }
    if let Some(rest) = text.strip_prefix("//") {
        return Some(format!("https://{}", rest));
    }
    if text.len() >= 6
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '\\' | '-' | '_'))
    {
        return Some(format!("https://m.media-amazon.com/images/I/{}.jpg", text));
    }
    None
}

fn image_from(row: &Value) -> Option<String> {
    let candidates = [
        pick(row, &["main_image", "mainImage"]),
        pick(row, &["image", "image_url", "imageUrl", "thumbnail", "thumb_image", "media"]),
    ];
    for candidate in candidates.into_iter().flatten() {
        match candidate {
            Value::String(_) => {
                if let Some(url) = resolve_image_url(Some(candidate)) {
                    return Some(url);
                }
            }
            Value::Object(_) => {
                let inner = pick(
                    candidate,
                    &[
                        "link", "url", "imageUrl", "image_url", "image", "thumbnail", "large",
                        "medium", "id",
                    ],
                );
                if let Some(url) = resolve_image_url(inner) {
                    return Some(url);
                }
            }
            _ => {}
        }
    }
    if let Some(Value::Array(images)) = pick(row, &["images", "imageUrls", "mediumImageUrls"]) {
        for first in images.iter().take(3) {
            match first {
                Value::String(_) => {
                    if let Some(url) = resolve_image_url(Some(first)) {
                        return Some(url);
                    }
                }
                Value::Object(_) => {
                    let inner =
                        pick(first, &["link", "url", "imageUrl", "image_url", "image", "id"]);
                    if let Some(url) = resolve_image_url(inner) {
                        return Some(url);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn format_yen(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut grouped = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("¥{}{}", if negative { "-" } else { "" }, grouped)
}

fn make_item(
    provider: &Provider,
    row: &Value,
    index: usize,
    cfg: &SearchConfig,
    external_id: Option<String>,
) -> Value {
    let asin = extract_asin(pick(row, &["asin", "ASIN", "product_id", "productId"]));
    let url = safe_external_url(pick(
        row,
        &["url", "link", "product_url", "productUrl", "itemUrl"],
    ));
    let resolved_asin = asin.or_else(|| extract_asin(url.as_ref().map(|u| Value::String(u.clone())).as_ref()));
    let price = price_info(row, cfg);
    let rating = number_from(pick(
        row,
        &["rating", "stars", "review_rating", "reviewAverage"],
    ));
    let reviews = number_from(pick(
        row,
        &["ratings_total", "reviews", "review_count", "reviewCount", "num_reviews"],
    ));
    let id_suffix = resolved_asin
        .clone()
        .or_else(|| external_id.clone())
        .unwrap_or_else(|| index.to_string());
    let title_raw = pick(row, &["title", "name", "product_title", "itemName"]);
    let title = match title_raw {
        Some(v) => {
            let s = js_string(Some(v));
            if s.is_empty() {
                "商品名なし".to_string()
            } else {
                s
            }
        }
        None => "商品名なし".to_string(),
    };
    let brand = pick(row, &["brand", "manufacturer", "shopName"]).cloned().unwrap_or(Value::Null);
    let final_url = url.or_else(|| {
        resolved_asin
            .as_ref()
            .map(|asin| format!("https://www.amazon.co.jp/dp/{}", asin))
    });
    json!({
        "id": format!("{}:{}", provider.id, id_suffix),
        "provider": provider.id,
        "providerLabel": provider.label,
        "store": provider.store,
        "asin": resolved_asin,
        "externalId": external_id,
        "title": title,
        "brand": brand,
        "imageUrl": image_from(row),
        "price": price.jpy,
        "priceText": match price.jpy {
            Some(v) => format!("目安 {}", format_yen(v)),
            None => "価格不明".to_string(),
        },
        "estimate": true,
        "rating": rating.map(js_number),
        "reviews": reviews.map(js_number),
        "url": final_url,
    })
}

/* ---------- Amazon (Easyparser SEARCH) ---------- */

fn credits_from(json_value: &Value) -> Option<Value> {
    let info = json_value.get("request_info")?;
    let remaining = info.get("credits_remaining");
    let reset_at = info.get("credits_reset_at");
    if remaining.map(|v| v.is_null()).unwrap_or(true)
        && reset_at.map(|v| v.is_null() || v == &Value::String(String::new())).unwrap_or(true)
    {
        return None;
    }
    Some(json!({
        "remaining": remaining.and_then(|v| number_from(Some(v))).map(js_number),
        "resetAt": reset_at.cloned().unwrap_or(Value::Null),
    }))
}

fn collect_amazon_rows(json_value: &Value) -> Vec<Value> {
    let result = json_value.get("result").unwrap_or(json_value);
    let search = result.get("search").unwrap_or(result);
    let containers: Vec<Option<&Value>> = vec![
        search.get("products"),
        search.get("items"),
        search.get("results"),
        search.get("search_results"),
        search.get("data").and_then(|d| d.get("products")),
        search.get("data").and_then(|d| d.get("items")),
        result.get("products"),
        result.get("items"),
        result.get("results"),
    ];
    let mut rows: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for container in containers.into_iter().flatten() {
        let items = match container.as_array() {
            Some(items) => items,
            None => continue,
        };
        for row in items {
            if !row.is_object() {
                continue;
            }
            let title = pick(row, &["title", "name", "product_title"]);
            let asin = extract_asin(pick(row, &["url", "link", "product_url"]));
            if title.is_none() && asin.is_none() {
                continue;
            }
            let key = js_string(
                pick(row, &["asin", "ASIN", "product_id", "productId"])
                    .or(title)
                    .or_else(|| asin.as_ref().map(|_| row.get("asin")).flatten()),
            );
            let key = if key.is_empty() {
                asin.clone().unwrap_or_default()
            } else {
                key
            };
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            rows.push(row.clone());
        }
    }
    rows
}

async fn run_amazon(
    q: &str,
    cfg: &SearchConfig,
) -> Result<(Vec<Value>, Option<Value>), String> {
    let params = [
        ("api_key", cfg.key.as_str()),
        ("platform", "AMZ"),
        ("operation", "SEARCH"),
        ("domain", ".co.jp"),
        ("language", "ja_JP"),
        ("currency", "jpy"),
        ("keyword", q),
    ]
    .iter()
    .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
    .collect::<Vec<_>>()
    .join("&");
    let separator = if cfg.endpoint.contains('?') { "&" } else { "?" };
    let json_value = fetch_json(&format!("{}{}{}", cfg.endpoint, separator, params), cfg).await?;
    if let Some(info) = json_value.get("request_info") {
        if info.get("success") == Some(&Value::Bool(false)) {
            let details = info
                .get("error_details")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .map(|d| {
                            pick(d, &["message", "detail", "description"])
                                .map(|v| js_string(Some(v)))
                                .unwrap_or_else(|| js_string(Some(d)))
                        })
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default();
            return Err(if details.is_empty() {
                "Easyparser が検索を処理できませんでした".to_string()
            } else {
                details
            });
        }
    }
    let credits = credits_from(&json_value);
    let rows = collect_amazon_rows(&json_value);
    let provider = &PROVIDERS[0];
    let items = rows
        .iter()
        .take(RESULT_LIMIT)
        .enumerate()
        .map(|(index, row)| make_item(provider, row, index, cfg, None))
        .collect();
    Ok((items, credits))
}

/* ---------- 楽天 ---------- */

async fn run_rakuten(q: &str, cfg: &SearchConfig) -> Result<(Vec<Value>, Option<Value>), String> {
    let params = [
        ("applicationId", cfg.rakuten_app_id.as_str()),
        ("keyword", q),
        ("format", "json"),
        ("hits", &RESULT_LIMIT.to_string()),
    ]
    .iter()
    .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
    .collect::<Vec<_>>()
    .join("&");
    let separator = if cfg.rakuten_endpoint.contains('?') { "&" } else { "?" };
    let json_value =
        fetch_json(&format!("{}{}{}", cfg.rakuten_endpoint, separator, params), cfg).await?;
    let provider = &PROVIDERS[1];
    let mut items = Vec::new();
    if let Some(entries) = json_value.get("Items").and_then(|v| v.as_array()) {
        for entry in entries.iter() {
            if items.len() >= RESULT_LIMIT {
                break;
            }
            let item = match entry.get("Item") {
                Some(item) if !item.is_null() => item,
                _ => continue,
            };
            let external_id = js_string(item.get("itemCode"));
            let row = json!({
                "title": item.get("itemName").cloned().unwrap_or(Value::Null),
                "brand": item.get("shopName").cloned().unwrap_or(Value::Null),
                "price": item.get("itemPrice").cloned().unwrap_or(Value::Null),
                "url": item.get("itemUrl").cloned().unwrap_or(Value::Null),
                "rating": item.get("reviewAverage").cloned().unwrap_or(Value::Null),
                "reviews": item.get("reviewCount").cloned().unwrap_or(Value::Null),
                "image": item.get("imageUrl").cloned().unwrap_or(Value::Null),
                "images": item.get("mediumImageUrls").cloned().unwrap_or(Value::Null),
            });
            let index = items.len();
            items.push(make_item(
                provider,
                &row,
                index,
                cfg,
                if external_id.is_empty() { None } else { Some(external_id) },
            ));
        }
    }
    Ok((items, None))
}

/* ---------- ヨドバシ.com (r.jina.ai) ---------- */

struct YodobashiRow {
    id: String,
    title: Option<String>,
    brand: Option<String>,
    price: Option<f64>,
    reviews: Option<f64>,
    image: Option<String>,
    url: String,
}

fn find_count_line(line: &str) -> Option<usize> {
    // /件中\d+件から\d+件までを表示/ に一致し、(\d+)件中 の件数を返す
    let pos = line.find("件中")?;
    let before: String = line[..pos].chars().rev().take_while(|c| c.is_ascii_digit()).collect();
    if before.is_empty() {
        return None;
    }
    let count: String = before.chars().rev().collect();
    let rest = &line[pos + "件中".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &rest[digits.len()..];
    let rest = rest.strip_prefix("件から")?;
    let digits2: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits2.is_empty() {
        return None;
    }
    let rest = &rest[digits2.len()..];
    if !rest.starts_with("件までを表示") {
        return None;
    }
    count.parse().ok()
}

fn find_product_link(line: &str) -> Option<(String, String)> {
    // https?://www.yodobashi.com/product/(\d+)/
    for scheme in ["https://www.yodobashi.com/product/", "http://www.yodobashi.com/product/"] {
        if let Some(pos) = line.find(scheme) {
            let rest = &line[pos + scheme.len()..];
            let id: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !id.is_empty() && rest[id.len()..].starts_with('/') {
                let url = format!("{}{}/", scheme, id);
                return Some((id, url));
            }
        }
    }
    None
}

fn find_reviews(line: &str) -> Option<f64> {
    // userEvaluation\)[^0-9]*(\d+)
    let pos = line.find("userEvaluation)")?;
    let rest = &line[pos + "userEvaluation)".len()..];
    let digits_start = rest.find(|c: char| c.is_ascii_digit())?;
    // [^0-9]* は改行を跨がない前提 (行単位)
    let digits: String = rest[digits_start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn parse_yodobashi_text(text: &str) -> Result<Vec<YodobashiRow>, String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|line| find_count_line(line).is_some());
    let start = match start {
        Some(s) => s,
        None => return Err("検索結果の一覧が見つかりませんでした".to_string()),
    };
    let expected = find_count_line(lines[start]).unwrap_or(RESULT_LIMIT);
    let mut rows: Vec<YodobashiRow> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for line in &lines[start + 1..] {
        if let Some((id, url)) = find_product_link(line) {
            if seen.contains(&id) {
                if let Some(current) = rows.last_mut() {
                    if current.reviews.is_none() {
                        current.reviews = find_reviews(line);
                    }
                }
                continue;
            }
            seen.push(id.clone());
            let mut row = YodobashiRow {
                id,
                title: None,
                brand: None,
                price: None,
                reviews: None,
                image: None,
                url,
            };
            // 画像 URL と alt テキスト (商品名)
            for scheme in ["https://image.yodobashi.com/", "http://image.yodobashi.com/"] {
                if let Some(pos) = line.find(scheme) {
                    let rest = &line[pos..];
                    let end = rest
                        .find(|c: char| c == ')' || c.is_whitespace())
                        .unwrap_or(rest.len());
                    row.image = Some(rest[..end].to_string());
                    if let (Some(alt_start), Some(alt_end)) =
                        (line[..pos].rfind("!["), line[..pos].rfind("]("))
                    {
                        if alt_end > alt_start {
                            let alt = &line[alt_start + 2..alt_end];
                            let alt = strip_image_prefix(alt).trim().to_string();
                            if !alt.is_empty() {
                                row.title = Some(alt);
                            }
                        }
                    }
                    break;
                }
            }
            rows.push(row);
            continue;
        }
        let current = match rows.last_mut() {
            Some(c) => c,
            None => continue,
        };
        if current.price.is_none() {
            if let Some(pos) = line.find('￥') {
                let rest = line[pos + '￥'.len_utf8()..].trim_start();
                let digits: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == ',')
                    .collect();
                if digits.chars().any(|c| c.is_ascii_digit()) {
                    current.price = digits.replace(',', "").parse().ok();
                }
            }
        }
        if current.brand.is_none() {
            // ^\[([^\]]+)\]\(https?://www\.yodobashi\.com/\?mkrbrnds=
            if let Some(rest) = line.strip_prefix('[') {
                if let Some(end) = rest.find(']') {
                    let after = &rest[end + 1..];
                    if after.starts_with("(https://www.yodobashi.com/?mkrbrnds=")
                        || after.starts_with("(http://www.yodobashi.com/?mkrbrnds=")
                    {
                        current.brand = Some(rest[..end].trim().to_string());
                    }
                }
            }
        }
        if current.reviews.is_none() {
            current.reviews = find_reviews(line);
        }
    }
    rows.truncate(expected);
    Ok(rows)
}

fn strip_image_prefix(alt: &str) -> &str {
    // /^Image\s+\d+:\s*/i
    let lower = alt.to_ascii_lowercase();
    if lower.starts_with("image") {
        let rest = &alt[5..];
        let rest_trimmed = rest.trim_start();
        if rest_trimmed.len() < rest.len() {
            let digits: String =
                rest_trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                let after = &rest_trimmed[digits.len()..];
                if let Some(after) = after.strip_prefix(':') {
                    return after.trim_start();
                }
            }
        }
    }
    alt
}

async fn run_yodobashi(q: &str, cfg: &SearchConfig) -> Result<(Vec<Value>, Option<Value>), String> {
    let target = format!("{}{}", YODOBASHI_SEARCH_BASE, encode_uri_component(q));
    let text = fetch_text(&format!("{}{}", JINA_BASE, target), cfg, false).await?;
    let rows = parse_yodobashi_text(&text)?;
    let provider = &PROVIDERS[2];
    let items = rows
        .iter()
        .take(RESULT_LIMIT)
        .enumerate()
        .map(|(index, row)| {
            let value_row = json!({
                "title": row.title,
                "brand": row.brand,
                "price": row.price.map(js_number),
                "url": row.url,
                "image": row.image,
                "reviews": row.reviews.map(js_number),
            });
            make_item(provider, &value_row, index, cfg, Some(row.id.clone()))
        })
        .collect();
    Ok((items, None))
}

/* ---------- 横断検索 ---------- */

pub async fn search(state: &Shared, q: &str, provider: &str) -> Value {
    let cfg = get_config(&state.data_dir);
    let query = q.trim().to_string();
    let mut notices: Vec<String> = Vec::new();
    let mut items: Vec<Value> = Vec::new();
    let external_links: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "label": p.label,
                "store": p.store,
                "url": direct_search_url(p.id, &query),
            })
        })
        .collect();

    let build_response = |notices: Vec<String>, items: Vec<Value>, credits: Option<Value>| {
        json!({
            "query": query,
            "provider": provider,
            "providers": providers_json(&cfg, &query, false),
            "credits": credits,
            "notices": notices,
            "items": items,
            "externalLinks": external_links,
        })
    };

    if query.is_empty() {
        notices.push("キーワードを入力してください。".to_string());
        let credits = state.last_credits.lock().unwrap().clone();
        return build_response(notices, items, credits);
    }

    let selected: Vec<&Provider> = PROVIDERS
        .iter()
        .filter(|p| provider == "all" || p.id == provider)
        .collect();
    if selected.is_empty() {
        notices.push("不明な検索サイトです。".to_string());
        let credits = state.last_credits.lock().unwrap().clone();
        return build_response(notices, items, credits);
    }

    // 設定済みサイトは並行して取得する (Node版の Promise.all 相当)
    let mut handles = Vec::new();
    for target in &selected {
        if !provider_configured(target, &cfg) {
            if target.id == "yodobashi" {
                notices.push(
                    "ヨドバシ.com は設定で「r.jina.ai 経由でヨドバシ.comに接続する」を有効にすると検索結果を取得できます (現在は直接検索リンクを表示します)。"
                        .to_string(),
                );
            } else {
                notices.push(format!(
                    "{} は API 未設定のため直接検索リンクを表示します。",
                    target.label
                ));
            }
            continue;
        }
        let cfg_clone = cfg.clone();
        let query_clone = query.clone();
        let id = target.id;
        let label = target.label;
        handles.push(tokio::spawn(async move {
            let result = match id {
                "amazon" => run_amazon(&query_clone, &cfg_clone).await,
                "yodobashi" => run_yodobashi(&query_clone, &cfg_clone).await,
                _ => run_rakuten(&query_clone, &cfg_clone).await,
            };
            (id, label, result)
        }));
    }

    for handle in handles {
        match handle.await {
            Ok((_id, _label, Ok((found, credits)))) => {
                if let Some(credits) = credits {
                    *state.last_credits.lock().unwrap() = Some(credits);
                }
                items.extend(found);
            }
            Ok((id, label, Err(message))) => {
                let message = redact(&message, &cfg);
                if id == "yodobashi" {
                    notices.push(format!(
                        "ヨドバシ.com への接続に失敗したため、直接検索リンクを表示します ({})。",
                        message
                    ));
                } else {
                    notices.push(format!("{} の検索に失敗しました: {}", label, message));
                }
            }
            Err(_) => {}
        }
    }

    let credits = state.last_credits.lock().unwrap().clone();
    build_response(notices, items, credits)
}
