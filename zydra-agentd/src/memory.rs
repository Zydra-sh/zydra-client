// SPDX-License-Identifier: AGPL-3.0-only
//! The Memory slot's own writes (ZPKM v2 spec 5.1): agentd keeps a turn
//! you mark useful, and every [`EVERY`] turns the turns since, in the
//! chosen memory recipe (Hindsight) through its MCP tool `retain`. The
//! agent's own calls to the same server need nothing from here: they come
//! with `session/new`'s MCP servers.
//!
//! One MCP exchange over streamable HTTP, on this machine only (the slot's
//! providers are `http://127.0.0.1:...`, `slots::valid`): `initialize`,
//! `notifications/initialized`, then `tools/call`, each a POST that may be
//! answered as JSON or as server-sent events, with the server's
//! `Mcp-Session-Id` carried along when it sets one.

use std::io::{Read, Write};
use std::net::ToSocketAddrs;
use std::time::Duration;

use serde_json::{Value, json};

/// Turns of a session between two automatic retains.
pub const EVERY: usize = 10;
/// What one retain sends, at most.
pub const MAX_CONTENT: usize = 8 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ANSWER: u64 = 1 << 20;

/// Keeps `content` in the memory server at `url` as document `document`.
pub fn retain(url: &str, content: &str, document: &str) -> Result<(), String> {
    let mut session: Option<String> = None;
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "zydra-agentd", "version": env!("CARGO_PKG_VERSION")}}});
    let (headers, body) = post(url, &initialize, None)?;
    rpc_result(&body)?;
    if let Some(id) = header(&headers, "mcp-session-id") {
        session = Some(id);
    }
    post(url, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), session.as_deref())?;
    let content = zydra_agent_ui::text::cap(content, MAX_CONTENT);
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "retain", "arguments": {"content": content, "context": "zydra chat", "document_id": document, "metadata": {"source": "zydra-agentd"}}}});
    let (_, body) = post(url, &call, session.as_deref())?;
    let result = rpc_result(&body)?;
    if result["isError"].as_bool() == Some(true) {
        let words = result["content"][0]["text"].as_str().unwrap_or("it refused");
        return Err(zydra_agent_ui::text::plain(zydra_agent_ui::text::cap(words, 300)));
    }
    Ok(())
}

/// The JSON-RPC answer in `body` (JSON, or the last `data:` event that
/// carries one), its `result` or its error's words.
fn rpc_result(body: &str) -> Result<Value, String> {
    let trimmed = body.trim();
    let message: Value = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).map_err(|_| "its answer isn't JSON".to_owned())?
    } else {
        trimmed
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .rfind(|message| message.get("result").is_some() || message.get("error").is_some())
            .ok_or("it gave no answer")?
    };
    if let Some(error) = message.get("error") {
        let words = error["message"].as_str().unwrap_or("an error");
        return Err(zydra_agent_ui::text::plain(zydra_agent_ui::text::cap(words, 300)));
    }
    Ok(message["result"].clone())
}

fn header(headers: &str, name: &str) -> Option<String> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
    })
    .filter(|value| !value.is_empty() && value.len() <= 200 && value.chars().all(|c| c.is_ascii_graphic()))
}

/// One POST of `message` to `url` (`http://HOST:PORT/PATH`): the answer's
/// headers and body. HTTP/1.0, so the body ends with the connection.
fn post(url: &str, message: &Value, session: Option<&str>) -> Result<(String, String), String> {
    let rest = url.strip_prefix("http://").ok_or("not an http:// address")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let address = authority.to_socket_addrs().map_err(|error| error.to_string())?.next().ok_or("no address")?;
    let mut stream = std::net::TcpStream::connect_timeout(&address, TIMEOUT).map_err(|error| error.to_string())?;
    stream.set_read_timeout(Some(TIMEOUT)).and_then(|()| stream.set_write_timeout(Some(TIMEOUT))).map_err(|error| error.to_string())?;
    let body = message.to_string();
    let mut request = format!("POST /{path} HTTP/1.0\r\nHost: {authority}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\n", body.len());
    if let Some(session) = session {
        request.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(&body);
    stream.write_all(request.as_bytes()).map_err(|error| error.to_string())?;
    let mut answer = Vec::new();
    stream.take(MAX_ANSWER).read_to_end(&mut answer).map_err(|error| error.to_string())?;
    let at = answer.windows(4).position(|window| window == b"\r\n\r\n").ok_or("no HTTP answer")?;
    let headers = String::from_utf8_lossy(&answer[..at]).into_owned();
    let status = headers.lines().next().unwrap_or_default();
    let code = status.split_whitespace().nth(1).unwrap_or_default();
    if !code.starts_with('2') {
        return Err(format!("it answered {}", zydra_agent_ui::text::plain(status)));
    }
    Ok((headers, String::from_utf8_lossy(&answer[at + 4..]).into_owned()))
}

/// What a retain keeps of these turns (`(you, agent)` pairs, oldest
/// first): each as "User:" and "Agent:" lines, the newest
/// [`MAX_CONTENT`] bytes.
pub fn content(turns: &[(String, String)], title: &str) -> String {
    let mut text = format!("From a Zydra chat ({}):\n", zydra_agent_ui::text::plain(title));
    let mut body = String::new();
    for (you, agent) in turns {
        body.push_str(&format!("User: {}\nAgent: {}\n", you.trim(), agent.trim()));
    }
    let room = MAX_CONTENT.saturating_sub(text.len());
    let mut start = body.len().saturating_sub(room);
    while !body.is_char_boundary(start) {
        start += 1;
    }
    text.push_str(&body[start..]);
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A memory server that answers each POST with `answers[i]` (status
    /// line, extra headers, body) and hands the requests back.
    fn server(answers: Vec<(&'static str, &'static str, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp/desktop/", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, headers, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).unwrap();
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    if let Some(at) = text.find("\r\n\r\n") {
                        let length: usize = text.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|value| value.trim().parse().unwrap())).unwrap_or(0);
                        if request.len() >= at + 4 + length {
                            break;
                        }
                    }
                    if read == 0 {
                        break;
                    }
                }
                seen.push(String::from_utf8_lossy(&request).into_owned());
                write!(stream, "HTTP/1.0 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
            seen
        });
        (url, handle)
    }

    #[test]
    fn a_retain_initializes_then_calls_retain_with_the_session_id_and_reads_events() {
        let init = json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "2025-06-18", "capabilities": {}}}).to_string();
        let call = format!("event: message\ndata: {}\n\n", json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": "ok"}]}}));
        let (url, handle) = server(vec![
            ("200 OK", "Content-Type: application/json\r\nMcp-Session-Id: abc123\r\n", init),
            ("202 Accepted", "", String::new()),
            ("200 OK", "Content-Type: text/event-stream\r\n", call),
        ]);
        retain(&url, "User: hi\nAgent: hello\n", "zydra-agentd/s1/1").unwrap();
        let seen = handle.join().unwrap();
        assert!(seen[0].starts_with("POST /mcp/desktop/ HTTP/1.0"), "{}", seen[0]);
        assert!(seen[0].contains("\"method\":\"initialize\""));
        assert!(seen[1].contains("Mcp-Session-Id: abc123") && seen[1].contains("notifications/initialized"));
        assert!(seen[2].contains("Mcp-Session-Id: abc123"));
        let body: Value = serde_json::from_str(&seen[2][seen[2].find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["params"]["name"], "retain");
        assert_eq!(body["params"]["arguments"]["content"], "User: hi\nAgent: hello\n");
        assert_eq!(body["params"]["arguments"]["document_id"], "zydra-agentd/s1/1");
    }

    #[test]
    fn a_refused_retain_is_an_error_with_the_servers_words() {
        let init = json!({"jsonrpc": "2.0", "id": 1, "result": {}}).to_string();
        let call = json!({"jsonrpc": "2.0", "id": 2, "result": {"isError": true, "content": [{"type": "text", "text": "No bank_id configured"}]}}).to_string();
        let (url, handle) = server(vec![("200 OK", "", init), ("202 Accepted", "", String::new()), ("200 OK", "", call)]);
        assert_eq!(retain(&url, "x", "d").unwrap_err(), "No bank_id configured");
        handle.join().unwrap();
        let (url, handle) = server(vec![("500 Internal Server Error", "", String::new())]);
        assert!(retain(&url, "x", "d").unwrap_err().contains("500"));
        handle.join().unwrap();
    }

    #[test]
    fn content_keeps_the_newest_turns_within_the_cap() {
        let turns: Vec<(String, String)> = (0..200).map(|index| (format!("question {index}"), "é".repeat(40))).collect();
        let text = content(&turns, "shell\u{1b}[31m");
        assert!(text.starts_with("From a Zydra chat (shell"), "{text:.60}");
        assert!(!text.contains('\u{1b}'));
        assert!(text.len() <= MAX_CONTENT);
        assert!(text.contains("question 199") && !text.contains("question 0\n"));
    }
}
