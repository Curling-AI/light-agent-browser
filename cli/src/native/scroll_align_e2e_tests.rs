//! Fork: e2e checks that a click reaches a target below a fixed header
//! (scroll_align.rs), on an engine that ignores the `block` option of
//! `scrollIntoView` (Lightpanda) and on one that honors it (Chrome), and that
//! an overlay over the target still refuses the click.
//!
//! Run with `cargo test click_below_fixed_header -- --ignored --test-threads=1`,
//! and with `LIGHTPANDA_BIN` set for the Lightpanda test, which the
//! `e2e_lightpanda` run of an upstream sync also picks up.

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::actions::{execute_command, DaemonState};

/// A page with a 120px fixed header, a button just below it that is visible
/// without scrolling, a button far below the fold, and a modal (hidden until
/// opened) whose backdrop covers the whole viewport.
const PAGE: &str = r#"<!doctype html>
<html><head><meta charset="utf-8"><title>Fixed header</title>
<style>
  body { margin: 0; }
  header { position: fixed; top: 0; left: 0; right: 0; height: 120px; background: #333; color: #fff; z-index: 10; }
  main { padding-top: 130px; }
  .spacer { height: 2500px; }
  button { display: block; width: 200px; height: 40px; }
  #modal { display: none; position: fixed; top: 0; left: 0; right: 0; bottom: 0; background: rgba(0, 0, 0, 0.4); z-index: 20; }
  #modal.open { display: block; }
  #dialog { position: fixed; top: 25%; left: 0; right: 0; height: 50%; background: #fff; }
</style></head>
<body>
<header id="top">Site header</header>
<main>
  <button id="near" onclick="document.getElementById('result').textContent = 'near clicked'">Near</button>
  <div id="result">idle</div>
  <div class="spacer"></div>
  <button id="far" onclick="document.getElementById('result').textContent = 'far clicked'">Far</button>
  <div class="spacer"></div>
</main>
<div id="modal"><div id="dialog">Accept cookies?</div></div>
</body></html>"#;

/// Serves [`PAGE`] on a local port.
async fn serve_page() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                PAGE.len(),
                PAGE,
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (url, handle)
}

async fn run(state: &mut DaemonState, id: &str, mut cmd: Value) -> Value {
    cmd["id"] = json!(id);
    execute_command(&cmd, state).await
}

fn assert_success(resp: &Value) {
    assert_eq!(resp["success"], true, "command failed: {resp}");
}

async fn eval(state: &mut DaemonState, script: &str) -> Value {
    let resp = run(
        state,
        "eval",
        json!({ "action": "evaluate", "script": script }),
    )
    .await;
    assert_success(&resp);
    resp["data"]["result"].clone()
}

async fn result_text(state: &mut DaemonState) -> String {
    eval(state, "document.getElementById('result').textContent")
        .await
        .as_str()
        .unwrap_or_default()
        .to_string()
}

async fn reset(state: &mut DaemonState) {
    eval(
        state,
        "window.scrollTo(0, 0); document.getElementById('result').textContent = 'idle'; true",
    )
    .await;
}

/// The refs of the "Near" and "Far" buttons, as `@eN`.
async fn button_refs(state: &mut DaemonState) -> (String, String) {
    let resp = run(state, "snapshot", json!({ "action": "snapshot" })).await;
    assert_success(&resp);
    let refs = resp["data"]["refs"]
        .as_object()
        .unwrap_or_else(|| panic!("no refs in snapshot: {resp}"));
    let find = |name: &str| {
        let (id, _) = refs
            .iter()
            .find(|(_, node)| node["name"] == name)
            .unwrap_or_else(|| panic!("no ref for {name}: {resp}"));
        format!("@{id}")
    };
    (find("Near"), find("Far"))
}

async fn click(state: &mut DaemonState, selector: &str) -> Value {
    run(
        state,
        "click",
        json!({ "action": "click", "selector": selector }),
    )
    .await
}

/// Clicks both buttons through a CSS selector and through a ref, then opens
/// the modal and checks that every click is refused as covered.
async fn fixed_header_scenario(launch: Value) {
    let (url, _server) = serve_page().await;
    let mut state = DaemonState::new();
    assert_success(&run(&mut state, "launch", launch).await);
    assert_success(
        &run(
            &mut state,
            "open",
            json!({ "action": "navigate", "url": url }),
        )
        .await,
    );
    let (near_ref, far_ref) = button_refs(&mut state).await;

    for near in ["#near", near_ref.as_str()] {
        reset(&mut state).await;
        let resp = click(&mut state, near).await;
        assert_success(&resp);
        assert_eq!(result_text(&mut state).await, "near clicked", "{near}");
        assert_eq!(
            eval(&mut state, "window.scrollY").await,
            json!(0),
            "{near}: a visible target must not move the page"
        );
    }

    for far in ["#far", far_ref.as_str()] {
        reset(&mut state).await;
        let resp = click(&mut state, far).await;
        assert_success(&resp);
        assert_eq!(result_text(&mut state).await, "far clicked", "{far}");
        let centered = eval(
            &mut state,
            "(() => { const r = document.getElementById('far').getBoundingClientRect(); \
             return Math.abs(r.top + r.height / 2 - window.innerHeight / 2) <= 2; })()",
        )
        .await;
        assert_eq!(
            centered,
            json!(true),
            "{far}: the target must be centered in the viewport"
        );
    }

    reset(&mut state).await;
    eval(
        &mut state,
        "document.getElementById('modal').className = 'open'; true",
    )
    .await;
    for target in ["#near", near_ref.as_str(), "#far", far_ref.as_str()] {
        let resp = click(&mut state, target).await;
        assert_eq!(
            resp["success"], false,
            "{target}: a click under the modal must be refused: {resp}"
        );
        let error = resp["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("is covered by <div#"),
            "{target}: unexpected error: {error}"
        );
        assert_eq!(result_text(&mut state).await, "idle", "{target}");
    }

    let _ = run(&mut state, "close", json!({ "action": "close" })).await;
}

#[tokio::test]
#[ignore]
async fn e2e_chrome_click_below_fixed_header() {
    fixed_header_scenario(json!({ "action": "launch", "headless": true })).await;
}

#[tokio::test]
#[ignore]
async fn e2e_lightpanda_click_below_fixed_header() {
    let lightpanda_bin = match std::env::var("LIGHTPANDA_BIN") {
        Ok(path) if !path.is_empty() => path,
        _ => return,
    };
    fixed_header_scenario(json!({
        "action": "launch",
        "headless": true,
        "engine": "lightpanda",
        "executablePath": lightpanda_bin,
    }))
    .await;
}
