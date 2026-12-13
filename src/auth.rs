//! Mojang session check (`hasJoined`) over wasi:http.

use crate::proto::buf::uuid_from_str;

#[derive(Debug, Clone)]
pub struct Property {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub id: u128,
    pub name: String,
    pub properties: Vec<Property>,
}

const CONNECT_TIMEOUT_NS: u64 = 5_000_000_000;
const RESPONSE_TIMEOUT_NS: u64 = 10_000_000_000;

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Result of a finished session check.
pub enum AuthOutcome {
    /// Mojang confirmed the session.
    Ok(Profile),
    /// 204 / no content: the player has no valid session for this server.
    InvalidSession,
    /// Something else went wrong (network, 5xx, bad JSON).
    Error(String),
}

/// Asks `GET {session_server}/session/minecraft/hasJoined?username=..&serverId=..[&ip=..]`.
pub async fn check(session_server: &str, username: &str, server_hash: &str, ip: Option<&str>) -> AuthOutcome {
    let Some((scheme, rest)) = session_server.split_once("://") else {
        return AuthOutcome::Error(format!("session_server has no scheme: {session_server}"));
    };
    let (authority, base_path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let mut path = format!(
        "/{}session/minecraft/hasJoined?username={}&serverId={}",
        if base_path.is_empty() { String::new() } else { format!("{}/", base_path.trim_end_matches('/')) },
        url_encode(username),
        url_encode(server_hash)
    );
    if let Some(ip) = ip {
        path.push_str("&ip=");
        path.push_str(&url_encode(ip));
    }
    // With timeouts, a session server that accepts the connection and then says nothing does not
    // leave this request, and the memory it holds, waiting for ever.
    let reply = crate::http::get(crate::http::Get {
        https: scheme != "http",
        authority,
        path: &path,
        headers: &[("user-agent", "multiversion-pumpkin-plugin")],
        max_bytes: 1 << 20,
        connect_timeout_ns: CONNECT_TIMEOUT_NS,
        response_timeout_ns: RESPONSE_TIMEOUT_NS,
    })
    .await;
    match reply {
        Err(e) => AuthOutcome::Error(format!("http error: {e}")),
        Ok(r) if r.status == 204 || r.status == 404 => AuthOutcome::InvalidSession,
        Ok(r) if r.status != 200 => AuthOutcome::Error(format!("session server returned {}", r.status)),
        Ok(r) => parse_profile(&r.body),
    }
}

pub fn parse_profile(json: &[u8]) -> AuthOutcome {
    let v: serde_json::Value = match serde_json::from_slice(json) {
        Ok(v) => v,
        Err(e) => return AuthOutcome::Error(format!("bad json: {e}")),
    };
    let Some(id) = v.get("id").and_then(|i| i.as_str()).and_then(uuid_from_str) else {
        return AuthOutcome::Error("profile without id".into());
    };
    let name = v.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let properties = v
        .get("properties")
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    Some(Property {
                        name: p.get("name")?.as_str()?.to_string(),
                        value: p.get("value")?.as_str()?.to_string(),
                        signature: p.get("signature").and_then(|s| s.as_str()).map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    AuthOutcome::Ok(Profile { id, name, properties })
}
