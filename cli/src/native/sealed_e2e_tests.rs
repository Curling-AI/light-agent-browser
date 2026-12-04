//! End-to-end tests of sealed fields (fork-only, sealed.rs): a real browser
//! fills sealed values, and no response, console line, request log or HAR
//! hands them back.
//!
//! Run with `cargo test e2e_sealed -- --ignored --test-threads=1`, and with
//! `LIGHTPANDA_BIN` set for the Lightpanda test.

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::actions::{execute_command, DaemonState};

const DOCUMENT: &str = "12345678909";
const PASSWORD: &str = "S3cr3t pass!";

/// Every form a test value may leak in.
fn leaks(text: &str) -> Vec<&'static str> {
    [
        DOCUMENT,
        PASSWORD,
        "S3cr3t+pass%21",
        "S3cr3t%20pass!",
        "S3cr3t%20pass%21",
    ]
    .into_iter()
    .filter(|form| text.contains(form))
    .collect()
}

fn form_page(port: u16) -> String {
    format!(
        r#"<!doctype html><html><head><title>Sealed form</title></head><body>
<form id="f" method="post" action="/login">
  <label>User <input id="user" name="user"></label>
  <label>Password <input id="pw" type="password" name="pw"></label>
  <label>Document <input id="doc" name="doc"></label>
  <input id="hidden" name="hidden" style="display:none">
  <div style="position:relative;width:220px;height:30px">
    <input id="covered" name="covered" style="width:200px">
    <div style="position:absolute;left:0;top:0;width:220px;height:30px;background:#fff"></div>
  </div>
  <button id="go" type="submit">Go</button>
</form>
<iframe id="frame" src="http://localhost:{port}/frame" width="320" height="80"></iframe>
<script>
document.getElementById('doc').addEventListener('change', e => console.log('doc is ' + e.target.value));
</script>
</body></html>"#
    )
}

/// Serves the form, a frame on another origin (localhost, not 127.0.0.1),
/// and a page that echoes the posted body.
async fn start_server() -> (String, u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let mut read = 0;
                // Read the head, then the body its Content-Length names.
                loop {
                    let n = stream.read(&mut buf[read..]).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    read += n;
                    let text = String::from_utf8_lossy(&buf[..read]).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length = text[..head_end]
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if read >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&buf[..read]).to_string();
                let body = if request.starts_with("GET /frame") {
                    "<!doctype html><title>Frame</title><label>Other <input id=\"other\"></label>"
                        .to_string()
                } else if request.starts_with("POST /login") {
                    let posted = request.split("\r\n\r\n").nth(1).unwrap_or("");
                    format!("<!doctype html><title>Welcome</title><p id=\"echo\">You sent: {posted}</p>")
                } else {
                    form_page(port)
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body,
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}/"), port, handle)
}

struct Run {
    state: DaemonState,
    seen: Vec<Value>,
    next_id: u32,
}

impl Run {
    async fn send(&mut self, mut cmd: Value) -> Value {
        self.next_id += 1;
        cmd["id"] = json!(self.next_id.to_string());
        let resp = execute_command(&cmd, &mut self.state).await;
        self.seen.push(resp.clone());
        resp
    }

    async fn ok(&mut self, cmd: Value) -> Value {
        let resp = self.send(cmd.clone()).await;
        assert_eq!(resp["success"], true, "{cmd} failed: {resp}");
        resp
    }

    async fn refused(&mut self, cmd: Value, code: &str) -> Value {
        let resp = self.send(cmd.clone()).await;
        assert_eq!(resp["success"], false, "{cmd} was not refused: {resp}");
        assert_eq!(resp["code"], code, "{cmd}: {resp}");
        resp
    }
}

fn sealed_fill(selector: &str, value: &str, origin: &str) -> Value {
    json!({ "action": "fill", "selector": selector, "value": value, "sealed": true, "expectOrigin": origin })
}

fn ref_of(snapshot: &str, needle: &str) -> Option<String> {
    let line = snapshot.lines().find(|line| line.contains(needle))?;
    let rest = line.split("ref=").nth(1)?;
    Some(format!("@{}", rest.split([']', ',']).next()?))
}

async fn sealed_scenario(launch: Value, frames: bool) {
    let (base_url, port, _server) = start_server().await;
    let origin = format!("http://127.0.0.1:{port}");
    let mut run = Run {
        state: DaemonState::new(),
        seen: Vec::new(),
        next_id: 0,
    };
    run.ok(launch).await;
    run.ok(json!({ "action": "navigate", "url": base_url }))
        .await;
    // The first read turns the request log on.
    run.ok(json!({ "action": "requests" })).await;
    run.ok(json!({ "action": "har_start" })).await;

    // Origin and visibility, before any value.
    let field = run
        .ok(json!({ "action": "fieldorigin", "selector": "#doc" }))
        .await;
    assert_eq!(field["data"]["origin"], origin.as_str(), "{field}");
    assert_eq!(field["data"]["visible"], true, "{field}");
    let hidden = run
        .ok(json!({ "action": "fieldorigin", "selector": "#hidden" }))
        .await;
    assert_eq!(hidden["data"]["reason"], "hidden", "{hidden}");
    let covered = run
        .ok(json!({ "action": "fieldorigin", "selector": "#covered" }))
        .await;
    assert_eq!(covered["data"]["reason"], "covered", "{covered}");
    let button = run
        .ok(json!({ "action": "fieldorigin", "selector": "#go" }))
        .await;
    assert_eq!(button["data"]["reason"], "not-fillable", "{button}");

    // Refusals before the fill.
    run.refused(
        sealed_fill("#doc", DOCUMENT, "https://elsewhere.example"),
        "origin_mismatch",
    )
    .await;
    run.refused(sealed_fill("#hidden", DOCUMENT, &origin), "not_visible")
        .await;
    run.refused(sealed_fill("#covered", DOCUMENT, &origin), "not_visible")
        .await;
    run.refused(sealed_fill("#go", DOCUMENT, &origin), "not_fillable")
        .await;
    run.refused(
        json!({ "action": "fill", "selector": "#doc", "sealed": true, "expectOrigin": origin }),
        "no_value",
    )
    .await;

    if frames {
        let snapshot = run
            .ok(json!({ "action": "snapshot", "interactive": true }))
            .await;
        let text = snapshot["data"]["snapshot"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let other = ref_of(&text, "textbox \"Other\"")
            .unwrap_or_else(|| panic!("no ref for the frame's field: {text}"));
        let framed = run
            .ok(json!({ "action": "fieldorigin", "selector": other }))
            .await;
        assert_eq!(
            framed["data"]["origin"],
            format!("http://localhost:{port}").as_str(),
            "{framed}"
        );
        run.refused(sealed_fill(&other, DOCUMENT, &origin), "origin_mismatch")
            .await;
    }

    // The fills.
    let filled = run.ok(sealed_fill("#doc", DOCUMENT, &origin)).await;
    assert_eq!(filled["data"]["sealed"], true, "{filled}");
    run.ok(sealed_fill("#pw", PASSWORD, &origin)).await;

    // Nothing reads them back.
    let snapshot = run.ok(json!({ "action": "snapshot" })).await;
    let text = snapshot["data"]["snapshot"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        text.contains("[sealed]"),
        "no sealed field in the snapshot: {text}"
    );
    for read in [
        json!({ "action": "inputvalue", "selector": "#doc" }),
        json!({ "action": "inputvalue", "selector": "#pw" }),
        json!({ "action": "gettext", "selector": "#doc" }),
        json!({ "action": "innerhtml", "selector": "#doc" }),
        json!({ "action": "getattribute", "selector": "#doc", "attribute": "value" }),
    ] {
        run.refused(read, "sealed").await;
    }
    run.refused(
        json!({ "action": "evaluate", "script": "document.querySelector('#doc').value" }),
        "sealed_page",
    )
    .await;
    run.refused(
        json!({ "action": "waitforfunction", "expression": "document.querySelector('#doc').value.length > 0", "timeout": 1000 }),
        "sealed_page",
    )
    .await;
    // Other fields still read.
    run.ok(json!({ "action": "inputvalue", "selector": "#user" }))
        .await;
    run.ok(json!({ "action": "innerhtml", "selector": "#f" }))
        .await;
    run.ok(json!({ "action": "console" })).await;

    // Submit: the value goes to the site, and the page echoes it back.
    run.ok(json!({ "action": "click", "selector": "#go" }))
        .await;
    run.ok(json!({ "action": "wait", "timeout": 1500 })).await;
    let echo = run
        .ok(json!({ "action": "evaluate", "script": "document.getElementById('echo') ? document.getElementById('echo').textContent : ''" }))
        .await;
    assert!(
        echo["data"].to_string().contains("[sealed]"),
        "the echoed values were not replaced: {echo}"
    );
    run.ok(json!({ "action": "gettext", "selector": "body" }))
        .await;
    run.ok(json!({ "action": "requests" })).await;
    run.ok(json!({ "action": "console" })).await;
    let har_path = std::env::temp_dir().join(format!("sealed-{port}.har"));
    run.ok(json!({ "action": "har_stop", "path": har_path.to_string_lossy() }))
        .await;
    let har = std::fs::read_to_string(&har_path).unwrap_or_default();
    let _ = std::fs::remove_file(&har_path);
    assert!(leaks(&har).is_empty(), "the HAR holds {:?}", leaks(&har));

    run.ok(json!({ "action": "close" })).await;
    let everything = serde_json::to_string(&run.seen).unwrap();
    assert!(
        leaks(&everything).is_empty(),
        "a response holds {:?}",
        leaks(&everything)
    );
}

#[tokio::test]
#[ignore]
async fn e2e_sealed_fill_chrome() {
    sealed_scenario(json!({ "action": "launch", "headless": true }), true).await;
}

#[tokio::test]
#[ignore]
async fn e2e_sealed_fill_lightpanda() {
    let lightpanda_bin = match std::env::var("LIGHTPANDA_BIN") {
        Ok(path) if !path.is_empty() => path,
        _ => return,
    };
    sealed_scenario(
        json!({ "action": "launch", "headless": true, "engine": "lightpanda", "executablePath": lightpanda_bin }),
        false,
    )
    .await;
}
