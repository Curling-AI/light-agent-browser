//! Tests of the stream's `action` message (fork-only, action_event.rs). The
//! `e2e_` tests drive Chrome: `cargo test e2e_action_event -- --ignored --test-threads=1`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::action_event::kind_of;
use super::actions::{execute_command, tests::mock_cdp, DaemonState};
use super::browser::BrowserManager;
use super::policy::{ActionPolicy, ConfirmActions};
use super::stream::{timestamp_ms, StreamServer};
use crate::test_utils::EnvGuard;

const SECRET: &str = "S3cret-sentinel";

/// A session and the viewer connected to its stream.
struct Watched {
    state: DaemonState,
    viewer: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl Watched {
    async fn new(mut state: DaemonState) -> Self {
        serve(&mut state).await;
        let server = state.stream_server.as_ref().unwrap();
        let request = super::stream::token::ws_request(server.port(), "", Some(server.token()));
        let (mut viewer, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        // The client counts as connected once the first message is out.
        viewer.next().await.unwrap().unwrap();
        Self { state, viewer }
    }

    /// Runs a command and returns its response and the `action` messages it sent.
    async fn act(&mut self, mut cmd: Value) -> (Value, Vec<Value>) {
        cmd["id"] = json!("1");
        let resp = execute_command(&cmd, &mut self.state).await;
        let server = self.state.stream_server.as_ref().unwrap();
        server.broadcast_error("end of command");
        let mut actions = Vec::new();
        loop {
            let message = tokio::time::timeout(Duration::from_secs(5), self.viewer.next())
                .await
                .expect("the stream went quiet")
                .unwrap()
                .unwrap();
            let Ok(message) = serde_json::from_str::<Value>(message.to_text().unwrap()) else {
                continue;
            };
            if message["type"] == "action" {
                actions.push(message);
            } else if message["message"] == "end of command" {
                return (resp, actions);
            }
        }
    }

    /// Runs a command that must succeed, and checks and returns what it announced.
    async fn expect(&mut self, cmd: Value, expected: &[(&str, Option<[f64; 4]>)]) -> Vec<Value> {
        let (resp, actions) = self.act(cmd.clone()).await;
        assert_eq!(resp["success"], true, "{cmd}: {resp}");
        assert_eq!(actions.len(), expected.len(), "{cmd}: {actions:?}");
        for (action, (kind, rect)) in actions.iter().zip(expected) {
            assert_eq!(action["kind"], *kind, "{cmd}: {actions:?}");
            assert_eq!(action["box"].is_null(), rect.is_none(), "{cmd}: {action}");
            for (key, want) in ["x", "y", "width", "height"]
                .iter()
                .zip(rect.iter().flatten())
            {
                let got = action["box"][key].as_f64().unwrap();
                assert!((got - want).abs() <= 1.0, "{cmd}: {rect:?}, got {action}");
            }
        }
        actions
    }

    /// [`Self::expect`] on a page with [`INPUT_LOG`]: each announcement must
    /// also come before the page sees the input it announces.
    async fn expect_first(
        &mut self,
        cmd: Value,
        expected: &[(&str, Option<[f64; 4]>)],
    ) -> Vec<Value> {
        let reset = "log.length = 0; document.title = ''";
        self.act(json!({ "action": "evaluate", "script": reset }))
            .await;
        let actions = self.expect(cmd.clone(), expected).await;
        // Read through the title: a sealed page refuses scripts.
        let (title, _) = self.act(json!({ "action": "title" })).await;
        let log: Vec<(String, u64)> =
            serde_json::from_str(title["data"]["title"].as_str().unwrap()).unwrap_or_default();
        let mut next = 0;
        for action in &actions {
            // The page sees a scroll late or not at all: the mock times it.
            if ["scroll", "read"].contains(&action["kind"].as_str().unwrap()) && log.is_empty() {
                continue;
            }
            let at = action["timestamp"].as_u64().unwrap();
            assert!(at <= log[next].1, "{cmd}: {action} is after {log:?}");
            // The destination of a drag comes between the press and the move.
            if action["kind"] == "drag" && next == 0 {
                let press = log
                    .iter()
                    .position(|(name, _)| name == "mousedown")
                    .unwrap();
                let held = &log[press..];
                next = press
                    + held
                        .iter()
                        .position(|(name, _)| name == "mousemove")
                        .unwrap();
                let destination = actions[1]["timestamp"].as_u64().unwrap();
                assert!(destination >= log[press].1, "{actions:?} {log:?}");
            }
        }
        actions
    }
}

async fn serve(state: &mut DaemonState) {
    let (server, slot) = StreamServer::start_without_client(
        0,
        "action-event".to_string(),
        true,
        state.idle_activity.clone(),
    )
    .await
    .unwrap();
    state.stream_server = Some(Arc::new(server));
    // Frames come from a browser launched later, never from the mock.
    if state.browser.is_none() {
        state.stream_client = Some(slot);
    }
}

/// A session on a mock page where every lookup finds one element, whose box is
/// what `measure` answers, which also runs before each lookup and each release.
/// Also returns the calls and when the first one that acts on the page came in,
/// 0 for none.
async fn mock_state(
    measure: impl Fn(&str) -> Result<Value, String> + Send + Sync + 'static,
) -> (
    DaemonState,
    Arc<std::sync::Mutex<Vec<Value>>>,
    Arc<AtomicU64>,
) {
    let acted_at = Arc::new(AtomicU64::new(0));
    let acted = acted_at.clone();
    let (client, calls) = mock_cdp(move |request| {
        let method = request["method"].as_str().unwrap();
        let script = request["params"]["functionDeclaration"].as_str();
        let acts =
            |js: &str| js.contains("HTMLSelectElement)") || js.contains("smoothPendingDelta");
        if (method.starts_with("Input.") || script.is_some_and(acts))
            && acted
                .compare_exchange(0, timestamp_ms(), Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            // An announcement sent after the input gets a later timestamp.
            std::thread::sleep(Duration::from_millis(20));
        }
        match method {
            "DOM.getBoxModel" => measure(method),
            // Also the box of the viewport, for commands without a target.
            "Runtime.evaluate" => {
                measure(method)?;
                Ok(json!({ "result": { "objectId": "node", "type": "object", "value": [0, 0, 30, 40] } }))
            }
            "Runtime.releaseObject" => measure(method),
            "DOM.resolveNode" => {
                measure(method)?;
                Ok(json!({ "object": { "objectId": "node", "type": "object" } }))
            }
            "DOM.getContentQuads" => Ok(json!({ "quads": [[0, 0, 30, 0, 30, 40, 0, 40]] })),
            "DOM.getNodeForLocation" => Ok(json!({ "frameId": "main", "backendNodeId": 42 })),
            "Page.getFrameTree" => Ok(json!({ "frameTree": { "frame": { "id": "main" } } })),
            "Runtime.callFunctionOn" => {
                let places = script.is_some_and(|js| js.contains("clickPoint"));
                let value = if places {
                    json!({ "x": 15, "y": 20 })
                } else {
                    Value::Null
                };
                Ok(json!({ "result": { "objectId": "node", "type": "object", "value": value } }))
            }
            _ => Ok(json!({})),
        }
    })
    .await;
    let mut browser = BrowserManager::for_test(client, String::new());
    browser.seed_page("page");
    let mut state = {
        // Other tests set the variables this reads.
        let _env = EnvGuard::new(&[]);
        DaemonState::new()
    };
    state.browser = Some(browser);
    // Targets are refs: a selector, or a scroll without one, also reads the
    // active frame, which is global to the process, so a test running next to
    // this one could change it.
    state
        .ref_map
        .add("e1".to_string(), Some(42), "button", "Go", None);
    (state, calls, acted_at)
}

fn measured(_: &str) -> Result<Value, String> {
    Ok(json!({ "model": { "border": [0, 0, 30, 0, 30, 40, 0, 40] } }))
}

fn mock_commands() -> Vec<(Value, &'static str)> {
    vec![
        (
            json!({ "action": "fill", "selector": "@e1", "value": SECRET }),
            "type",
        ),
        (
            json!({ "action": "type", "selector": "@e1", "text": SECRET }),
            "type",
        ),
        (
            json!({ "action": "keyboard", "subaction": "type", "text": SECRET }),
            "type",
        ),
        (json!({ "action": "inserttext", "text": SECRET }), "type"),
        (
            json!({ "action": "select", "selector": "@e1", "values": [SECRET] }),
            "select",
        ),
        (
            json!({ "action": "scroll", "selector": "@e1", "amount": 50 }),
            "scroll",
        ),
        (json!({ "action": "wheel", "deltaY": 50 }), "scroll"),
        (json!({ "action": "press", "key": "F9" }), "key"),
        (json!({ "action": "keydown", "key": "F9" }), "key"),
        (json!({ "action": "click", "selector": "@e1" }), "click"),
        (
            json!({ "action": "drag", "source": "@e1", "target": "@e1" }),
            "drag",
        ),
    ]
}

#[test]
fn commands_map_to_fixed_kinds() {
    for (cmd, kind) in [
        (json!({ "action": "dblclick" }), Some("click")),
        (json!({ "action": "uncheck" }), Some("click")),
        (
            json!({ "action": "mouse", "eventType": "mousePressed" }),
            Some("click"),
        ),
        (
            json!({ "action": "mouse", "eventType": "mouseReleased" }),
            None,
        ),
        (json!({ "action": "keyboard", "eventType": "keyUp" }), None),
        (json!({ "action": "getbyrole" }), Some("click")),
        (
            json!({ "action": "nth", "subaction": "fill" }),
            Some("type"),
        ),
        (json!({ "action": "getbytext", "subaction": "text" }), None),
        (json!({ "action": "mouseup" }), None),
        (json!({ "action": "keyup" }), None),
        (
            json!({ "action": "input_mouse", "type": "mousePressed" }),
            None,
        ),
        (json!({ "action": "input_keyboard" }), None),
        (json!({ "action": "input_touch" }), None),
        (json!({ "action": "navigate" }), None),
    ] {
        assert_eq!(kind_of(&cmd), kind, "{cmd}");
    }
}

#[tokio::test]
async fn an_announcement_precedes_the_input_and_never_carries_it() {
    let (state, calls, acted_at) = mock_state(measured).await;
    let mut session = Watched::new(state).await;
    for (cmd, kind) in mock_commands() {
        acted_at.store(0, Ordering::SeqCst);
        let (_, actions) = session.act(cmd.clone()).await;
        let messages = if kind == "drag" { 2 } else { 1 };
        assert_eq!(actions.len(), messages, "{cmd}: {actions:?}");
        let acted_at = acted_at.load(Ordering::SeqCst);
        assert!(
            actions[0]["timestamp"].as_u64().unwrap() <= acted_at,
            "{cmd}: {actions:?} is after the input at {acted_at}"
        );
        for action in &actions {
            // The whole message, so any added field or text fails here.
            assert_eq!(
                *action,
                json!({
                    "type": "action",
                    "kind": kind,
                    "box": { "x": 0.0, "y": 0.0, "width": 30.0, "height": 40.0 },
                    "timestamp": action["timestamp"],
                }),
                "{cmd}"
            );
        }
    }
    // The focused element of four commands and the one `scroll` names. The
    // other targets are measured through the handle of the action itself.
    let calls = calls.lock().unwrap();
    let released = |call: &&Value| call["method"] == "Runtime.releaseObject";
    assert_eq!(calls.iter().filter(released).count(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_or_slow_measurement_does_not_fail_the_action() {
    let slow = |late: &'static str| {
        move |method: &str| {
            if method == late {
                // Hands this worker's timers over, so the limit fires during the wait.
                tokio::task::block_in_place(|| std::thread::sleep(Duration::from_secs(1)));
            }
            measured(method)
        }
    };
    let failing = |method: &str| match method {
        "DOM.getBoxModel" => Err("no box".to_string()),
        _ => measured(method),
    };
    let fill = json!({ "action": "fill", "selector": "@e1", "value": SECRET });
    let press = json!({ "action": "press", "key": "F9" });
    let scroll = json!({ "action": "scroll", "selector": "@e1", "deltaY": 10 });
    let click = json!({ "action": "click", "selector": "@e1" });
    let drag = json!({ "action": "drag", "source": "@e1", "target": "@e1" });
    // A press point that was placed stands for the box that was not read.
    let point = Some([15.0, 20.0, 0.0, 0.0]);
    let whole = Some([0.0, 0.0, 30.0, 40.0]);
    for (late, mock, commands) in [
        (
            true,
            mock_state(slow("DOM.getBoxModel")).await,
            vec![
                (&press, vec![("key", None)]),
                (&scroll, vec![("scroll", None)]),
                (&fill, vec![("type", None)]),
                (&click, vec![("click", point)]),
                (&drag, vec![("drag", point), ("drag", point)]),
            ],
        ),
        // The handle of a lookup that answers late is released too.
        (
            true,
            mock_state(slow("Runtime.evaluate")).await,
            vec![(&press, vec![("key", None)])],
        ),
        (
            true,
            mock_state(slow("DOM.resolveNode")).await,
            vec![(&scroll, vec![("scroll", None)])],
        ),
        // A box already read does not wait for the release.
        (
            false,
            mock_state(slow("Runtime.releaseObject")).await,
            vec![
                (&press, vec![("key", whole)]),
                (&scroll, vec![("scroll", whole)]),
            ],
        ),
        (
            false,
            mock_state(failing).await,
            vec![
                (&press, vec![("key", None)]),
                (&scroll, vec![("scroll", None)]),
                (&fill, vec![("type", None)]),
                (&click, vec![("click", point)]),
                (&drag, vec![("drag", point), ("drag", point)]),
            ],
        ),
    ] {
        let (state, calls, _) = mock;
        let position = |prefix: &str| {
            let calls = calls.lock().unwrap();
            let starts = |call: &Value| call["method"].as_str().unwrap().starts_with(prefix);
            calls.iter().position(starts)
        };
        let mut session = Watched::new(state).await;
        for (cmd, expected) in commands {
            calls.lock().unwrap().clear();
            session.expect(cmd.clone(), &expected).await;
            if !["key", "scroll"].contains(&expected[0].0) {
                continue; // Measured through the handle of the action itself.
            }
            let released = async {
                while position("Runtime.releaseObject").is_none() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(10), released)
                .await
                .unwrap_or_else(|_| panic!("{cmd}: the handle was not released"));
            // The mock answers in order: input sent during the wait comes first.
            if late && expected == [("key", None)] {
                assert!(position("Input.") < position("Runtime.releaseObject"));
            }
        }
    }
}

#[tokio::test]
async fn a_box_that_is_not_finite_is_sent_as_null() {
    let (state, ..) = mock_state(measured).await;
    let mut session = Watched::new(state).await;
    let server = session.state.stream_server.clone().unwrap();
    for bad in [f64::INFINITY, f64::NAN] {
        let rect = super::screenshot::Rect {
            x: 1.0,
            y: 1.0,
            width: bad,
            height: 1.0,
        };
        server.broadcast_action("click", Some(&rect));
        let (_, actions) = session.act(json!({ "action": "keyup", "key": "F9" })).await;
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert!(actions[0]["box"].is_null(), "{actions:?}");
    }
}

#[tokio::test]
async fn without_a_viewer_nothing_is_measured() {
    let (mut state, calls, _) = mock_state(measured).await;
    serve(&mut state).await;
    for (mut cmd, _) in mock_commands() {
        cmd["id"] = json!("1");
        execute_command(&cmd, &mut state).await;
    }
    let calls = calls.lock().unwrap();
    assert!(calls
        .iter()
        .any(|call| call["method"] == "Input.insertText"));
    for call in calls.iter() {
        assert_ne!(call["method"], "DOM.getBoxModel");
        assert!(!call.to_string().contains("'activeElement'"), "{call}");
    }
}

#[tokio::test]
async fn a_denied_or_parked_action_is_not_announced() {
    let (state, ..) = mock_state(measured).await;
    let mut session = Watched::new(state).await;
    let press = json!({ "action": "press", "key": "F9" });

    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), r#"{"default":"allow","deny":["press"]}"#).unwrap();
    session.state.policy = Some(ActionPolicy::load(file.path().to_str().unwrap()).unwrap());
    let (resp, actions) = session.act(press.clone()).await;
    assert_eq!(resp["success"], false, "{resp}");
    assert!(actions.is_empty(), "{actions:?}");

    session.state.policy = None;
    session.state.confirm_actions = ConfirmActions::parse("press");
    let (resp, actions) = session.act(press).await;
    assert_eq!(resp["data"]["confirmation_required"], true, "{resp}");
    assert!(actions.is_empty(), "{actions:?}");

    let (_, actions) = session.act(json!({ "action": "confirm" })).await;
    assert_eq!(actions.len(), 1, "{actions:?}");
}

/// Serves `/` as `page` and any other path as `frame`.
async fn site(page: impl Fn(u16) -> String, frame: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let page = page(port);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let read = stream.read(&mut buf).await.unwrap_or(0);
            let body = if buf[..read].starts_with(b"GET / ") {
                &page
            } else {
                frame
            };
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close";
            let resp = format!("{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    format!("http://127.0.0.1:{port}/")
}

async fn watched_chrome(url: &str) -> Watched {
    let mut session = Watched::new(DaemonState::new()).await;
    for cmd in [
        json!({ "action": "launch", "headless": true }),
        json!({ "action": "viewport", "width": 800, "height": 600 }),
        json!({ "action": "navigate", "url": url }),
    ] {
        session.expect(cmd, &[]).await;
    }
    session
}

/// Keeps in the title when the page saw each input. The first of a kind holds
/// the page for 20 ms, so an announcement sent after it gets a later timestamp.
const INPUT_LOG: &str = "<script>const log = [];
for (const name of ['mousemove', 'mousedown', 'touchstart', 'keydown', 'beforeinput', 'input', 'change', 'wheel'])
  addEventListener(name, () => {
    const now = Date.now();
    if (log.at(-1)?.[0] !== name) while (Date.now() < now + 20);
    log.push([name, now]);
    document.title = JSON.stringify(log);
  }, { capture: true, passive: true });</script>";

const PAGE: &str = "<!doctype html><style>body{margin:0;height:3000px}
body>*{position:absolute;box-sizing:border-box;margin:0}</style>
<button id=btn style='left:100px;top:100px;width:120px;height:40px'>Go</button>
<input id=field style='left:100px;top:200px;width:200px;height:30px'>
<input id=day type=date style='left:320px;top:200px;width:150px;height:30px'>
<select id=pick style='left:100px;top:260px;width:150px;height:30px'><option>a<option>b</select>
<input id=box type=checkbox style='left:300px;top:260px;width:20px;height:20px'>
<input id=ghost type=checkbox style='left:100px;top:420px;width:0;height:0;border:0;appearance:none'>
<label for=ghost style='left:120px;top:420px;width:60px;height:20px'>Ghost</label>
<input id=under type=checkbox style='left:300px;top:420px;width:20px;height:20px'>
<label for=under style='left:300px;top:420px;width:20px;height:20px'></label>
<input id=clear type=checkbox style='left:400px;top:420px;width:20px;height:20px;opacity:0'>
<div style='left:400px;top:420px;width:20px;height:20px;background:teal'></div>
<div id=from style='left:100px;top:320px;width:50px;height:50px'></div>
<div id=to style='left:300px;top:320px;width:60px;height:60px'></div>
<div id=list style='left:500px;top:100px;width:200px;height:150px;overflow:auto'><p style='height:900px'></div>
<a id=link href='/other' style='left:500px;top:300px;width:80px;height:20px'>Other</a>
<button id=far style='left:100px;top:1500px;width:120px;height:40px'>Far</button>";

#[tokio::test]
#[ignore]
async fn e2e_action_event_announces_each_action_with_its_box() {
    let url = site(|_| format!("{PAGE}{INPUT_LOG}"), "<!doctype html>other").await;
    let mut session = watched_chrome(&url).await;
    let btn = Some([100.0, 100.0, 120.0, 40.0]);
    let field = Some([100.0, 200.0, 200.0, 30.0]);
    let screen = Some([0.0, 0.0, 800.0, 600.0]);
    let spot = Some([150.0, 120.0, 0.0, 0.0]);

    for (cmd, expected) in [
        (
            json!({ "action": "press", "key": "Shift" }),
            vec![("key", None)],
        ),
        (json!({ "action": "snapshot" }), vec![("read", screen)]),
        (
            json!({ "action": "snapshot", "selector": "#btn" }),
            vec![("read", btn)],
        ),
        // Every match the snapshot reads, and nothing for a ref, which it refuses.
        (
            json!({ "action": "snapshot", "selector": "#btn, #field" }),
            vec![("read", Some([100.0, 100.0, 200.0, 130.0]))],
        ),
        (
            json!({ "action": "click", "selector": "#btn" }),
            vec![("click", btn)],
        ),
        (
            json!({ "action": "click", "selector": "#btn", "inputMode": "smooth" }),
            vec![("click", btn)],
        ),
        (
            json!({ "action": "tap", "selector": "#btn" }),
            vec![("click", btn)],
        ),
        (
            json!({ "action": "hover", "selector": "#btn" }),
            vec![("hover", btn)],
        ),
        (
            json!({ "action": "check", "selector": "#box" }),
            vec![("click", Some([300.0, 260.0, 20.0, 20.0]))],
        ),
        // Pressed through the label: the point, not the hidden or covered box.
        (
            json!({ "action": "check", "selector": "#ghost" }),
            vec![("click", Some([150.0, 430.0, 0.0, 0.0]))],
        ),
        (
            json!({ "action": "click", "selector": "#ghost" }),
            vec![("click", Some([150.0, 430.0, 0.0, 0.0]))],
        ),
        (
            json!({ "action": "check", "selector": "#under" }),
            vec![("click", Some([310.0, 430.0, 0.0, 0.0]))],
        ),
        // Covered and without a label: a DOM click, announced with its own box.
        (
            json!({ "action": "check", "selector": "#clear" }),
            vec![("click", Some([400.0, 420.0, 20.0, 20.0]))],
        ),
        (
            json!({ "action": "getbyrole", "role": "button", "name": "Go", "subaction": "click" }),
            vec![("click", btn)],
        ),
        (
            json!({ "action": "fill", "selector": "#field", "value": SECRET }),
            vec![("type", field)],
        ),
        (
            json!({ "action": "type", "selector": "#field", "text": "more" }),
            vec![("type", field)],
        ),
        (
            json!({ "action": "press", "key": "End" }),
            vec![("key", field)],
        ),
        (
            json!({ "action": "keydown", "key": "Shift" }),
            vec![("key", field)],
        ),
        (json!({ "action": "keyup", "key": "Shift" }), vec![]),
        (
            json!({ "action": "keyboard", "subaction": "type", "text": "x" }),
            vec![("type", field)],
        ),
        (
            json!({ "action": "fill", "selector": "#day", "value": "2026-01-02" }),
            vec![("type", Some([320.0, 200.0, 150.0, 30.0]))],
        ),
        (
            json!({ "action": "select", "selector": "#pick", "values": ["b"] }),
            vec![("select", Some([100.0, 260.0, 150.0, 30.0]))],
        ),
        (
            json!({ "action": "drag", "source": "#from", "target": "#to" }),
            vec![
                ("drag", Some([100.0, 320.0, 50.0, 50.0])),
                ("drag", Some([300.0, 320.0, 60.0, 60.0])),
            ],
        ),
        (
            json!({ "action": "mousemove", "x": 150, "y": 120 }),
            vec![("hover", spot)],
        ),
        (json!({ "action": "mousedown" }), vec![("click", spot)]),
        (json!({ "action": "mouseup" }), vec![]),
        (
            json!({ "action": "scroll", "selector": "#list", "direction": "down", "amount": 50 }),
            vec![("scroll", Some([500.0, 100.0, 200.0, 150.0]))],
        ),
        (
            json!({ "action": "wheel", "deltaX": 1 }),
            vec![("scroll", screen)],
        ),
        (
            json!({ "action": "scroll", "direction": "down", "amount": 50 }),
            vec![("scroll", screen)],
        ),
        // The page is 50 px down from here on.
        (
            json!({ "action": "snapshot", "selector": "#btn" }),
            vec![("read", Some([100.0, 50.0, 120.0, 40.0]))],
        ),
    ] {
        session.expect_first(cmd, &expected).await;
    }

    // Below the fold: the box is the one after the click scrolled it in.
    let (resp, actions) = session
        .act(json!({ "action": "click", "selector": "#far" }))
        .await;
    assert_eq!(resp["success"], true, "{resp}");
    let (after, _) = session
        .act(json!({ "action": "boundingbox", "selector": "#far" }))
        .await;
    assert_eq!(actions.len(), 1, "{actions:?}");
    for key in ["x", "y", "width", "height"] {
        let at = |rect: &Value| rect[key].as_f64().unwrap();
        assert!(
            (at(&actions[0]["box"]) - at(&after["data"])).abs() <= 1.0,
            "{actions:?} {after}"
        );
    }
    assert!(
        actions[0]["box"]["y"].as_f64().unwrap() < 600.0,
        "{actions:?}"
    );

    // A target that does not exist: a click never happens, a scroll says so.
    let (resp, actions) = session
        .act(json!({ "action": "click", "selector": "#none" }))
        .await;
    assert_eq!(
        (&resp["success"], actions.len()),
        (&json!(false), 0),
        "{actions:?}"
    );
    let (_, actions) = session
        .act(json!({ "action": "scroll", "selector": "#none" }))
        .await;
    assert_eq!(
        (actions.len(), &actions[0]["box"]),
        (1, &Value::Null),
        "{actions:?}"
    );

    let (resp, actions) = session
        .act(json!({ "action": "snapshot", "selector": "@e1" }))
        .await;
    assert_eq!(
        (&resp["success"], actions.len(), &actions[0]["box"]),
        (&json!(false), 1, &Value::Null),
        "{actions:?}"
    );

    // Human mode scrolls and moves the pointer on its own path.
    session
        .act(json!({ "action": "evaluate", "script": "scrollTo(0, 0)" }))
        .await;
    let human = super::e2e_tests::HumanModeGuard::on();
    for (cmd, expected) in [
        (
            json!({ "action": "scroll", "selector": "#list", "direction": "down", "amount": 50 }),
            ("scroll", Some([500.0, 100.0, 200.0, 150.0])),
        ),
        (
            json!({ "action": "click", "selector": "#btn", "inputMode": "human" }),
            ("click", btn),
        ),
    ] {
        session.expect_first(cmd, &[expected]).await;
    }
    drop(human);

    let link = json!({ "action": "click", "selector": "#link", "newTab": true });
    let actions = session
        .expect(link, &[("click", Some([500.0, 300.0, 80.0, 20.0]))])
        .await;
    let origin = json!({ "action": "evaluate", "script": "performance.timeOrigin" });
    let (origin, _) = session.act(origin).await;
    let opened = origin["data"]["result"].as_f64().unwrap();
    assert!(
        actions[0]["timestamp"].as_f64().unwrap() <= opened,
        "{actions:?} {origin}"
    );
    session.act(json!({ "action": "close" })).await;
}

/// A page that lies about its focus neither moves the box nor hangs the key.
#[tokio::test]
#[ignore]
async fn e2e_action_event_survives_a_page_that_fakes_its_focus() {
    let page = "<!doctype html><body style='margin:0'><form name=activeElement>form</form>
<input id=field style='position:absolute;box-sizing:border-box;left:100px;top:200px;width:200px;height:30px'>";
    let url = site(|_| page.to_string(), "").await;
    let mut session = watched_chrome(&url).await;
    let press = json!({ "action": "press", "key": "Shift" });
    session
        .act(json!({ "action": "focus", "selector": "#field" }))
        .await;
    let field = Some([100.0, 200.0, 200.0, 30.0]);
    session.expect(press.clone(), &[("key", field)]).await;

    for getter in [
        "const loop = { shadowRoot: {} }; return loop.shadowRoot.activeElement = loop;",
        "for (;;);",
    ] {
        let script = format!(
            "Object.defineProperty(Document.prototype, 'activeElement', {{ configurable: true, get() {{ {getter} }} }}); 1"
        );
        let (resp, _) = session
            .act(json!({ "action": "evaluate", "script": script }))
            .await;
        assert_eq!(resp["success"], true, "{resp}");
        let pressed = session.expect(press.clone(), &[("key", None)]);
        tokio::time::timeout(Duration::from_secs(5), pressed)
            .await
            .unwrap_or_else(|_| panic!("the key press hung on: {getter}"));
    }

    let script = "Object.defineProperty(window, 'innerWidth', { get() { for (;;); } }); 1";
    session
        .act(json!({ "action": "evaluate", "script": script }))
        .await;
    let turned = json!({ "action": "wheel", "deltaY": 1 });
    let turned = session.expect(turned, &[("scroll", None)]);
    tokio::time::timeout(Duration::from_secs(5), turned)
        .await
        .expect("the wheel hung on the size of the viewport");
    session.act(json!({ "action": "close" })).await;
}

/// The documented way to place a box on a frame, on a page the browser zooms out.
#[tokio::test]
#[ignore]
async fn e2e_action_event_box_maps_to_a_scaled_frame() {
    let page = "<!doctype html><body style='margin:0'><input id=field style='position:absolute;box-sizing:border-box;border:0;left:10%;top:200px;width:20%;height:50px'>";
    let url = site(|_| page.to_string(), "").await;
    let mut session = watched_chrome(&url).await;
    for cmd in [
        json!({ "action": "viewport", "width": 400, "height": 800, "mobile": true }),
        json!({ "action": "navigate", "url": url }),
        json!({ "action": "focus", "selector": "#field" }),
    ] {
        session.expect(cmd, &[]).await;
    }
    let mut boxes = Vec::new();
    for cmd in [
        json!({ "action": "press", "key": "Shift" }),
        json!({ "action": "snapshot", "selector": "#field" }),
    ] {
        let (_, actions) = session.act(cmd).await;
        boxes.push(actions[0]["box"].clone());
    }
    // Repaints until a frame of the zoomed-out page comes.
    let repaint =
        "setInterval(() => document.body.style.background = `rgb(${Date.now() % 255},0,0)`, 50); 1";
    session
        .act(json!({ "action": "evaluate", "script": repaint }))
        .await;
    let zoomed_out = async {
        loop {
            let message = session.viewer.next().await.unwrap().unwrap();
            let message: Value =
                serde_json::from_str(message.to_text().unwrap()).unwrap_or_default();
            let scale = message["metadata"]["pageScaleFactor"].as_f64();
            if message["type"] == "frame" && scale.is_some_and(|scale| scale < 0.9) {
                return message["metadata"].clone();
            }
        }
    };
    let frame = tokio::time::timeout(Duration::from_secs(10), zoomed_out)
        .await
        .expect("no frame of the zoomed-out page");
    let of = |value: &Value, key: &str| value[key].as_f64().unwrap();
    let scale = of(&frame, "pageScaleFactor") / of(&frame, "deviceWidth");
    for rect in boxes {
        assert!(
            (of(&rect, "x") * scale - 0.1).abs() < 0.01
                && (of(&rect, "width") * scale - 0.2).abs() < 0.01,
            "{rect} {frame}"
        );
    }
    session.act(json!({ "action": "close" })).await;
}

#[tokio::test]
#[ignore]
async fn e2e_action_event_places_frame_targets_in_the_page() {
    // One frame of another origin drawn at twice its size, one of the same origin.
    let url = site(
        |port| {
            format!(
                "<!doctype html><body style='margin:0'><style>iframe{{position:absolute;border:0;width:200px;height:100px}}</style>
<iframe src='http://localhost:{port}/far' style='left:100px;top:80px;transform:scale(2);transform-origin:0 0'></iframe>
<iframe src='/near' style='left:550px;top:80px'></iframe>
<input id=pw type=password style='position:absolute;left:100px;top:400px;width:200px;height:30px;box-sizing:border-box'>{INPUT_LOG}"
            )
        },
        "<!doctype html><body style='margin:0'><button style='position:absolute;left:20px;top:10px;width:60px;height:25px'></button>
<script>document.querySelector('button').textContent = location.pathname.slice(1)</script>",
    )
    .await;
    let mut session = watched_chrome(&url).await;
    let (snapshot, _) = session.act(json!({ "action": "snapshot" })).await;
    let button = |name: &str| {
        let refs = snapshot["data"]["refs"].as_object().unwrap();
        let found = refs.iter().find(|(_, node)| node["name"] == name);
        format!(
            "@{}",
            found.unwrap_or_else(|| panic!("no {name}: {snapshot}")).0
        )
    };
    let press = json!({ "action": "press", "key": "Shift" });
    let far = Some([140.0, 100.0, 120.0, 50.0]);
    let near = Some([570.0, 90.0, 60.0, 25.0]);
    for (cmd, expected) in [
        (
            json!({ "action": "click", "selector": button("far") }),
            ("click", far),
        ),
        // Focus inside the other origin is seen as its frame.
        (press.clone(), ("key", Some([100.0, 80.0, 400.0, 200.0]))),
        (
            json!({ "action": "hover", "selector": button("far") }),
            ("hover", far),
        ),
        (
            json!({ "action": "click", "selector": button("near") }),
            ("click", near),
        ),
        (press, ("key", near)),
    ] {
        session.expect(cmd, &[expected]).await;
    }

    let sealed = json!({
        "action": "fill", "selector": "#pw", "sealed": true, "value": SECRET,
        "expectOrigin": url.trim_end_matches('/'),
    });
    let pw = ("type", Some([100.0, 400.0, 200.0, 30.0]));
    let actions = session.expect_first(sealed, &[pw]).await;
    assert!(!actions[0].to_string().contains(SECRET));
    session.act(json!({ "action": "close" })).await;
}
