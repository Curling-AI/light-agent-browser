//! End-to-end tests of sealed fields (fork-only, sealed.rs): a real browser
//! fills sealed values, and no response, console line, request log, HAR or
//! Chrome profile file hands them back.
//!
//! Run with `cargo test e2e_sealed -- --ignored --test-threads=1`, and with
//! `LIGHTPANDA_BIN` set for the Lightpanda test.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::actions::{execute_command, DaemonState};

const DOCUMENT: &str = "12345678909";
const PASSWORD: &str = "S3cr3t pass!";
const CARD: &str = "CARD7781234";

/// Every form a test value may leak in.
fn leaks(text: &str) -> Vec<&'static str> {
    [
        DOCUMENT,
        PASSWORD,
        CARD,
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

/// A sign-in form with the user, the password, and the button in one line:
/// Lightpanda's layout gives an input no width, so the button starts on top of
/// the password field.
const ROW_PAGE: &str = "<!doctype html><title>Row</title><form method=\"post\" action=\"/code\"><label>User <input id=\"ruser\" name=\"user\" autocomplete=\"username\"></label> <label>Password <input id=\"rpw\" name=\"pw\" type=\"password\"></label> <button id=\"rgo\" type=\"submit\">Sign in</button></form>";

/// The next step of the sign-in: a page with only a one-time code field.
const CODE_PAGE: &str = "<!doctype html><title>Code</title><h1>Two-step check</h1><form method=\"post\" action=\"/done\"><label>Code <input id=\"code\" name=\"code\" autocomplete=\"one-time-code\"></label> <button id=\"cgo\" type=\"submit\">Confirm</button></form>";

/// Layers over fields: one that lets pointer events through, the field's own
/// floating label, and another field's label drawn over it.
const LAYERS_PAGE: &str = "<!doctype html><title>Layers</title>\
<div style=\"position:relative;width:220px;height:30px\"><input id=\"ghost\" style=\"width:200px\"><div style=\"position:absolute;left:0;top:0;width:220px;height:30px;pointer-events:none\"></div></div>\
<div style=\"position:relative;width:220px;height:30px\"><input id=\"floating\" style=\"width:200px\"><label for=\"floating\" style=\"position:absolute;left:4px;top:4px\">E-mail</label></div>\
<div style=\"position:relative;width:220px;height:30px\"><input id=\"under-label\" style=\"width:200px\"><label for=\"elsewhere\" style=\"position:absolute;left:0;top:0;width:220px;height:30px;background:#fff\">Other</label></div>\
<input id=\"elsewhere\" style=\"position:absolute;left:-500px\">";

/// Forms without a password field, which Chrome writes into its profile: a
/// POST and a GET.
const PERSONAL_PAGE: &str = "<!doctype html><title>Personal</title><form id=\"post\" method=\"post\" action=\"/personal\"><label>CPF <input id=\"cpf\" name=\"cpf\"></label> <button id=\"cpf-go\" type=\"submit\">Send</button></form><form id=\"get\" method=\"get\" action=\"/search\"><label>Card <input id=\"card\" name=\"card\"></label> <button id=\"card-go\" type=\"submit\">Find</button></form>";

/// Serves the form, a frame on another origin (localhost, not 127.0.0.1),
/// pages that echo the posted body or the query, and the pages above.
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
                let posted = request.split("\r\n\r\n").nth(1).unwrap_or("");
                let path = request.split_whitespace().nth(1).unwrap_or("/");
                let body = if request.starts_with("GET /frame") {
                    "<!doctype html><title>Frame</title><label>Other <input id=\"other\"></label>"
                        .to_string()
                } else if request.starts_with("POST /login")
                    || request.starts_with("POST /personal")
                {
                    format!("<!doctype html><title>Welcome</title><p id=\"echo\">You sent: {posted}</p>")
                } else if request.starts_with("GET /search") {
                    let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
                    format!(
                        "<!doctype html><title>Found</title><p id=\"echo\">Results for {query}</p>"
                    )
                } else if request.starts_with("GET /row") {
                    ROW_PAGE.to_string()
                } else if request.starts_with("POST /code") {
                    CODE_PAGE.to_string()
                } else if request.starts_with("POST /done") {
                    "<!doctype html><title>Done</title><p>Signed in.</p>".to_string()
                } else if request.starts_with("GET /layers") {
                    LAYERS_PAGE.to_string()
                } else if request.starts_with("GET /personal") {
                    PERSONAL_PAGE.to_string()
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

/// The layouts Lightpanda placed a neighbour over: a sign-in row and a page
/// with only a code field fill sealed on both engines, and the layers above
/// fields read the same as in Chrome.
async fn layout_scenario(launch: Value) {
    let (base_url, port, _server) = start_server().await;
    let origin = format!("http://127.0.0.1:{port}");
    let mut run = Run {
        state: DaemonState::new(),
        seen: Vec::new(),
        next_id: 0,
    };
    run.ok(launch).await;

    run.ok(json!({ "action": "navigate", "url": format!("{base_url}row") }))
        .await;
    for field in ["#ruser", "#rpw"] {
        let read = run
            .ok(json!({ "action": "fieldorigin", "selector": field }))
            .await;
        assert_eq!(read["data"]["visible"], true, "{field}: {read}");
    }
    run.ok(sealed_fill("#ruser", "maria.souza", &origin)).await;
    run.ok(sealed_fill("#rpw", PASSWORD, &origin)).await;
    run.ok(json!({ "action": "click", "selector": "#rgo" }))
        .await;
    run.ok(json!({ "action": "wait", "timeout": 1000 })).await;
    let code = run
        .ok(json!({ "action": "fieldorigin", "selector": "#code" }))
        .await;
    assert_eq!(code["data"]["visible"], true, "{code}");
    run.ok(sealed_fill("#code", "482913", &origin)).await;
    run.ok(json!({ "action": "click", "selector": "#cgo" }))
        .await;
    run.ok(json!({ "action": "wait", "timeout": 1000 })).await;
    let title = run.ok(json!({ "action": "title" })).await;
    assert!(title["data"].to_string().contains("Done"), "{title}");

    run.ok(json!({ "action": "navigate", "url": format!("{base_url}layers") }))
        .await;
    for (field, visible) in [
        ("#ghost", true),
        ("#floating", true),
        ("#under-label", false),
    ] {
        let read = run
            .ok(json!({ "action": "fieldorigin", "selector": field }))
            .await;
        assert_eq!(read["data"]["visible"], visible, "{field}: {read}");
    }

    run.ok(json!({ "action": "close" })).await;
    let everything = serde_json::to_string(&run.seen).unwrap();
    assert!(
        leaks(&everything).is_empty(),
        "a response holds {:?}",
        leaks(&everything)
    );
}

/// Every file under `dir` that holds `value`, as UTF-8 or UTF-16 (Chrome's
/// session file keeps some strings as UTF-16).
fn files_holding(dir: &Path, value: &str) -> Vec<PathBuf> {
    let utf16: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                let holds = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
                if holds(value.as_bytes()) || holds(&utf16) {
                    found.push(path);
                }
            }
        }
    }
    found
}

fn fresh_profile_dirs() -> Vec<PathBuf> {
    std::fs::read_dir(std::env::temp_dir())
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("agent-browser-chrome-"))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Sends a sealed value through a POST form and another through a GET form,
/// neither with a password field, then waits long enough for Chrome to write
/// them: the cache, the session file and the autofill database take about a
/// second, the history about ten.
async fn send_personal_values(run: &mut Run, base_url: &str, origin: &str) {
    run.ok(json!({ "action": "navigate", "url": format!("{base_url}personal") }))
        .await;
    run.ok(sealed_fill("#cpf", DOCUMENT, origin)).await;
    run.ok(json!({ "action": "click", "selector": "#cpf-go" }))
        .await;
    run.ok(json!({ "action": "wait", "timeout": 1000 })).await;
    run.ok(json!({ "action": "navigate", "url": format!("{base_url}personal") }))
        .await;
    run.ok(sealed_fill("#card", CARD, origin)).await;
    run.ok(json!({ "action": "click", "selector": "#card-go" }))
        .await;
    run.ok(json!({ "action": "wait", "timeout": 1000 })).await;
    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
}

#[tokio::test]
#[ignore]
async fn e2e_sealed_values_stay_out_of_a_fresh_chrome_profile() {
    let (base_url, port, _server) = start_server().await;
    let origin = format!("http://127.0.0.1:{port}");

    // The check finds what Chrome writes: a --profile keeps the default
    // context, which writes the values.
    let kept = std::env::temp_dir().join(format!("agent-browser-e2e-kept-{port}"));
    let _ = std::fs::remove_dir_all(&kept);
    let mut run = Run {
        state: DaemonState::new(),
        seen: Vec::new(),
        next_id: 0,
    };
    run.ok(json!({ "action": "launch", "headless": true, "profile": kept.to_string_lossy() }))
        .await;
    send_personal_values(&mut run, &base_url, &origin).await;
    let written: Vec<PathBuf> = [DOCUMENT, CARD]
        .iter()
        .flat_map(|value| files_holding(&kept, value))
        .collect();
    run.ok(json!({ "action": "close" })).await;
    let _ = std::fs::remove_dir_all(&kept);
    assert!(
        !written.is_empty(),
        "Chrome wrote no value into a --profile, so the check below proves nothing"
    );

    // A fresh profile opens its pages off the record.
    let before = fresh_profile_dirs();
    let mut run = Run {
        state: DaemonState::new(),
        seen: Vec::new(),
        next_id: 0,
    };
    run.ok(json!({ "action": "launch", "headless": true }))
        .await;
    let profiles: Vec<PathBuf> = fresh_profile_dirs()
        .into_iter()
        .filter(|dir| !before.contains(dir))
        .collect();
    assert!(
        !profiles.is_empty(),
        "no fresh profile appeared in the temp dir"
    );
    send_personal_values(&mut run, &base_url, &origin).await;
    let leaked: Vec<PathBuf> = profiles
        .iter()
        .flat_map(|dir| [DOCUMENT, CARD].map(|value| files_holding(dir, value)))
        .flatten()
        .collect();
    let tabs = run.ok(json!({ "action": "tab_list" })).await;
    run.ok(json!({ "action": "close" })).await;
    assert!(leaked.is_empty(), "the profile holds a value in {leaked:?}");
    assert_eq!(
        tabs["data"]["tabs"].as_array().map(Vec::len),
        Some(1),
        "Chrome's own first tab is still open: {tabs}"
    );
}

#[tokio::test]
#[ignore]
async fn e2e_sealed_fill_layouts_chrome() {
    layout_scenario(json!({ "action": "launch", "headless": true })).await;
}

#[tokio::test]
#[ignore]
async fn e2e_sealed_fill_layouts_lightpanda() {
    let lightpanda_bin = match std::env::var("LIGHTPANDA_BIN") {
        Ok(path) if !path.is_empty() => path,
        _ => return,
    };
    layout_scenario(
        json!({ "action": "launch", "headless": true, "engine": "lightpanda", "executablePath": lightpanda_bin }),
    )
    .await;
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
