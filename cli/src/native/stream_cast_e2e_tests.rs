//! Fork: e2e check of the paused screencast (stream/cast.rs) in Chrome.
//! Ignored like the other e2e tests.

use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use super::actions::{execute_command, DaemonState};
use super::stream::token::{token_written_for, ws_request};
use crate::test_utils::EnvGuard;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn run(state: &mut DaemonState, mut cmd: Value) -> Value {
    cmd["id"] = json!("1");
    let resp = execute_command(&cmd, state).await;
    assert_eq!(resp["success"], true, "{cmd}: {resp}");
    resp["data"].clone()
}

async fn eval(state: &mut DaemonState, script: &str) {
    run(state, json!({ "action": "evaluate", "script": script })).await;
}

/// Asserts the color in the middle of the last frame that arrives in a second.
async fn expect_last_color(ws: &mut Socket, want: [u8; 3], case: &str) {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut last = String::new();
    while let Ok(Some(Ok(message))) = timeout_at(deadline, ws.next()).await {
        let message: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        if message["type"] == "frame" {
            last = message["data"].as_str().unwrap().to_string();
        }
    }
    assert!(!last.is_empty(), "{case}: no frame");
    let jpeg = base64::engine::general_purpose::STANDARD.decode(last);
    let image = image::load_from_memory(&jpeg.unwrap()).unwrap().to_rgb8();
    let got = image.get_pixel(image.width() / 2, image.height() / 2).0;
    let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 12);
    assert!(close, "{case}: got {got:?}, want {want:?}");
}

/// The images Chrome captures in a second, delivered to a client or not.
async fn captured(state: &DaemonState) -> Vec<String> {
    let mut events = state.browser.as_ref().unwrap().client.subscribe();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut frames = Vec::new();
    while let Ok(Ok(event)) = timeout_at(deadline, events.recv()).await {
        if event.method == "Page.screencastFrame" {
            frames.push(event.params["data"].as_str().unwrap().to_string());
        }
    }
    frames
}

#[tokio::test]
#[ignore]
async fn e2e_stream_cast_keeps_the_last_change_and_stops_without_clients() {
    let env = EnvGuard::new(&["AGENT_BROWSER_SOCKET_DIR"]);
    let dir = std::env::temp_dir().join(format!("ab-stream-cast-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    env.set("AGENT_BROWSER_SOCKET_DIR", dir.to_str().unwrap());
    let mut state = DaemonState::new();
    let stream = run(&mut state, json!({ "action": "stream_enable", "port": 0 })).await;
    let port = stream["port"].as_u64().unwrap();
    let token = token_written_for(port);
    let request = || ws_request(port as u16, "/?maxFps=5", Some(&token));
    let page = json!({ "action": "navigate", "url": "data:text/html,<body>" });
    run(&mut state, page).await;
    let (mut ws, _) = connect_async(request()).await.unwrap();
    expect_last_color(&mut ws, [255, 255, 255], "blank page").await;

    // The second change lands before, during, and after the 200 ms pause that
    // the first one causes.
    for (round, gap) in [0, 5, 20, 60, 150, 190, 230].into_iter().enumerate() {
        let want = [40 * round as u8, 200 - 25 * round as u8, 120];
        let [r, g, b] = want;
        let script = format!(
            "document.body.style.background = 'black';
             setTimeout(() => document.body.style.background = 'rgb({r},{g},{b})', {gap}); 0"
        );
        eval(&mut state, &script).await;
        expect_last_color(&mut ws, want, &format!("gap {gap}")).await;
    }

    let animate = "window.i = 0; window.t = setInterval(() =>
        document.body.style.background = `hsl(${i++ * 7 % 360},80%,50%)`, 16); 0";
    eval(&mut state, animate).await;
    let capped = captured(&state).await.len();
    let start = json!({ "id": "1", "action": "screencast_start" });
    let refused = execute_command(&start, &mut state).await;
    assert_eq!(refused["error"], "Screencast already active");
    let uncap = json!({ "type": "config", "maxFps": 0 }).to_string();
    ws.send(uncap.into()).await.unwrap();
    let uncapped = captured(&state).await.len();
    assert!(capped > 1 && capped * 2 < uncapped, "{capped}, {uncapped}");
    ws.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(captured(&state).await.len(), 0, "nobody is watching");

    let still = "clearInterval(t); document.body.style.background = 'rgb(20,90,200)'; 0";
    eval(&mut state, still).await;
    let (mut ws, _) = connect_async(request()).await.unwrap();
    expect_last_color(&mut ws, [20, 90, 200], "reconnected to a still page").await;

    // The stream ends an explicit screencast that nobody watches, and the next
    // client is paced again. One started next to a client keeps its format.
    ws.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let start = json!({ "action": "screencast_start", "format": "png" });
    run(&mut state, start.clone()).await;
    let (_ws, _) = connect_async(request()).await.unwrap();
    eval(&mut state, animate).await;
    let paced = captured(&state).await.len();
    assert!(paced > 1 && paced * 2 < uncapped, "{paced}, {uncapped}");
    run(&mut state, json!({ "action": "screencast_stop" })).await;
    assert_eq!(captured(&state).await.len(), 0, "explicitly stopped");
    run(&mut state, start).await;
    let explicit = captured(&state).await;
    assert!(explicit.len() > capped * 2, "paused: {}", explicit.len());
    assert!(explicit.iter().all(|image| image.starts_with("iVBOR")));
    run(&mut state, json!({ "action": "close" })).await;
    let _ = std::fs::remove_dir_all(&dir);
}
