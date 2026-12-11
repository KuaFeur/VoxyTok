use chrono::{DateTime, Utc};
use reqwest::{header, Client, StatusCode, Url};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveStatus {
    is_live: bool,
    room_id: Option<String>,
    started_at: Option<DateTime<Utc>>,
}

#[derive(Debug, FromRow)]
struct DueCreator {
    id: Uuid,
    username: String,
    monitoring_started_at: Option<DateTime<Utc>>,
    previous_is_live: Option<bool>,
    previous_room_id: Option<String>,
    webcast_cooling_down: bool,
}

#[derive(Debug)]
struct LiveStatusCheck {
    status: LiveStatus,
    shared_cooldown: Option<(String, i64, String)>,
}

fn json_status(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn find_live_room(value: &Value) -> Option<&Value> {
    if let Some(object) = value.as_object() {
        if let Some(room) = object.get("liveRoom")
            && room.get("status").and_then(json_status).is_some()
        {
            return Some(room);
        }
        // TikTok's public LIVE page embeds SIGI_STATE with an uppercase
        // LiveRoom key and stores status/roomId under liveRoomUserInfo.user.
        if let Some(live_room) = object.get("LiveRoom") {
            if let Some(user) = live_room.pointer("/liveRoomUserInfo/user")
                && user.get("status").and_then(json_status).is_some()
            {
                return Some(user);
            }
            if let Some(room) = live_room.pointer("/liveRoomUserInfo/liveRoom")
                && room.get("status").and_then(json_status).is_some()
            {
                return Some(room);
            }
        }
        if let Some(user_info) = object.get("liveRoomUserInfo")
            && let Some(room) = user_info.get("liveRoom")
            && room.get("status").and_then(json_status).is_some()
        {
            return Some(room);
        }
        for child in object.values() {
            if let Some(found) = find_live_room(child) {
                return Some(found);
            }
        }
    } else if let Some(array) = value.as_array() {
        for child in array {
            if let Some(found) = find_live_room(child) {
                return Some(found);
            }
        }
    }
    None
}

fn is_new_live_session(
    previous_is_live: Option<bool>,
    previous_room_id: Option<&str>,
    status: &LiveStatus,
    monitoring_started_at: Option<DateTime<Utc>>,
) -> bool {
    status.is_live
        && match previous_is_live {
            // On the first observation, emit only when TikTok provides a room
            // start time at or after monitoring was enabled. This avoids both
            // missing a newly-started LIVE and fabricating an event for an
            // already-live creator added to monitoring.
            None => status.started_at.zip(monitoring_started_at).is_some_and(
                |(started_at, monitored_at)| {
                    started_at >= monitored_at - chrono::Duration::seconds(5)
                },
            ),
            Some(false) => true,
            Some(true) => previous_room_id != status.room_id.as_deref(),
        }
}


fn should_confirm_live_room(
    previous_is_live: Option<bool>,
    previous_room_id: Option<&str>,
    status: &LiveStatus,
) -> bool {
    status.is_live
        && (previous_is_live != Some(true) || previous_room_id != status.room_id.as_deref())
}

fn parse_status_and_room(value: &Value) -> anyhow::Result<LiveStatus> {
    let room = find_live_room(value)
        .ok_or_else(|| anyhow::anyhow!("TikTok response does not contain a liveRoom status"))?;
    let status = room.get("status").and_then(json_status)
        .ok_or_else(|| anyhow::anyhow!("TikTok liveRoom status is missing or invalid"))?;
    // TikTokLive's current public-web client treats status 4 as the
    // sole offline state; other status values can represent an active room.
    // Keep that upstream behavior instead of rejecting unfamiliar live states.
    match status {
        4 => Ok(LiveStatus { is_live: false, room_id: None, started_at: None }),
        _ => {
            let room_id = room.get("roomId").or_else(|| room.get("id"))
                .or_else(|| value.pointer("/data/user/roomId"))
                .or_else(|| value.pointer("/webapp/user-detail/userInfo/user/roomId"))
                .or_else(|| value.pointer("/LiveRoom/liveRoomUserInfo/user/roomId"))
                .or_else(|| value.pointer("/LiveRoom/liveRoomUserInfo/liveRoom/roomId"))
                .and_then(|v| {
                    v.as_str().map(str::to_owned)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .filter(|value| !value.is_empty() && value != "0")
                .ok_or_else(|| anyhow::anyhow!("TikTok reports LIVE but did not provide a room ID"))?;
            let started_at = room.get("createTime").or_else(|| room.get("create_time"))
                .or_else(|| room.get("startTime")).or_else(|| room.get("start_time"))
                .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
                .and_then(|timestamp| DateTime::from_timestamp(timestamp, 0));
            Ok(LiveStatus { is_live: true, room_id: Some(room_id), started_at })
        }
    }
}

fn extract_embedded_state(html: &str) -> anyhow::Result<Value> {
    for marker in ["id=\"SIGI_STATE\"", "id=\"__UNIVERSAL_DATA_FOR_REHYDRATION__\"", "id=\"__FRONTITY_CONNECT_STATE__\""] {
        if let Some(marker_pos) = html.find(marker) {
            let script_start = html[marker_pos..].find('>')
                .map(|offset| marker_pos + offset + 1)
                .ok_or_else(|| anyhow::anyhow!("TikTok LIVE page has an invalid state script"))?;
            let script_end = html[script_start..].find("</script>")
                .map(|offset| script_start + offset)
                .ok_or_else(|| anyhow::anyhow!("TikTok LIVE page state script is not closed"))?;
            if let Ok(value) = serde_json::from_str::<Value>(html[script_start..script_end].trim()) {
                return Ok(value);
            }
        }
    }
    anyhow::bail!("TikTok LIVE page does not expose a parseable embedded state")
}

const TIKTOK_HTTP_PARAMS: &[(&str, &str)] = &[
    // These are HTTP web-client parameters, not the separate WebSocket
    // handshake parameters (identity/live_id/resp_content_type).
    ("aid", "1988"),
    ("app_language", "fr"),
    ("app_name", "tiktok_web"),
    ("browser_language", "fr-FR"),
    ("region", "FR"),
    ("device_platform", "web_pc"),
    ("user_is_login", "false"),
    ("webcast_language", "fr"),
    ("msToken", ""),
    ("staleTime", "600000"),
];

const TIKTOK_WEB_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36";

fn apply_tiktok_web_headers(
    request: reqwest::RequestBuilder,
    origin: &str,
    referer: &str,
) -> reqwest::RequestBuilder {
    request
        .header(header::ACCEPT, "text/html,application/json,application/protobuf")
        .header(header::USER_AGENT, TIKTOK_WEB_USER_AGENT)
        .header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(header::ORIGIN, origin)
        .header(header::REFERER, referer)
        .header(header::CACHE_CONTROL, "max-age=0")
}

async fn fetch_api_status(client: &Client, username: &str, base_url: &Url) -> anyhow::Result<LiveStatus> {
    let endpoint = base_url.join("/api-live/user/room/")?;
    let referer = base_url.join(&format!("/@{username}/live"))?;
    // Use the minimal HTTP parameter set from the public Rust room resolver.
    // Do not mix in WebSocket-only parameters or synthetic device/cookie values:
    // TikTok may reject those combinations with params_error.
    let response = apply_tiktok_web_headers(client.get(endpoint), base_url.origin().ascii_serialization().as_str(), referer.as_str())
        .query(TIKTOK_HTTP_PARAMS)
        .query(&[
            ("uniqueId", username),
            ("sourceType", "54"),
        ])
        .send().await?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = response.headers().get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()).unwrap_or("unknown");
        anyhow::bail!("TikTok LIVE status endpoint rate-limited the request (Retry-After: {retry_after})");
    }
    if status == StatusCode::FORBIDDEN {
        anyhow::bail!("TikTok LIVE status endpoint denied access (HTTP 403)");
    }
    if !status.is_success() {
        anyhow::bail!("TikTok LIVE status endpoint returned HTTP {status}");
    }
    let body: Value = response.json().await?;
    if let Some(code) = body.get("statusCode").and_then(json_status)
        && code != 0
    {
        let message = body.get("message").and_then(Value::as_str).unwrap_or("unknown upstream error");
        anyhow::bail!("TikTok LIVE status endpoint returned statusCode {code}: {message}");
    }
    parse_status_and_room(&body)
}



fn parse_room_alive(value: &Value) -> anyhow::Result<bool> {
    let rows = value.get("data").and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TikTok room check response has no data array"))?;
    let row = rows.first()
        .ok_or_else(|| anyhow::anyhow!("TikTok room check returned no room status"))?;
    row.get("alive").and_then(Value::as_bool)
        .ok_or_else(|| anyhow::anyhow!("TikTok room check returned no boolean alive status"))
}

fn find_json_value<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(object) = value.as_object() {
        if let Some(found) = object.get(key) { return Some(found); }
        for child in object.values() {
            if let Some(found) = find_json_value(child, key) { return Some(found); }
        }
    } else if let Some(array) = value.as_array() {
        for child in array {
            if let Some(found) = find_json_value(child, key) { return Some(found); }
        }
    }
    None
}

fn parse_room_started_at(value: &Value) -> Option<DateTime<Utc>> {
    let timestamp = find_json_value(value, "create_time")
        .or_else(|| find_json_value(value, "createTime"))
        .or_else(|| find_json_value(value, "start_time"))
        .or_else(|| find_json_value(value, "startTime"))
        .and_then(|value| value.as_i64().or_else(|| value.as_str().and_then(|text| text.parse::<i64>().ok())))?;
    let timestamp = if timestamp > 10_000_000_000 { timestamp / 1000 } else { timestamp };
    DateTime::from_timestamp(timestamp, 0)
}

async fn fetch_room_started_at(client: &Client, room_id: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
    let endpoint = Url::parse("https://webcast.tiktok.com/webcast/room/info")?;
    let response = apply_tiktok_web_headers(client.get(endpoint), "https://www.tiktok.com", "https://www.tiktok.com/")
        .query(TIKTOK_HTTP_PARAMS)
        .query(&[("room_id", room_id)])
        .send().await.map_err(|error| anyhow::anyhow!("TikTok room info request failed: {error}"))?;
    if response.status() == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = response.headers().get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()).unwrap_or("unknown");
        anyhow::bail!("TikTok room info is rate-limited (Retry-After: {retry_after})");
    }
    if response.status() == StatusCode::FORBIDDEN {
        anyhow::bail!("TikTok room info denied access (HTTP 403)");
    }
    if !response.status().is_success() {
        anyhow::bail!("TikTok room info returned HTTP {}", response.status());
    }
    let body: Value = response.json().await.map_err(|error| anyhow::anyhow!("TikTok room info response was not valid JSON: {error}"))?;
    Ok(parse_room_started_at(&body))
}

async fn ensure_first_observation_started_at(
    client: &Client,
    status: &mut LiveStatus,
    require_started_at: bool,
) -> anyhow::Result<()> {
    if !require_started_at || !status.is_live || status.started_at.is_some() {
        return Ok(());
    }
    let room_id = status.room_id.as_deref()
        .ok_or_else(|| anyhow::anyhow!("TikTok reports LIVE without a room ID for the first observation"))?;
    let started_at = tokio::time::timeout(Duration::from_secs(1), fetch_room_started_at(client, room_id)).await
        .map_err(|_| anyhow::anyhow!("TikTok room info timed out while resolving first LIVE observation"))??
        .ok_or_else(|| anyhow::anyhow!("TikTok room info did not provide a start timestamp for the first LIVE observation"))?;
    status.started_at = Some(started_at);
    Ok(())
}

async fn fetch_verified_room_status(client: &Client, room_id: &str, require_started_at: bool) -> anyhow::Result<LiveStatus> {
    let alive = tokio::time::timeout(Duration::from_secs(2), fetch_room_alive_status(client, room_id)).await
        .map_err(|_| anyhow::anyhow!("TikTok room check timed out after 2 seconds"))??;
    if !alive {
        return Ok(LiveStatus { is_live: false, room_id: None, started_at: None });
    }
    let started_at = if require_started_at {
        Some(
            tokio::time::timeout(Duration::from_secs(1), fetch_room_started_at(client, room_id)).await
                .map_err(|_| anyhow::anyhow!("TikTok room info timed out while resolving first LIVE observation"))??
                .ok_or_else(|| anyhow::anyhow!("TikTok room info did not provide a start timestamp for the first LIVE observation"))?
        )
    } else {
        None
    };
    Ok(LiveStatus { is_live: true, room_id: Some(room_id.to_owned()), started_at })
}
async fn fetch_room_alive_status(client: &Client, room_id: &str) -> anyhow::Result<bool> {
    let endpoint = Url::parse("https://webcast.tiktok.com/webcast/room/check_alive/")?;
    let origin = "https://www.tiktok.com";
    let referer = "https://www.tiktok.com/";
    let response = apply_tiktok_web_headers(client.get(endpoint), origin, referer)
        .query(TIKTOK_HTTP_PARAMS)
        .query(&[
            ("room_ids", room_id),
        ])
        .send().await?;
    if response.status() == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = response.headers().get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()).unwrap_or("unknown");
        anyhow::bail!("TikTok room check is rate-limited (Retry-After: {retry_after})");
    }
    if response.status() == StatusCode::FORBIDDEN {
        anyhow::bail!("TikTok room check denied access (HTTP 403)");
    }
    if !response.status().is_success() {
        anyhow::bail!("TikTok room check returned HTTP {}", response.status());
    }
    let body: Value = response.json().await?;
    parse_room_alive(&body)
}

async fn fetch_page_status(client: &Client, username: &str, base_url: &Url) -> anyhow::Result<LiveStatus> {
    let page_url = base_url.join(&format!("/@{username}/live"))?;
    let response = client.get(page_url)
        .header(header::USER_AGENT, TIKTOK_WEB_USER_AGENT)
        .header(header::ACCEPT, "text/html,application/xhtml+xml")
        .header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(header::REFERER, base_url.as_str())
        .header(header::CACHE_CONTROL, "max-age=0")
        .send().await?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = response.headers().get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()).unwrap_or("unknown");
        anyhow::bail!("TikTok LIVE page is rate-limited (Retry-After: {retry_after})");
    }
    if status == StatusCode::FORBIDDEN {
        anyhow::bail!("TikTok LIVE page is access-restricted (HTTP 403)");
    }
    if !status.is_success() {
        anyhow::bail!("TikTok LIVE page returned HTTP {status}");
    }
    let html = response.text().await?;
    let lower_html = html.to_ascii_lowercase();
    if lower_html.contains("_wafchallengeid")
        || (lower_html.contains("captcha") && !html.contains("SIGI_STATE")) {
        anyhow::bail!("TikTok LIVE page returned an access challenge");
    }
    parse_status_and_room(&extract_embedded_state(&html)?)
}

fn profile_room_id(value: &Value) -> anyhow::Result<Option<String>> {
    let user = value.pointer("/__DEFAULT_SCOPE__/webapp.user-detail/userInfo/user")
        .ok_or_else(|| anyhow::anyhow!("TikTok profile state does not contain userInfo.user"))?;
    let raw_room_id = user.get("roomId")
        .ok_or_else(|| anyhow::anyhow!("TikTok profile state does not expose a roomId"))?;
    let room_id = raw_room_id
        .as_str().map(str::to_owned)
        .or_else(|| raw_room_id.as_i64().map(|number| number.to_string()))
        .or_else(|| raw_room_id.as_u64().map(|number| number.to_string()))
        .filter(|value| !value.is_empty() && value != "0");
    Ok(room_id)
}

fn embed_profile_room_id(value: &Value) -> anyhow::Result<Option<String>> {
    fn find_user_info(value: &Value) -> Option<&Value> {
        if let Some(object) = value.as_object() {
            if let Some(user_info) = object.get("userInfo") {
                return Some(user_info);
            }
            for child in object.values() {
                if let Some(found) = find_user_info(child) {
                    return Some(found);
                }
            }
        } else if let Some(array) = value.as_array() {
            for child in array {
                if let Some(found) = find_user_info(child) {
                    return Some(found);
                }
            }
        }
        None
    }

    let user_info = find_user_info(value)
        .ok_or_else(|| anyhow::anyhow!("TikTok embed state does not contain userInfo"))?;
    let user = user_info.get("user").filter(|value| value.is_object()).unwrap_or(user_info);
    let room_id = user.get("roomId")
        .and_then(|value| value.as_str().map(str::to_owned)
            .or_else(|| value.as_i64().map(|number| number.to_string()))
            .or_else(|| value.as_u64().map(|number| number.to_string())))
        .filter(|value| !value.is_empty() && value != "0");
    if room_id.is_none() && user.get("roomId").is_none() {
        anyhow::bail!("TikTok embed profile does not expose a roomId");
    }
    Ok(room_id)
}

async fn fetch_embed_room_status(
    client: &Client,
    username: &str,
    base_url: &Url,
    require_started_at: bool,
) -> anyhow::Result<LiveStatus> {
    let embed_url = base_url.join(&format!("/embed/@{username}"))?;
    let response = client.get(embed_url)
        .header(header::USER_AGENT, TIKTOK_WEB_USER_AGENT)
        .header(header::ACCEPT, "text/html,application/xhtml+xml")
        .header(header::ACCEPT_LANGUAGE, "fr-FR,fr;q=0.9,en;q=0.8")
        .header(header::REFERER, base_url.as_str())
        .header(header::CACHE_CONTROL, "max-age=0")
        .send().await?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = response.headers().get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()).unwrap_or("unknown");
        anyhow::bail!("TikTok embed profile is rate-limited (Retry-After: {retry_after})");
    }
    if status == StatusCode::FORBIDDEN {
        anyhow::bail!("TikTok embed profile is access-restricted (HTTP 403)");
    }
    if !status.is_success() {
        anyhow::bail!("TikTok embed profile returned HTTP {status}");
    }
    let html = response.text().await?;
    let lower_html = html.to_ascii_lowercase();
    if lower_html.contains("_wafchallengeid")
        || (lower_html.contains("captcha") && !html.contains("__FRONTITY_CONNECT_STATE__")) {
        anyhow::bail!("TikTok embed profile returned an access challenge");
    }
    let state = extract_embedded_state(&html)?;
    let Some(room_id) = embed_profile_room_id(&state)? else {
        return Ok(LiveStatus { is_live: false, room_id: None, started_at: None });
    };
    fetch_verified_room_status(client, &room_id, require_started_at).await
        .map_err(|error| error.context("TikTok embed room verification failed"))
}

async fn fetch_profile_room_status(
    client: &Client,
    username: &str,
    base_url: &Url,
    require_started_at: bool,
) -> anyhow::Result<LiveStatus> {
    let profile_url = base_url.join(&format!("/@{username}"))?;
    let response = client.get(profile_url)
        .header(header::USER_AGENT, TIKTOK_WEB_USER_AGENT)
        .header(header::ACCEPT, "text/html,application/xhtml+xml")
        .header(header::ACCEPT_LANGUAGE, "fr-FR,fr;q=0.9,en;q=0.8")
        .header(header::REFERER, base_url.as_str())
        .header(header::CACHE_CONTROL, "max-age=0")
        .send().await?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = response.headers().get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()).unwrap_or("unknown");
        anyhow::bail!("TikTok profile fallback is rate-limited (Retry-After: {retry_after})");
    }
    if status == StatusCode::FORBIDDEN {
        anyhow::bail!("TikTok profile fallback is access-restricted (HTTP 403)");
    }
    if !status.is_success() {
        anyhow::bail!("TikTok profile fallback returned HTTP {status}");
    }
    let html = response.text().await?;
    let lower_html = html.to_ascii_lowercase();
    if lower_html.contains("_wafchallengeid")
        || (lower_html.contains("captcha") && !html.contains("__UNIVERSAL_DATA_FOR_REHYDRATION__")) {
        anyhow::bail!("TikTok profile fallback returned an access challenge");
    }
    let state = extract_embedded_state(&html)?;
    let Some(room_id) = profile_room_id(&state)? else {
        return Ok(LiveStatus { is_live: false, room_id: None, started_at: None });
    };
    fetch_verified_room_status(client, &room_id, require_started_at).await
        .map_err(|error| error.context("TikTok profile room verification failed"))
}

async fn fetch_live_status(
    client: &Client,
    username: &str,
    base_url: &Url,
    previous_is_live: Option<bool>,
    previous_room_id: Option<&str>,
    webcast_cooling_down: bool,
) -> anyhow::Result<LiveStatusCheck> {
    const STATUS_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
    let first_observation = previous_is_live.is_none();
    let api_result = tokio::time::timeout(
        STATUS_REQUEST_TIMEOUT,
        fetch_api_status(client, username, base_url),
    ).await.unwrap_or_else(|_| Err(anyhow::anyhow!("TikTok LIVE status endpoint timed out after 5 seconds")));
    match api_result {
        Ok(mut status) if status.is_live => {
            // The primary LIVE status endpoint is sufficient for an unchanged
            // room. Confirm only a new/changed room to avoid a second request
            // and up to two seconds of avoidable latency on every poll.
            if webcast_cooling_down || !should_confirm_live_room(previous_is_live, previous_room_id, &status) {
                if first_observation && status.started_at.is_none() {
                    anyhow::bail!("first LIVE observation needs a room start timestamp, but webcast.tiktok.com is cooling down");
                }
                ensure_first_observation_started_at(client, &mut status, first_observation).await?;
                return Ok(LiveStatusCheck { status, shared_cooldown: None });
            }
            let Some(room_id) = status.room_id.clone() else {
                return Err(anyhow::anyhow!("TikTok reports LIVE without a room ID"));
            };
            match tokio::time::timeout(Duration::from_secs(2), fetch_room_alive_status(client, &room_id)).await {
                Ok(Ok(true)) => {
                    ensure_first_observation_started_at(client, &mut status, first_observation).await?;
                    Ok(LiveStatusCheck { status, shared_cooldown: None })
                }
                Ok(Ok(false)) => {
                    tracing::warn!(creator = %username, room_id, "TikTok LIVE API and room-alive endpoint disagree; checking public LIVE page");
                    match tokio::time::timeout(STATUS_REQUEST_TIMEOUT, fetch_page_status(client, username, base_url)).await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("TikTok LIVE page fallback timed out after 5 seconds"))) {
                        Ok(mut fallback) => {
                            ensure_first_observation_started_at(client, &mut fallback, first_observation).await?;
                            Ok(LiveStatusCheck { status: fallback, shared_cooldown: None })
                        }
                        Err(page_error) => Err(anyhow::anyhow!("LIVE API reports active room {room_id}, room-alive endpoint reports offline, and public page fallback failed ({page_error})")),
                    }
                }
                Ok(Err(error)) => {
                    if first_observation {
                        return Err(error.context("first LIVE observation could not verify the room before resolving its start timestamp"));
                    }
                    let message = error.to_string();
                    let shared_cooldown = shared_cooldown_seconds(&message)
                        .map(|seconds| ("webcast.tiktok.com".to_owned(), seconds, message));
                    tracing::debug!(creator = %username, %error, "TikTok room-alive confirmation unavailable; keeping successful LIVE API result");
                    Ok(LiveStatusCheck { status, shared_cooldown })
                }
                Err(_) => {
                    if first_observation {
                        return Err(anyhow::anyhow!("TikTok room check timed out during the first LIVE observation"));
                    }
                    tracing::debug!(creator = %username, "TikTok room-alive confirmation timed out after 2 seconds; keeping successful LIVE API result");
                    Ok(LiveStatusCheck { status, shared_cooldown: None })
                }
            }
        }
        Ok(status) => Ok(LiveStatusCheck { status, shared_cooldown: None }),
        Err(api_error) => {
            if shared_cooldown_seconds(&api_error.to_string()).is_some() {
                return Err(api_error);
            }
            tracing::debug!(creator = %username, %api_error, "TikTok LIVE API lookup failed; trying the public LIVE page");
            match tokio::time::timeout(STATUS_REQUEST_TIMEOUT, fetch_page_status(client, username, base_url)).await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("TikTok LIVE page fallback timed out after 5 seconds"))) {
                Ok(mut status) => {
                    ensure_first_observation_started_at(client, &mut status, first_observation).await?;
                    Ok(LiveStatusCheck { status, shared_cooldown: None })
                }
                Err(page_error) => {
                    if webcast_cooling_down {
                        return Err(anyhow::anyhow!("LIVE API failed ({api_error}); LIVE page fallback failed ({page_error}); public profile room verification skipped while webcast.tiktok.com is cooling down"));
                    }
                    tracing::debug!(creator = %username, %page_error, "TikTok LIVE page unavailable; trying public profile room state");
                    match tokio::time::timeout(Duration::from_secs(4), fetch_profile_room_status(client, username, base_url, first_observation)).await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("TikTok profile fallback timed out after 4 seconds"))) {
                        Ok(mut status) => {
                            ensure_first_observation_started_at(client, &mut status, first_observation).await?;
                            Ok(LiveStatusCheck { status, shared_cooldown: None })
                        }
                        Err(profile_error) => {
                            if is_webcast_room_error(&profile_error) {
                                return Err(anyhow::anyhow!("LIVE API failed ({api_error}); LIVE page fallback failed ({page_error}); profile room verification failed ({profile_error:#}); skipping a duplicate Webcast request through the embed fallback"));
                            }
                            tracing::debug!(creator = %username, %profile_error, "TikTok profile page unavailable; trying the embed profile state");
                            match tokio::time::timeout(Duration::from_secs(4), fetch_embed_room_status(client, username, base_url, first_observation)).await
                                .unwrap_or_else(|_| Err(anyhow::anyhow!("TikTok embed profile fallback timed out after 4 seconds"))) {
                                Ok(mut status) => {
                                    ensure_first_observation_started_at(client, &mut status, first_observation).await?;
                                    Ok(LiveStatusCheck { status, shared_cooldown: None })
                                }
                                Err(embed_error) => Err(anyhow::anyhow!("LIVE API failed ({api_error}); LIVE page fallback failed ({page_error}); profile room fallback failed ({profile_error:#}); embed profile fallback failed ({embed_error:#})")),
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn claim_due_creators(db: &PgPool, limit: usize) -> anyhow::Result<Vec<DueCreator>> {
    let mut tx = db.begin().await?;
    let creators = sqlx::query_as::<_, DueCreator>(
        "WITH due AS MATERIALIZED (
            SELECT c.id, c.username, c.monitoring_started_at,
                   s.is_live AS previous_is_live, s.room_id AS previous_room_id,
                   EXISTS (SELECT 1 FROM source_host_states h
                           WHERE h.host_key = 'webcast.tiktok.com' AND h.next_attempt_at > NOW())
                       AS webcast_cooling_down
            FROM creators c
            LEFT JOIN creator_live_states s ON s.creator_id = c.id
            WHERE c.enabled = TRUE
              AND COALESCE(s.next_check_at, NOW()) <= NOW()
              AND (s.lease_until IS NULL OR s.lease_until < NOW())
              AND NOT EXISTS (
                  SELECT 1 FROM source_host_states h
                  WHERE h.host_key IN ('www.tiktok.com', 'tiktok.com')
                    AND h.next_attempt_at > NOW()
              )
            ORDER BY COALESCE(s.next_check_at, NOW()), c.created_at
            FOR UPDATE OF c SKIP LOCKED
            LIMIT $1
         ),
         claimed AS (
            INSERT INTO creator_live_states (creator_id, next_check_at, lease_until)
            SELECT id, NOW(), NOW() + INTERVAL '90 seconds' FROM due
            ON CONFLICT (creator_id) DO UPDATE
                SET lease_until = EXCLUDED.lease_until, updated_at = NOW()
            RETURNING creator_id
         )
         SELECT due.id, due.username, due.monitoring_started_at,
                due.previous_is_live, due.previous_room_id, due.webcast_cooling_down
         FROM due JOIN claimed ON claimed.creator_id = due.id"
    )
    .bind(limit as i64)
    .fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(creators)
}

fn shared_cooldown_seconds(message: &str) -> Option<i64> {
    let normalized = message.to_ascii_lowercase();
    if normalized.contains("rate-limited")
        || normalized.contains("rate limit")
        || normalized.contains("too many requests")
    {
        let retry_after = message.split("Retry-After: ").nth(1)
            .and_then(|value| value.split(')').next())
            .and_then(|value| value.parse::<i64>().ok().or_else(|| {
                DateTime::parse_from_rfc2822(value).ok()
                    .map(|date| (date.with_timezone(&Utc) - Utc::now()).num_seconds())
            }));
        return Some(retry_after.unwrap_or(900).clamp(60, 86_400));
    }
    if normalized.contains("access-restricted")
        || normalized.contains("denied access")
        || normalized.contains("http 403")
        || normalized.contains("access challenge")
        || normalized.contains("captcha")
        || normalized.contains("_wafchallengeid")
    {
        return Some(1800);
    }
    None
}

fn is_webcast_room_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string().to_ascii_lowercase();
        message.contains("room check") || message.contains("room info")
    })
}

fn cooldown_host_for_error(message: &str) -> &'static str {
    if message.to_ascii_lowercase().contains("room check") || message.to_ascii_lowercase().contains("room info") {
        "webcast.tiktok.com"
    } else {
        "www.tiktok.com"
    }
}

fn creator_retry_delay_seconds(consecutive_failures: i32) -> i64 {
    // Keep individual transient failures recoverable without allowing a
    // malformed response or short network outage to silence a creator for an hour.
    // Shared 429/403 cooldowns remain enforced separately per upstream host.
    let exponent = consecutive_failures.clamp(0, 4) as u32;
    (30_i64 * (1_i64 << exponent)).min(300)
}

async fn record_failure(db: &PgPool, creator_id: Uuid, message: &str) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let failures: i32 = sqlx::query_scalar(
        "SELECT consecutive_failures FROM creator_live_states WHERE creator_id = $1 FOR UPDATE"
    )
    .bind(creator_id)
    .fetch_one(&mut *tx).await?;
    let retry_delay = creator_retry_delay_seconds(failures);
    sqlx::query(
        "UPDATE creator_live_states
         SET consecutive_failures = consecutive_failures + 1,
             last_checked_at = NOW(),
             next_check_at = NOW() + ($3 * INTERVAL '1 second'),
             lease_until = NULL,
             last_error = $2,
             updated_at = NOW()
         WHERE creator_id = $1"
    )
    .bind(creator_id)
    .bind(message.chars().take(1000).collect::<String>())
    .bind(retry_delay)
    .execute(&mut *tx).await?;

    if let Some(cooldown_seconds) = shared_cooldown_seconds(message) {
        let host_key = cooldown_host_for_error(message);
        sqlx::query(
            "INSERT INTO source_host_states (host_key, next_attempt_at, consecutive_failures, last_error, updated_at)
             VALUES ($1, NOW() + ($2 * INTERVAL '1 second'), 1, $3, NOW())
             ON CONFLICT (host_key) DO UPDATE
             SET next_attempt_at = GREATEST(source_host_states.next_attempt_at, EXCLUDED.next_attempt_at),
                 consecutive_failures = source_host_states.consecutive_failures + 1,
                 last_error = EXCLUDED.last_error, updated_at = NOW()"
        )
        .bind(host_key)
        .bind(cooldown_seconds)
        .bind(message.chars().take(1000).collect::<String>())
        .execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}


async fn record_shared_host_cooldown(db: &PgPool, host_key: &str, cooldown_seconds: i64, message: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO source_host_states (host_key, next_attempt_at, consecutive_failures, last_error, updated_at)
         VALUES ($1, NOW() + ($2 * INTERVAL '1 second'), 1, $3, NOW())
         ON CONFLICT (host_key) DO UPDATE
         SET next_attempt_at = GREATEST(source_host_states.next_attempt_at, EXCLUDED.next_attempt_at),
             consecutive_failures = source_host_states.consecutive_failures + 1,
             last_error = EXCLUDED.last_error, updated_at = NOW()"
    )
    .bind(host_key)
    .bind(cooldown_seconds)
    .bind(message.chars().take(1000).collect::<String>())
    .execute(db).await?;
    Ok(())
}

async fn record_success(
    db: &PgPool,
    creator: &DueCreator,
    status: LiveStatus,
    poll_interval: Duration,
) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let previous = sqlx::query_as::<_, (Option<bool>, Option<String>)>(
        "SELECT is_live, room_id FROM creator_live_states WHERE creator_id = $1 FOR UPDATE"
    ).bind(creator.id).fetch_one(&mut *tx).await?;

    let new_session = is_new_live_session(
        previous.0,
        previous.1.as_deref(),
        &status,
        creator.monitoring_started_at,
    );
    let detected_room_id = status.room_id.clone();
    let detection_latency_ms = status.started_at.as_ref().map(|started_at| {
        Utc::now().timestamp_millis()
            .saturating_sub(started_at.timestamp_millis())
            .max(0)
    });

    if new_session {
        let room_id = status.room_id.as_deref()
            .ok_or_else(|| anyhow::anyhow!("LIVE transition is missing a room ID"))?;
        let event_id = Uuid::new_v4();
        let payload = json!({
            "event": "tiktok.live.started",
            "provider": "tiktok_live_public_status",
            "creator": {
                "id": creator.id,
                "username": creator.username
            },
            "live": {
                "id": room_id,
                "url": format!("https://www.tiktok.com/@{}/live", creator.username),
                "started_at": status.started_at
            }
        });
        let inserted = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO live_events (id, creator_id, platform_room_id, payload)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (creator_id, platform_room_id) DO NOTHING
             RETURNING id"
        ).bind(event_id).bind(creator.id).bind(room_id).bind(&payload)
            .fetch_optional(&mut *tx).await?;

        if let Some(live_event_id) = inserted {
            sqlx::query("INSERT INTO deliveries (id, event_payload, live_event_id) VALUES ($1, $2, $3)")
                .bind(live_event_id).bind(&payload).bind(live_event_id).execute(&mut *tx).await?;
        }
    }

    let interval_seconds = poll_interval.as_secs().max(15) as i64;
    let jitter_seconds = (Uuid::new_v4().as_bytes()[0] % 4) as i64;
    sqlx::query(
        "UPDATE creator_live_states
         SET is_live = $2, room_id = $3, last_checked_at = NOW(),
             next_check_at = NOW() + (($4 + $5) * INTERVAL '1 second'),
             lease_until = NULL, consecutive_failures = 0, last_error = NULL,
             updated_at = NOW()
         WHERE creator_id = $1"
    )
    .bind(creator.id)
    .bind(status.is_live)
    .bind(status.room_id)
    .bind(interval_seconds)
    .bind(jitter_seconds)
    .execute(&mut *tx).await?;
    tx.commit().await?;
    if new_session {
        tracing::info!(
            creator = %creator.username,
            room_id = detected_room_id.as_deref().unwrap_or("unknown"),
            detection_latency_ms = ?detection_latency_ms,
            "TikTok LIVE start detected and queued"
        );
    }
    Ok(())
}

async fn poll_one(
    db: PgPool,
    client: Client,
    creator: DueCreator,
    poll_interval: Duration,
    base_url: Url,
) {
    let check_started = Instant::now();
    match fetch_live_status(
        &client,
        &creator.username,
        &base_url,
        creator.previous_is_live,
        creator.previous_room_id.as_deref(),
        creator.webcast_cooling_down,
    ).await {
        Ok(check) => {
            if let Some((host_key, cooldown_seconds, message)) = check.shared_cooldown
                && let Err(error) = record_shared_host_cooldown(&db, &host_key, cooldown_seconds, &message).await
            {
                tracing::warn!(creator = %creator.username, %error, "could not persist TikTok room-check cooldown");
            }
            let status = check.status;
            let lookup_latency_ms = check_started.elapsed().as_millis() as u64;
            tracing::debug!(
                creator = %creator.username,
                is_live = status.is_live,
                lookup_latency_ms,
                "TikTok LIVE status check completed"
            );
            if let Err(error) = record_success(&db, &creator, status, poll_interval).await {
                tracing::error!(creator = %creator.username, %error, "could not persist TikTok LIVE status");
                let _ = record_failure(&db, creator.id, &format!("{error:#}")).await;
            }
        }
        Err(error) => {
            let lookup_latency_ms = check_started.elapsed().as_millis() as u64;
            tracing::warn!(
                creator = %creator.username,
                lookup_latency_ms,
                %error,
                "TikTok LIVE status lookup failed"
            );
            if let Err(db_error) = record_failure(&db, creator.id, &error.to_string()).await {
                tracing::error!(creator = %creator.username, %db_error, "could not persist TikTok LIVE lookup failure");
            }
        }
    }
}

async fn fill_available_slots(
    db: &PgPool,
    client: &Client,
    poll_interval: Duration,
    concurrency: usize,
    base_url: &Url,
    tasks: &mut tokio::task::JoinSet<()>,
) {
    let available_slots = concurrency.saturating_sub(tasks.len());
    if available_slots == 0 {
        return;
    }
    match claim_due_creators(db, available_slots).await {
        Ok(creators) => {
            for creator in creators {
                if tasks.len() >= concurrency {
                    break;
                }
                let task_db = db.clone();
                let task_client = client.clone();
                let task_base_url = base_url.clone();
                tasks.spawn(async move {
                    poll_one(task_db, task_client, creator, poll_interval, task_base_url).await;
                });
            }
        }
        Err(error) => tracing::error!(%error, "could not claim creators for LIVE monitoring"),
    }
}

pub async fn run(db: PgPool, client: Client, poll_interval: Duration, max_concurrent_checks: usize, base_url: Url) {
    let concurrency = max_concurrent_checks.clamp(1, 128);
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                fill_available_slots(&db, &client, poll_interval, concurrency, &base_url, &mut tasks).await;
            }
            result = tasks.join_next(), if !tasks.is_empty() => {
                if let Some(Err(error)) = result {
                    tracing::error!(%error, "TikTok LIVE monitoring task failed");
                }
                // Refill immediately when a lookup finishes instead of waiting
                // for the next five-second scheduler tick.
                fill_available_slots(&db, &client, poll_interval, concurrency, &base_url, &mut tasks).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_frontity_embed_state_json() {
        let html = r#"<script id="__FRONTITY_CONNECT_STATE__" type="application/json">{"userInfo":{"user":{"roomId":"123"}}}</script>"#;
        let state = extract_embedded_state(html).unwrap();
        assert_eq!(embed_profile_room_id(&state).unwrap().as_deref(), Some("123"));
    }

    #[test]
    fn embed_profile_room_id_reads_frontity_user_info() {
        let live = json!({"source":{"data":{"/embed/@demo":{"userInfo":{"user":{"roomId":"987654"}}}}}});
        let offline = json!({"userInfo":{"user":{"roomId":"0"}}});
        assert_eq!(embed_profile_room_id(&live).unwrap().as_deref(), Some("987654"));
        assert_eq!(embed_profile_room_id(&offline).unwrap(), None);
        assert!(embed_profile_room_id(&json!({"userInfo":{"user":{}}})).is_err());
    }

    #[test]
    fn room_info_start_timestamp_supports_seconds_and_milliseconds() {
        let seconds = json!({"data":{"room_info":{"create_time":1710000000}}});
        let millis = json!({"data":{"room":{"createTime":"1710000000000"}}});
        assert_eq!(parse_room_started_at(&seconds), DateTime::from_timestamp(1710000000, 0));
        assert_eq!(parse_room_started_at(&millis), DateTime::from_timestamp(1710000000, 0));
    }

    #[test]
    fn room_info_failures_are_scoped_to_the_webcast_host() {
        let error = anyhow::anyhow!("TikTok room info is rate-limited (Retry-After: 30)");
        assert!(is_webcast_room_error(&error));
        assert_eq!(cooldown_host_for_error(&error.to_string()), "webcast.tiktok.com");
    }

    #[test]
    fn nested_first_observation_errors_preserve_webcast_cooldown_classification() {
        let error = anyhow::anyhow!("TikTok room info is rate-limited (Retry-After: 30)")
            .context("first LIVE observation could not resolve its start timestamp");
        let message = format!("{error:#}");
        assert_eq!(cooldown_host_for_error(&message), "webcast.tiktok.com");
        assert_eq!(shared_cooldown_seconds(&message), Some(60));
    }

    #[test]
    fn profile_room_id_uses_public_user_detail_state_and_rejects_zero() {
        let live = json!({"__DEFAULT_SCOPE__":{"webapp.user-detail":{"userInfo":{"user":{"roomId":"123456"}}}}});
        let offline = json!({"__DEFAULT_SCOPE__":{"webapp.user-detail":{"userInfo":{"user":{"roomId":"0"}}}}});
        assert_eq!(profile_room_id(&live).unwrap().as_deref(), Some("123456"));
        assert_eq!(profile_room_id(&offline).unwrap(), None);
        let missing = json!({"__DEFAULT_SCOPE__":{"webapp.user-detail":{"userInfo":{"user":{}}}}});
        assert!(profile_room_id(&missing).is_err());
    }

    #[test]
    fn tiktok_http_params_use_http_not_websocket_defaults() {
        assert!(TIKTOK_HTTP_PARAMS.contains(&("device_platform", "web_pc")));
        assert!(TIKTOK_HTTP_PARAMS.contains(&("user_is_login", "false")));
        assert!(TIKTOK_HTTP_PARAMS.contains(&("staleTime", "600000")));
        assert!(!TIKTOK_HTTP_PARAMS.iter().any(|(name, _)| *name == "identity"));
        assert!(!TIKTOK_HTTP_PARAMS.iter().any(|(name, _)| *name == "resp_content_type"));
    }

    #[test]
    fn tiktok_headers_leave_authority_to_the_request_url() {
        let request = apply_tiktok_web_headers(
            Client::new().get("https://webcast.tiktok.com/webcast/room/check_alive/"),
            "https://www.tiktok.com",
            "https://www.tiktok.com/",
        ).build().unwrap();
        assert!(request.headers().get("authority").is_none());
        assert_eq!(request.url().host_str(), Some("webcast.tiktok.com"));
    }

    #[test]
    fn tiktok_http_defaults_match_public_room_lookup_parameters() {
        assert!(TIKTOK_HTTP_PARAMS.contains(&("aid", "1988")));
        assert!(TIKTOK_HTTP_PARAMS.contains(&("app_name", "tiktok_web")));
        assert!(TIKTOK_HTTP_PARAMS.contains(&("device_platform", "web_pc")));
        assert!(TIKTOK_HTTP_PARAMS.contains(&("user_is_login", "false")));
        assert!(TIKTOK_HTTP_PARAMS.contains(&("staleTime", "600000")));
        assert!(!TIKTOK_HTTP_PARAMS.iter().any(|(name, _)| *name == "identity"));
        assert!(!TIKTOK_HTTP_PARAMS.iter().any(|(name, _)| *name == "resp_content_type"));
        assert!(!TIKTOK_HTTP_PARAMS.iter().any(|(name, _)| *name == "device_id"));
    }

    #[test]
    fn unchanged_live_room_skips_secondary_confirmation() {
        let same = LiveStatus { is_live: true, room_id: Some("room-a".to_owned()), started_at: None };
        let changed = LiveStatus { is_live: true, room_id: Some("room-b".to_owned()), started_at: None };
        let offline = LiveStatus { is_live: false, room_id: None, started_at: None };
        assert!(!should_confirm_live_room(Some(true), Some("room-a"), &same));
        assert!(should_confirm_live_room(Some(true), Some("room-a"), &changed));
        assert!(should_confirm_live_room(Some(false), None, &same));
        assert!(!should_confirm_live_room(Some(true), Some("room-a"), &offline));
        assert!(should_confirm_live_room(None, None, &same));
    }

    #[test]
    fn only_new_live_sessions_emit_a_start() {
        let first = LiveStatus { is_live: true, room_id: Some("room-a".to_owned()), started_at: None };
        let same = LiveStatus { is_live: true, room_id: Some("room-a".to_owned()), started_at: None };
        let next = LiveStatus { is_live: true, room_id: Some("room-b".to_owned()), started_at: None };
        let offline = LiveStatus { is_live: false, room_id: None, started_at: None };

        assert!(!is_new_live_session(None, None, &first, None));
        assert!(is_new_live_session(Some(false), None, &first, None));
        assert!(!is_new_live_session(Some(true), Some("room-a"), &same, None));
        assert!(is_new_live_session(Some(true), Some("room-a"), &next, None));
        assert!(!is_new_live_session(Some(true), Some("room-a"), &offline, None));
    }

    #[test]
    fn first_observation_only_emits_lives_started_after_monitoring_was_enabled() {
        let monitoring_started_at = DateTime::from_timestamp(1_797_000_000, 0).unwrap();
        let just_started = LiveStatus {
            is_live: true,
            room_id: Some("room-new".to_owned()),
            started_at: Some(monitoring_started_at + chrono::Duration::seconds(2)),
        };
        let already_live = LiveStatus {
            is_live: true,
            room_id: Some("room-old".to_owned()),
            started_at: Some(monitoring_started_at - chrono::Duration::minutes(10)),
        };
        let unknown_start = LiveStatus {
            is_live: true,
            room_id: Some("room-unknown".to_owned()),
            started_at: None,
        };

        assert!(is_new_live_session(None, None, &just_started, Some(monitoring_started_at)));
        assert!(!is_new_live_session(None, None, &already_live, Some(monitoring_started_at)));
        assert!(!is_new_live_session(None, None, &unknown_start, Some(monitoring_started_at)));
        assert!(!is_new_live_session(None, None, &just_started, None));
    }

    #[test]
    fn parses_tiktok_room_alive_response() {
        assert!(parse_room_alive(&json!({"data":[{"room_id":"123","alive":true}]})).unwrap());
        assert!(!parse_room_alive(&json!({"data":[{"room_id":"123","alive":false}]})).unwrap());
        assert!(parse_room_alive(&json!({"data":[{"room_id":"123","alive":null}]})).is_err());
    }

    #[test]
    fn parses_tiktok_sigi_state_live_room_user() {
        let live = json!({
            "LiveRoom": {
                "liveRoomUserInfo": {
                    "user": {
                        "status": 2,
                        "roomId": "987654321",
                        "uniqueId": "demo",
                        "createTime": 1797000000
                    }
                }
            }
        });
        let status = parse_status_and_room(&live).unwrap();
        assert!(status.is_live);
        assert_eq!(status.room_id.as_deref(), Some("987654321"));

        let offline = json!({
            "LiveRoom": {
                "liveRoomUserInfo": {
                    "user": {"status": 4, "roomId": "987654321"}
                }
            }
        });
        assert!(!parse_status_and_room(&offline).unwrap().is_live);
    }

    #[test]
    fn null_user_status_falls_back_to_valid_sibling_live_room_status() {
        let value = json!({
            "LiveRoom": {
                "liveRoomUserInfo": {
                    "user": {"status": null, "roomId": "ignored"},
                    "liveRoom": {"status": 2, "roomId": "valid-room", "create_time": 1797000000}
                }
            }
        });
        let status = parse_status_and_room(&value).unwrap();
        assert!(status.is_live);
        assert_eq!(status.room_id.as_deref(), Some("valid-room"));
    }

    #[test]
    fn status_two_is_live_and_status_four_is_offline() {
        let live = json!({"data":{"liveRoom":{"status":2,"roomId":"123","createTime":1797000000}}});
        let offline = json!({"data":{"liveRoom":{"status":4,"roomId":"123"}}});
        assert!(parse_status_and_room(&live).unwrap().is_live);
        assert!(!parse_status_and_room(&offline).unwrap().is_live);
    }

    #[test]
    fn non_offline_status_with_room_id_is_treated_as_live() {
        // TikTokLive's public-web implementation treats status 4 as offline
        // and any other status with a room ID as an active room.
        let active = json!({"data":{"liveRoom":{"status":0,"roomId":"123"}}});
        let status = parse_status_and_room(&active).unwrap();
        assert!(status.is_live);
        assert_eq!(status.room_id.as_deref(), Some("123"));
    }

    #[test]
    fn live_without_room_id_is_rejected() {
        let malformed = json!({"data":{"liveRoom":{"status":2}}});
        assert!(parse_status_and_room(&malformed).is_err());
    }

    #[test]
    fn reads_room_id_from_tiktok_user_payload() {
        let value = json!({
            "data": {
                "user": {"roomId":"789"},
                "liveRoom": {"status":2}
            }
        });
        assert_eq!(parse_status_and_room(&value).unwrap().room_id.as_deref(), Some("789"));
    }

    #[test]
    fn cooldowns_are_scoped_to_the_blocked_tiktok_host() {
        assert_eq!(cooldown_host_for_error("TikTok room check is rate-limited"), "webcast.tiktok.com");
        assert_eq!(cooldown_host_for_error("TikTok LIVE status endpoint denied access (HTTP 403)"), "www.tiktok.com");
        assert_eq!(cooldown_host_for_error("TikTok LIVE page is rate-limited"), "www.tiktok.com");
    }

    #[test]
    fn creator_retry_backoff_is_bounded() {
        assert_eq!(creator_retry_delay_seconds(0), 30);
        assert_eq!(creator_retry_delay_seconds(1), 60);
        assert_eq!(creator_retry_delay_seconds(2), 120);
        assert_eq!(creator_retry_delay_seconds(3), 240);
        assert_eq!(creator_retry_delay_seconds(4), 300);
        assert_eq!(creator_retry_delay_seconds(100), 300);
    }

    #[test]
    fn shares_rate_limit_and_access_challenge_cooldowns() {
        assert_eq!(shared_cooldown_seconds("TikTok returned rate-limited (Retry-After: 240)"), Some(240));
        assert_eq!(shared_cooldown_seconds("TikTok returned rate-limited (Retry-After: unknown)"), Some(900));
        assert_eq!(shared_cooldown_seconds("TikTok LIVE page returned an access challenge"), Some(1800));
        assert_eq!(shared_cooldown_seconds("TikTok LIVE status endpoint denied access (HTTP 403)"), Some(1800));
        assert_eq!(shared_cooldown_seconds("TikTok returned TOO MANY REQUESTS"), Some(900));
        assert_eq!(shared_cooldown_seconds("TikTok returned statusCode -1: rate limit exceeded"), Some(900));
        assert_eq!(shared_cooldown_seconds("TikTok room check is rate-limited (Retry-After: 240)"), Some(240));
        assert_eq!(shared_cooldown_seconds("TikTok room check denied access (HTTP 403)"), Some(1800));
        assert_eq!(shared_cooldown_seconds("temporary network timeout"), None);
    }

    #[test]
    fn extracts_embedded_sigi_state_json() {
        let html = r#"<html><script id="SIGI_STATE" type="application/json">{"LiveRoom":{"liveRoomUserInfo":{"user":{"roomId":"987"},"liveRoom":{"status":2}}}}</script></html>"#;
        let parsed = extract_embedded_state(html).unwrap();
        assert_eq!(parse_status_and_room(&parsed).unwrap().room_id.as_deref(), Some("987"));
    }

    #[test]
    fn extracts_universal_data_state_json() {
        let html = r#"<html><script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">{"LiveRoom":{"liveRoomUserInfo":{"user":{"roomId":"654"},"liveRoom":{"status":2}}}}</script></html>"#;
        let parsed = extract_embedded_state(html).unwrap();
        assert_eq!(parse_status_and_room(&parsed).unwrap().room_id.as_deref(), Some("654"));
    }

    #[test]
    fn supports_sigi_state_live_room_shape() {
        let value = json!({
            "LiveRoom": {
                "liveRoomUserInfo": {
                    "user": {"roomId":"456"},
                    "liveRoom": {"status":2,"create_time":1797000000}
                }
            }
        });
        let parsed = parse_status_and_room(&value).unwrap();
        assert_eq!(parsed.room_id.as_deref(), Some("456"));
        assert!(parsed.started_at.is_some());
    }
}
