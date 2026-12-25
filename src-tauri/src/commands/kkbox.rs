use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use crate::commands::http::shared_http_client;

// Supplied at build time by build.rs (environment variable or the git-ignored `.env`).
// Never write the values here: this repository is public.
const KKBOX_CLIENT_ID: Option<&str> = option_env!("KKBOX_CLIENT_ID");
const KKBOX_CLIENT_SECRET: Option<&str> = option_env!("KKBOX_CLIENT_SECRET");
const KKBOX_KEY_REJECTED: &str = "KKBOX 金鑰無效或已停用，請更新 rooPlayer";
const KKBOX_WIDGET_FALLBACK_TOKEN: &str = "cZymbQ8NVO59NbJg-xs0rw==";

#[derive(Default)]
struct KkboxAuthCache {
    access_token: Option<String>,
    expires_at: Option<Instant>,
    widget_token: Option<String>,
    widget_expires_at: Option<Instant>,
}

static KKBOX_CACHE: LazyLock<RwLock<KkboxAuthCache>> = LazyLock::new(|| RwLock::new(KkboxAuthCache::default()));

/// Returns the id/secret pair, treating a missing or blank value as "not built in".
fn require_credentials<'a>(
    id: Option<&'a str>,
    secret: Option<&'a str>,
) -> Result<(&'a str, &'a str), String> {
    let present = |v: Option<&'a str>| v.map(str::trim).filter(|s| !s.is_empty());
    match (present(id), present(secret)) {
        (Some(id), Some(secret)) => Ok((id, secret)),
        _ => Err("此版本未內建 KKBOX 金鑰".to_string()),
    }
}

async fn get_kkbox_access_token() -> Result<String, String> {
    {
        let r = KKBOX_CACHE.read().await;
        if let (Some(ref tok), Some(exp)) = (&r.access_token, r.expires_at) {
            if Instant::now() + Duration::from_secs(60) < exp {
                return Ok(tok.clone());
            }
        }
    }

    let (client_id, client_secret) = require_credentials(KKBOX_CLIENT_ID, KKBOX_CLIENT_SECRET)?;
    let client = shared_http_client();
    let form_body = format!(
        "grant_type=client_credentials&client_id={}&client_secret={}",
        urlencoding::encode(client_id),
        urlencoding::encode(client_secret)
    );
    let resp = client
        .post("https://account.kkbox.com/oauth2/token")
        .timeout(Duration::from_secs(10))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|e| format!("KKBOX auth error: {}", e))?;

    if matches!(resp.status().as_u16(), 400 | 401) {
        return Err(KKBOX_KEY_REJECTED.to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("KKBOX Auth HTTP {}", resp.status().as_u16()));
    }

    let json: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    // KKBOX answers a wrong or revoked key with HTTP 200 and {"error":"invalid_client"}.
    if json.get("error").and_then(|v| v.as_str()) == Some("invalid_client") {
        return Err(KKBOX_KEY_REJECTED.to_string());
    }
    let tok = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "KKBOX Auth missing access_token".to_string())?
        .to_string();
    let expires_in = json.get("expires_in").and_then(|v| v.as_u64()).unwrap_or(2_592_000);

    let mut w = KKBOX_CACHE.write().await;
    w.access_token = Some(tok.clone());
    w.expires_at = Some(Instant::now() + Duration::from_secs(expires_in));
    Ok(tok)
}

#[tauri::command]
pub async fn kkbox_api(endpoint: String, _territory: Option<String>) -> Result<serde_json::Value, String> {
    if crate::commands::metadata::kkbox_is_cooling_down() {
        return Err("KKBOX 暫時限制查詢次數，請稍後再試".to_string());
    }
    let _online = crate::commands::net_activity::begin();
    let token = get_kkbox_access_token().await?;
    let url = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        endpoint
    } else {
        format!("https://api.kkbox.com/v1.1{}", endpoint)
    };
    let resp = shared_http_client()
        .get(&url)
        .timeout(Duration::from_secs(12))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .map_err(|e| format!("KKBOX API request failed: {}", e))?;

    if matches!(resp.status().as_u16(), 429 | 503) {
        let asked = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok());
        crate::commands::metadata::KKBOX_LIMITER.trigger_cooldown(asked.unwrap_or(60).clamp(30, 900) * 1000);
    }

    if !resp.status().is_success() {
        return Err(format!("KKBOX API HTTP {}", resp.status().as_u16()));
    }
    resp.json::<serde_json::Value>().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn kkbox_get_stream_url(track_id: String, territory: Option<String>) -> Result<String, String> {
    let terr = territory.unwrap_or_else(|| "TW".to_string());
    let client = shared_http_client();

    let mut widget_tok = {
        let r = KKBOX_CACHE.read().await;
        match (&r.widget_token, r.widget_expires_at) {
            (Some(ref t), Some(exp)) if Instant::now() < exp => Some(t.clone()),
            _ => None,
        }
    };

    if widget_tok.is_none() {
        let widget_url = format!(
            "https://widget.kkbox.com/v1/?id={}&type=song&terr={}",
            urlencoding::encode(&track_id),
            urlencoding::encode(&terr)
        );
        if let Ok(w_resp) = client.get(&widget_url).timeout(Duration::from_secs(8)).send().await {
            if let Ok(html) = w_resp.text().await {
                if let Some(pos) = html.find("&quot;accessToken&quot;:&quot;") {
                    let after = &html[pos + "&quot;accessToken&quot;:&quot;".len()..];
                    if let Some(end) = after.find("&quot;") {
                        let tok = after[..end].to_string();
                        if !tok.is_empty() {
                            let mut w = KKBOX_CACHE.write().await;
                            w.widget_token = Some(tok.clone());
                            w.widget_expires_at = Some(Instant::now() + Duration::from_secs(3600));
                            widget_tok = Some(tok);
                        }
                    }
                }
            }
        }
    }

    let token = widget_tok.unwrap_or_else(|| KKBOX_WIDGET_FALLBACK_TOKEN.to_string());
    let payload = serde_json::json!({
        "track_id": track_id,
        "access_token": token,
        "territory": terr,
    });

    let p_resp = client
        .post("https://api-web.kkbox.com.tw/v2/track-previews")
        .timeout(Duration::from_secs(10))
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", token))
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("KKBOX stream request failed: {}", e))?;

    if !p_resp.status().is_success() {
        return Err(format!("KKBOX Audio HTTP {}", p_resp.status().as_u16()));
    }

    let data: serde_json::Value = p_resp.json().await.map_err(|e| e.to_string())?;
    data.get("preview_url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .ok_or_else(|| "未回傳音訊串流網址".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_blank_credentials_are_reported() {
        for (id, secret) in [
            (None, None),
            (Some("id"), None),
            (None, Some("secret")),
            (Some("id"), Some("")),
            (Some("  "), Some("secret")),
        ] {
            assert_eq!(
                require_credentials(id, secret).unwrap_err(),
                "此版本未內建 KKBOX 金鑰"
            );
        }
    }

    #[test]
    fn credentials_are_trimmed() {
        assert_eq!(
            require_credentials(Some(" id "), Some("secret\n")),
            Ok(("id", "secret"))
        );
    }

    /// Checks the built-in key against KKBOX itself. Run it after changing the key:
    /// `cargo test -p rooplayer kkbox_key_works -- --ignored`
    #[tokio::test]
    #[ignore = "needs network and a KKBOX key"]
    async fn kkbox_key_works() {
        // Assert on the error only, so a failure can never print the access token.
        assert_eq!(get_kkbox_access_token().await.err(), None);
        let charts = kkbox_api("/charts?territory=TW".to_string(), None).await;
        assert_eq!(charts.err(), None);
    }
}
