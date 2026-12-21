//! Fork: bearer token for the whole stream server port, and the switch that
//! turns off `/api/command` (`AGENT_BROWSER_STREAM_DISABLE_COMMAND`).
//!
//! Every connection, WebSocket or HTTP, must send `Authorization: Bearer
//! <token>`. The daemon writes the token to `<session>.stream-token` next to
//! `<session>.stream`, owner-only on Unix, before it writes the port.

use std::fs;
use std::io::Write;
use std::path::Path;

use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request;

use crate::native::human::is_on;
use crate::session_files::SessionFile;

use super::dashboard::{constant_time_eq, write_json_error_response_no_cors};
use super::discovery::discover_sessions;
use super::origin::request_header_value;
use super::StreamServer;

const DISABLE_COMMAND_ENV: &str = "AGENT_BROWSER_STREAM_DISABLE_COMMAND";

pub(super) struct StreamAuth {
    token: String,
    command_disabled: bool,
}

impl StreamAuth {
    /// A fresh 256-bit token. Fails rather than serve the port without one.
    pub(super) fn new() -> Result<Self, String> {
        let mut bytes = [0u8; 32];
        getrandom::getrandom(&mut bytes)
            .map_err(|error| format!("Failed to generate stream token: {error}"))?;
        Ok(Self {
            token: hex::encode(bytes),
            command_disabled: std::env::var(DISABLE_COMMAND_ENV).is_ok_and(|value| is_on(&value)),
        })
    }

    /// Status to refuse the peeked `request` with, or `None` to let it through.
    /// The token goes first, so a refused client cannot tell which routes exist.
    /// Headers past the peeked bytes are not seen, so such a request fails closed.
    pub(super) fn refusal(&self, request: &str) -> Option<&'static str> {
        let presented = request_header_value(request, "authorization")
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim());
        if !presented.is_some_and(|token| constant_time_eq(&self.token, token)) {
            return Some("401 Unauthorized");
        }
        let path = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/");
        if self.command_disabled && path.split('?').next() == Some("/api/command") {
            return Some("404 Not Found");
        }
        None
    }
}

/// Answers a refused connection. Reads the peeked bytes first, because closing
/// a socket with unread data sends a reset that can drop the response.
pub(super) async fn refuse(mut stream: TcpStream, peeked_len: usize, status: &'static str) {
    let mut discard = vec![0u8; peeked_len];
    let _ = stream.read_exact(&mut discard).await;
    let message = if status.starts_with("401") {
        "Missing or invalid stream token."
    } else {
        "Not found."
    };
    write_json_error_response_no_cors(&mut stream, status, message).await;
}

impl StreamServer {
    /// Token clients send as `Authorization: Bearer <token>`.
    pub fn token(&self) -> &str {
        &self.auth.token
    }
}

/// Writes `token` to `path`, readable only by the owner on Unix. On Windows the
/// file inherits the socket directory's ACL.
pub(crate) fn write_file(path: &Path, token: &str) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(token.as_bytes())
}

/// Writes the session's token, then its port, so a client that finds the port
/// finds the token. On failure it removes the token and shuts `server` down, so
/// no file or handle advertises a server nobody can authenticate to.
pub(crate) async fn write_discovery_files(
    dir: &Path,
    session: &str,
    server: &StreamServer,
) -> Result<(), String> {
    let token_path = SessionFile::StreamToken.path_in(dir, session);
    let port_path = SessionFile::Stream.path_in(dir, session);
    let written = write_file(&token_path, server.token())
        .map_err(|e| {
            format!(
                "Failed to write stream token '{}': {e}",
                token_path.display()
            )
        })
        .and_then(|()| {
            fs::write(&port_path, server.port().to_string()).map_err(|e| {
                // Drop any port file this write failed to replace; a directory
                // in its place makes the removal fail, which is fine.
                let _ = fs::remove_file(&port_path);
                format!(
                    "Failed to write stream metadata '{}': {e}",
                    port_path.display()
                )
            })
        });
    if written.is_err() {
        let _ = fs::remove_file(&token_path);
        server.shutdown().await;
    }
    written
}

/// WebSocket request to the stream server on `port`, with the token when given.
pub(crate) fn ws_request(port: u16, path: &str, token: Option<&str>) -> Request {
    let mut request = format!("ws://127.0.0.1:{port}{path}")
        .into_client_request()
        .expect("a loopback URL with a numeric port is valid");
    if let Some(value) = token.and_then(|token| format!("Bearer {token}").parse().ok()) {
        request.headers_mut().insert("authorization", value);
    }
    request
}

/// Token of the active session streaming on `port`, from its `.stream-token`
/// file. `None` for a daemon older than the token, which needs none.
pub(super) fn token_for_port(port: u16) -> Option<String> {
    let sessions: Vec<Value> = serde_json::from_str(&discover_sessions()).ok()?;
    let session = sessions
        .iter()
        .find(|session| session["port"].as_u64() == Some(u64::from(port)))?["session"]
        .as_str()?
        .to_string();
    let token = fs::read_to_string(SessionFile::StreamToken.path(&session)).ok()?;
    Some(token.trim().to_string())
}

/// Test helper: the token written for the stream on `port`, found through the
/// `.stream` file that holds that port.
#[cfg(test)]
pub(crate) fn token_written_for(port: u64) -> String {
    let dir = crate::connection::get_socket_dir();
    let session = fs::read_dir(&dir)
        .expect("socket dir is readable")
        .flatten()
        .find_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let session = name.strip_suffix(".stream")?.to_string();
            let held = fs::read_to_string(entry.path()).ok()?;
            (held.trim() == port.to_string()).then_some(session)
        })
        .expect("a .stream file holds the port");
    fs::read_to_string(SessionFile::StreamToken.path_in(&dir, &session))
        .expect("the token file sits next to the .stream file")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::stream::origin::invariant::refused_origins;
    use crate::native::stream::IdleActivity;
    use crate::test_utils::EnvGuard;
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::tungstenite::Error as WsError;

    fn auth(command_disabled: bool) -> StreamAuth {
        StreamAuth {
            token: "a".repeat(64),
            command_disabled,
        }
    }

    fn request(path: &str, authorization: Option<&str>) -> String {
        let header = authorization
            .map(|value| format!("Authorization: {value}\r\n"))
            .unwrap_or_default();
        format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:1\r\n{header}\r\n")
    }

    #[test]
    fn refusal_requires_the_exact_bearer_token() {
        let right = format!("Bearer {}", "a".repeat(64));
        for wrong in [
            None,
            Some(format!("Bearer {}", "b".repeat(64))),
            Some(format!("Bearer {}", "a".repeat(63))),
            Some(format!("Basic {}", "a".repeat(64))),
        ] {
            assert_eq!(
                auth(false).refusal(&request("/api/status", wrong.as_deref())),
                Some("401 Unauthorized"),
                "{wrong:?}"
            );
        }
        assert_eq!(
            auth(false).refusal(&request("/api/status", Some(&right))),
            None
        );
        assert_eq!(
            auth(false).refusal(&request("/api/command", Some(&right))),
            None
        );
    }

    #[test]
    fn refusal_hides_api_command_only_when_disabled_and_after_the_token() {
        let right = format!("bearer {}", "a".repeat(64));
        for path in ["/api/command", "/api/command?x=1"] {
            assert_eq!(
                auth(true).refusal(&request(path, Some(&right))),
                Some("404 Not Found")
            );
        }
        for path in ["/api/chat", "/api/sessions", "/"] {
            assert_eq!(auth(true).refusal(&request(path, Some(&right))), None);
        }
        assert_eq!(
            auth(true).refusal(&request("/api/command", None)),
            Some("401 Unauthorized")
        );
    }

    #[test]
    fn write_file_replaces_any_previous_file_with_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.stream-token");
        fs::write(&path, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_file(&path, "secret").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    async fn start(name: &str) -> StreamServer {
        let (server, _) = StreamServer::start_without_client(
            0,
            name.to_string(),
            true,
            Arc::new(IdleActivity::new()),
        )
        .await
        .expect("server start");
        server
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discovery_files_are_written_token_first_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let server = start("token-files").await;
        write_discovery_files(dir.path(), "ok", &server)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("ok.stream-token")).unwrap(),
            server.token()
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("ok.stream")).unwrap(),
            server.port().to_string()
        );
        server.shutdown().await;

        // A directory where a file goes makes that write fail.
        for blocked in ["bad.stream-token", "bad.stream"] {
            let _ = fs::remove_dir(dir.path().join("bad.stream-token"));
            let _ = fs::remove_dir(dir.path().join("bad.stream"));
            fs::create_dir(dir.path().join(blocked)).unwrap();
            let server = start("token-files-fail").await;
            let port = server.port();
            assert!(write_discovery_files(dir.path(), "bad", &server)
                .await
                .is_err());
            assert!(
                !dir.path().join("bad.stream-token").is_file(),
                "{blocked}: no token file may outlive the failure"
            );
            assert!(
                !dir.path().join("bad.stream").is_file(),
                "{blocked}: no port file may be written"
            );
            assert!(
                TcpStream::connect(("127.0.0.1", port)).await.is_err(),
                "{blocked}: the server must be shut down"
            );
        }
    }

    async fn http(port: u16, method: &str, path: &str, headers: &str) -> String {
        let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Content-Length: 2\r\n\r\n{{}}"
        );
        client.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    fn ws_status(result: Result<impl Sized, WsError>) -> Option<u16> {
        match result {
            Err(WsError::Http(response)) => Some(response.status().as_u16()),
            _ => None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn websocket_needs_the_token_before_the_origin_check() {
        let server = start("token-ws").await;
        let port = server.port();

        let origin = refused_origins(port).into_iter().next().unwrap();
        let missing = tokio_tungstenite::connect_async(ws_request(port, "/", None)).await;
        assert_eq!(ws_status(missing), Some(401));
        let mut foreign_without_token = ws_request(port, "/", None);
        foreign_without_token
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        assert_eq!(
            ws_status(tokio_tungstenite::connect_async(foreign_without_token).await),
            Some(401)
        );
        let wrong = "0".repeat(64);
        let wrong = tokio_tungstenite::connect_async(ws_request(port, "/", Some(&wrong))).await;
        assert_eq!(ws_status(wrong), Some(401));

        let mut foreign = ws_request(port, "/", Some(server.token()));
        foreign
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        assert_eq!(
            ws_status(tokio_tungstenite::connect_async(foreign).await),
            Some(403)
        );

        let (mut ws, _) =
            tokio_tungstenite::connect_async(ws_request(port, "/", Some(server.token())))
                .await
                .expect("the token connects");
        use futures_util::StreamExt;
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("status should arrive")
            .unwrap()
            .unwrap();
        assert!(first.into_text().unwrap().contains(r#""type":"status""#));
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_needs_the_token_on_every_route() {
        let server = start("token-http").await;
        let port = server.port();
        let bearer = format!("Authorization: Bearer {}\r\n", server.token());

        for (method, path) in [
            ("GET", "/api/status"),
            ("POST", "/api/command"),
            ("GET", "/"),
        ] {
            let response = http(port, method, path, "").await;
            assert!(
                response.starts_with("HTTP/1.1 401 Unauthorized"),
                "{method} {path}: {response}"
            );
        }
        let response = http(port, "GET", "/api/status", &bearer).await;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        server.shutdown().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disabled_command_answers_404_even_with_token_and_origin() {
        let server = {
            let guard = EnvGuard::new(&[DISABLE_COMMAND_ENV]);
            guard.set(DISABLE_COMMAND_ENV, "1");
            start("token-command-off").await
        };
        let port = server.port();
        let headers = format!(
            "Authorization: Bearer {}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\n",
            server.token()
        );
        // No daemon listens for this session, so a relayed command would get 502.
        let response = http(port, "POST", "/api/command", &headers).await;
        assert!(response.starts_with("HTTP/1.1 404 Not Found"), "{response}");
        server.shutdown().await;
    }
}
