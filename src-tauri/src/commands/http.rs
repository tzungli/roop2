use std::collections::HashMap;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use crate::commands::metadata::{limiter_for_url, HostError};

#[derive(Debug, Deserialize)]
pub struct NativeHttpRequest {
    pub url: String,
    pub method: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    pub body: Option<String>,
    pub timeout_ms: Option<u64>,
    /// Lets requests of open pages go first where a service has a queue.
    #[serde(default)]
    pub background: bool,
}

#[derive(Debug, Serialize)]
pub struct NativeHttpResponse {
    pub status: u16,
    pub ok: bool,
    pub headers: HashMap<String, String>,
    pub body: String,
}

static SHARED_HTTP_CLIENT: std::sync::LazyLock<reqwest::Client> =
    std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(std::time::Duration::from_secs(60))
            .connect_timeout(std::time::Duration::from_secs(8))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    });

pub fn shared_http_client() -> &'static reqwest::Client {
    &SHARED_HTTP_CLIENT
}

/// Lenient UTF-8 base64 decoder supporting URL-safe `-`/`_` and ignoring whitespace/unpadded tails.
pub fn decode_base64_utf8_lenient(b64: &str) -> String {
    let mut vals = Vec::with_capacity(b64.len());
    for b in b64.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                vals.push(255u8);
                continue;
            }
            _ => continue,
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    for chunk in vals.chunks(4) {
        if chunk.len() < 2 || chunk[0] == 255 || chunk[1] == 255 {
            break;
        }
        let b0 = chunk[0];
        let b1 = chunk[1];
        out.push((b0 << 2) | (b1 >> 4));
        if chunk.len() > 2 && chunk[2] != 255 {
            let b2 = chunk[2];
            out.push((b1 << 4) | (b2 >> 2));
            if chunk.len() > 3 && chunk[3] != 255 {
                let b3 = chunk[3];
                out.push((b2 << 6) | b3);
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strict standard UTF-8 base64 decoder ignoring ASCII whitespace, returning `None` on invalid bytes or UTF-8.
pub fn decode_base64_utf8_strict(input: &str) -> Option<String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut map = [255u8; 256];
    for (i, &b) in TABLE.iter().enumerate() {
        map[b as usize] = i as u8;
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for &b in &clean {
        if b == b'=' {
            break;
        }
        let val = map[b as usize];
        if val == 255 {
            return None;
        }
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    String::from_utf8(out).ok()
}

#[tauri::command]
pub async fn native_http_request(
    request: NativeHttpRequest,
) -> Result<NativeHttpResponse, String> {
    let timeout = std::time::Duration::from_millis(request.timeout_ms.unwrap_or(20000));
    let client = shared_http_client();

    let method = match request.method.as_deref().unwrap_or("GET").to_uppercase().as_str() {
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "DELETE" => reqwest::Method::DELETE,
        "PATCH" => reqwest::Method::PATCH,
        "HEAD" => reqwest::Method::HEAD,
        _ => reqwest::Method::GET,
    };

    let mut req_builder = client.request(method, &request.url).timeout(timeout);

    // Default User-Agent if not provided
    let mut has_ua = false;
    if let Some(headers) = request.headers {
        let mut header_map = HeaderMap::new();
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("user-agent") {
                has_ua = true;
            }
            if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(&v)) {
                header_map.insert(name, val);
            }
        }
        req_builder = req_builder.headers(header_map);
    }

    if !has_ua {
        req_builder = req_builder.header(
            "User-Agent",
            concat!(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36 rooPlayer/",
                env!("CARGO_PKG_VERSION")
            ),
        );
    }

    if let Some(body) = request.body {
        req_builder = req_builder.body(body);
    }

    let _online = crate::commands::net_activity::begin_for(&request.url);
    let resp = match limiter_for_url(&request.url) {
        Some(limiter) => match limiter.send(req_builder, request.background).await {
            Ok(resp) => resp,
            Err(HostError::Busy) => {
                return Ok(NativeHttpResponse { status: 429, ok: false, headers: HashMap::new(), body: String::new() })
            }
            Err(HostError::Network) => return Err("Native HTTP send failed".to_string()),
        },
        None => req_builder
            .send()
            .await
            .map_err(|e| format!("Native HTTP send failed: {}", e))?,
    };

    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    if !ok && status != 404 {
        tracing::warn!("[Online] HTTP {status} from {}", request.url);
    }

    let mut resp_headers = HashMap::new();
    for (name, val) in resp.headers() {
        if let Ok(v_str) = val.to_str() {
            resp_headers.insert(name.as_str().to_string(), v_str.to_string());
        }
    }

    let body = resp.text().await.map_err(|e| format!("Failed to read response body: {}", e))?;

    Ok(NativeHttpResponse {
        status,
        ok,
        headers: resp_headers,
        body,
    })
}
