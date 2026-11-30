//! Claude API provider over raw HTTPS (there is no official Rust SDK).
//! Streams the response (SSE) and rebuilds the final message, keeping every
//! content block - thinking blocks included - so the conversation can be
//! replayed unchanged on the next turn.

use crate::ai::{BoxFut, Progress, Provider};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

const API_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub struct Claude {
    http: reqwest::Client,
    key: String,
    base: String,
}

impl Claude {
    /// Reads `ANTHROPIC_API_KEY` (and optional `ANTHROPIC_BASE_URL`). The key
    /// stays in the daemon; it is never sent to a browser.
    pub fn from_env() -> Option<Self> {
        Self::with_key(&std::env::var("ANTHROPIC_API_KEY").ok()?)
    }

    /// A client for `key` (blank keys give None); `ANTHROPIC_BASE_URL` still applies.
    pub fn with_key(key: &str) -> Option<Self> {
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        let base = std::env::var("ANTHROPIC_BASE_URL").unwrap_or_else(|_| "https://api.anthropic.com".into());
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(900))
            .build()
            .ok()?;
        Some(Claude { http, key: key.into(), base: base.trim_end_matches('/').into() })
    }

    /// Checks the key with a cheap authenticated call (list one model).
    pub async fn check(&self) -> Result<(), String> {
        let resp = self
            .http
            .get(format!("{}/v1/models?limit=1", self.base))
            .header("x-api-key", &self.key)
            .header("anthropic-version", API_VERSION)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| format!("cannot reach the Claude API: {e}"))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(api_error(status.as_u16(), &text))
    }
}

/// Where a key saved by logging in lives: the per-user config folder
/// (`%APPDATA%\takt\anthropic_key`), never the project.
pub fn key_file() -> Option<std::path::PathBuf> {
    crate::tailscale::config_dir().map(|d| d.join("anthropic_key"))
}

pub fn load_saved_key() -> Option<String> {
    let k = std::fs::read_to_string(key_file()?).ok()?;
    let k = k.trim();
    (!k.is_empty()).then(|| k.to_string())
}

pub fn save_key(key: &str) -> anyhow::Result<()> {
    let path = key_file().ok_or_else(|| anyhow::anyhow!("no config folder to save the key in"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::store::write_atomic(&path, key.trim().as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn remove_saved_key() -> anyhow::Result<()> {
    match key_file() {
        Some(p) => match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
        None => Ok(()),
    }
}

impl Provider for Claude {
    fn send(&self, body: Value, progress: Progress) -> BoxFut<Result<Value, String>> {
        let http = self.http.clone();
        let key = self.key.clone();
        let url = format!("{}/v1/messages", self.base);
        Box::pin(async move {
            let mut attempt = 0;
            loop {
                let mut req = http
                    .post(&url)
                    .header("x-api-key", &key)
                    .header("anthropic-version", API_VERSION)
                    .header("content-type", "application/json");
                if body.get("fallbacks").is_some() {
                    req = req.header("anthropic-beta", FALLBACK_BETA);
                }
                let resp = match req.json(&body).send().await {
                    Ok(r) => r,
                    Err(e) if attempt < 2 => {
                        tracing::warn!("Claude API connection failed ({e}); retrying");
                        attempt += 1;
                        tokio::time::sleep(Duration::from_secs(2 << attempt)).await;
                        continue;
                    }
                    Err(e) => return Err(format!("cannot reach the Claude API: {e}")),
                };
                let status = resp.status();
                let retryable = status.as_u16() == 429 || status.as_u16() == 529 || status.is_server_error();
                if retryable && attempt < 2 {
                    let wait = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(2 << attempt)
                        .min(60);
                    tracing::warn!("Claude API returned {status}; retrying in {wait}s");
                    attempt += 1;
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    continue;
                }
                if !status.is_success() {
                    let text = resp.text().await.unwrap_or_default();
                    return Err(api_error(status.as_u16(), &text));
                }
                let mut acc = Sse::default();
                let mut stream = resp.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| format!("stream interrupted: {e}"))?;
                    acc.feed(&chunk)?;
                    progress(acc.chars);
                    if acc.done {
                        break;
                    }
                }
                return acc.finish();
            }
        })
    }
}

fn api_error(status: u16, body: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(String::from))
        .unwrap_or_else(|| body.chars().take(300).collect());
    match status {
        401 => format!("Claude API rejected the key (401): {msg}"),
        429 => format!("Claude API rate limit (429): {msg}"),
        _ => format!("Claude API error {status}: {msg}"),
    }
}

/// Server-sent-events accumulator that rebuilds the final message.
#[derive(Default)]
pub struct Sse {
    buf: Vec<u8>,
    msg: Option<Value>,
    partial_json: HashMap<usize, String>,
    pub chars: usize,
    pub done: bool,
}

impl Sse {
    pub fn feed(&mut self, chunk: &[u8]) -> Result<(), String> {
        self.buf.extend_from_slice(chunk);
        while let Some(end) = find_event_end(&self.buf) {
            let raw: Vec<u8> = self.buf.drain(..end.0 + end.1).collect();
            let text = String::from_utf8_lossy(&raw[..end.0]);
            let data: String = text
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|d| d.strip_prefix(' ').unwrap_or(d))
                .collect::<Vec<_>>()
                .join("\n");
            if !data.is_empty() {
                let ev: Value = serde_json::from_str(&data).map_err(|e| format!("bad stream event: {e}"))?;
                self.event(ev)?;
            }
        }
        Ok(())
    }

    fn event(&mut self, ev: Value) -> Result<(), String> {
        match ev["type"].as_str().unwrap_or("") {
            "message_start" => self.msg = Some(ev["message"].clone()),
            "content_block_start" => {
                let content = self.content()?;
                content.push(ev["content_block"].clone());
            }
            "content_block_delta" => {
                let i = ev["index"].as_u64().unwrap_or(0) as usize;
                let d = &ev["delta"];
                let kind = d["type"].as_str().unwrap_or("");
                if kind == "input_json_delta" {
                    self.partial_json.entry(i).or_default().push_str(d["partial_json"].as_str().unwrap_or(""));
                    return Ok(());
                }
                let field = match kind {
                    "text_delta" => "text",
                    "thinking_delta" => "thinking",
                    "signature_delta" => "signature",
                    _ => return Ok(()),
                };
                let piece = d[field].as_str().unwrap_or("").to_string();
                if field == "text" {
                    self.chars += piece.chars().count();
                }
                let block = self.content()?.get_mut(i).ok_or("stream delta for a missing block")?;
                let cur = block[field].as_str().unwrap_or("").to_string();
                block[field] = json!(cur + &piece);
            }
            "content_block_stop" => {
                let i = ev["index"].as_u64().unwrap_or(0) as usize;
                if let Some(js) = self.partial_json.remove(&i) {
                    let input: Value = serde_json::from_str(&js).unwrap_or(json!({}));
                    if let Some(b) = self.content()?.get_mut(i) {
                        b["input"] = input;
                    }
                }
            }
            "message_delta" => {
                let msg = self.msg.as_mut().ok_or("message_delta before message_start")?;
                for (k, v) in ev["delta"].as_object().into_iter().flatten() {
                    msg[k] = v.clone();
                }
                if let Some(u) = ev["usage"].as_object() {
                    for (k, v) in u {
                        msg["usage"][k] = v.clone();
                    }
                }
            }
            "message_stop" => self.done = true,
            "error" => {
                return Err(format!("Claude API error: {}", ev["error"]["message"].as_str().unwrap_or("unknown")));
            }
            _ => {} // ping and future event types
        }
        Ok(())
    }

    fn content(&mut self) -> Result<&mut Vec<Value>, String> {
        let msg = self.msg.as_mut().ok_or("content before message_start")?;
        if !msg["content"].is_array() {
            msg["content"] = json!([]);
        }
        Ok(msg["content"].as_array_mut().expect("content is an array"))
    }

    pub fn finish(self) -> Result<Value, String> {
        let msg = self.msg.ok_or("empty response stream")?;
        if !self.done && msg["stop_reason"].is_null() {
            return Err("response stream ended early".into());
        }
        Ok(msg)
    }
}

/// (end of event data, length of the separator)
fn find_event_end(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2));
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| (i, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 < b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuilds_message_from_split_stream() {
        let stream = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"claude-opus-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: ping\ndata: {\"type\":\"ping\"}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"{\\\"candi\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"dates\\\":[]}\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let mut sse = Sse::default();
        // Feed in awkward pieces, as the network would.
        for piece in stream.as_bytes().chunks(17) {
            sse.feed(piece).unwrap();
        }
        assert!(sse.done);
        assert_eq!(sse.chars, "{\"candidates\":[]}".len());
        let msg = sse.finish().unwrap();
        assert_eq!(msg["stop_reason"], "end_turn");
        assert_eq!(msg["usage"]["output_tokens"], 42);
        assert_eq!(msg["usage"]["input_tokens"], 10);
        assert_eq!(msg["content"][0]["signature"], "sig");
        assert_eq!(msg["content"][1]["text"], "{\"candidates\":[]}");
        assert!(crate::ai::parse_output(&msg).unwrap().candidates.is_empty());
    }

    #[test]
    fn stream_errors_surface() {
        let mut sse = Sse::default();
        let e = sse
            .feed(b"event: error\r\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\r\n\r\n")
            .unwrap_err();
        assert!(e.contains("Overloaded"));
        assert!(Sse::default().finish().is_err());
        assert!(api_error(401, r#"{"error":{"message":"invalid x-api-key"}}"#).contains("invalid x-api-key"));
    }
}
