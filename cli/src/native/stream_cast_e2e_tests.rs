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

/// The bytes and the image of the last frame that arrives in a second.
async fn last_frame(ws: &mut Socket, case: &str) -> (usize, image::RgbImage) {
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
    let jpeg = jpeg.unwrap();
    let image = image::load_from_memory(&jpeg).unwrap();
    (jpeg.len(), image.to_rgb8())
}

/// Asserts the color in the middle of the last frame that arrives in a second.
async fn expect_last_color(ws: &mut Socket, want: [u8; 3], case: &str) {
    let (_, image) = last_frame(ws, case).await;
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

fn socket_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("ab-stream-cast-{}", std::process::id()))
}

/// Opens a blank page and returns the port and the token of its stream.
async fn serve(state: &mut DaemonState, env: &EnvGuard<'_>) -> (u16, String) {
    std::fs::create_dir_all(socket_dir()).unwrap();
    env.set("AGENT_BROWSER_SOCKET_DIR", socket_dir().to_str().unwrap());
    let stream = run(state, json!({ "action": "stream_enable", "port": 0 })).await;
    let page = json!({ "action": "navigate", "url": "data:text/html,<body>" });
    run(state, page).await;
    let port = stream["port"].as_u64().unwrap();
    (port as u16, token_written_for(port))
}

async fn connect((port, token): &(u16, String), path: &str) -> Socket {
    let request = ws_request(*port, path, Some(token));
    connect_async(request).await.unwrap().0
}

#[tokio::test]
#[ignore]
async fn e2e_stream_cast_keeps_the_last_change_and_stops_without_clients() {
    let env = EnvGuard::new(&["AGENT_BROWSER_SOCKET_DIR"]);
    let mut state = DaemonState::new();
    let server = serve(&mut state, &env).await;
    let mut ws = connect(&server, "/?maxFps=5").await;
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
    let mut ws = connect(&server, "/?maxFps=5").await;
    expect_last_color(&mut ws, [20, 90, 200], "reconnected to a still page").await;

    // The stream ends an explicit screencast that nobody watches. The next client
    // is paced again, and a late stop does not end the capture that feeds it.
    ws.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let start = json!({ "action": "screencast_start", "format": "png" });
    run(&mut state, start).await;
    let _ws = connect(&server, "/?maxFps=5").await;
    eval(&mut state, animate).await;
    let paced = captured(&state).await.len();
    assert!(paced > 1 && paced * 2 < uncapped, "{paced}, {uncapped}");
    let stop = json!({ "id": "1", "action": "screencast_stop" });
    let refused = execute_command(&stop, &mut state).await;
    assert_eq!(refused["error"], "No screencast active");
    let still_paced = captured(&state).await.len();
    assert!(still_paced > 1, "the stop ended the capture of the stream");
    run(&mut state, json!({ "action": "close" })).await;
    let _ = std::fs::remove_dir_all(socket_dir());
}

#[tokio::test]
#[ignore]
async fn e2e_stream_cast_encodes_for_the_most_demanding_client() {
    let env = EnvGuard::new(&["AGENT_BROWSER_SOCKET_DIR"]);
    let mut state = DaemonState::new();
    let server = serve(&mut state, &env).await;
    let busy = "document.body.innerHTML = Array.from({ length: 3000 }, (_, i) =>
        `<b style='color:hsl(${i * 47 % 360},90%,50%)'>${i * 7919} </b>`).join(''); 0";
    let is_small = |image: &image::RgbImage| image.width() <= 320 && image.height() <= 180;

    for rate in ["", "&maxFps=5"] {
        eval(&mut state, busy).await;
        let small = format!("/?maxWidth=320&maxHeight=180{rate}");
        let mut ws = connect(&server, &small).await;
        assert!(is_small(&last_frame(&mut ws, "alone").await.1), "{rate}");

        // The page stays still, so only the new encoding can bring these frames.
        let mut other = connect(&server, "/").await;
        let (full, image) = last_frame(&mut other, "second client").await;
        assert!(!is_small(&image), "{rate}: lowered by another client");
        assert!(!is_small(&last_frame(&mut ws, "joined").await.1), "{rate}");
        other.close(None).await.unwrap();
        assert!(is_small(&last_frame(&mut ws, "left").await.1), "{rate}");

        let config =
            json!({ "type": "config", "quality": 10, "maxWidth": null, "maxHeight": null });
        ws.send(config.to_string().into()).await.unwrap();
        let (low, image) = last_frame(&mut ws, "low quality").await;
        assert!(!is_small(&image) && low * 2 < full, "{rate}: {low}, {full}");

        // Changes that arrive while a start waits for its first frame.
        for width in [500, 600, 700] {
            let config = json!({ "type": "config", "maxWidth": width });
            ws.send(config.to_string().into()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
        let (_, image) = last_frame(&mut ws, "burst").await;
        assert_eq!(image.width(), 700, "{rate}: the last change was lost");

        // A change on the page while the encoding changes too.
        let config = json!({ "type": "config", "quality": null, "maxWidth": 320 });
        ws.send(config.to_string().into()).await.unwrap();
        let change = "document.body.innerHTML = '';
            document.body.style.background = 'rgb(20,90,200)'; 0";
        eval(&mut state, change).await;
        expect_last_color(&mut ws, [20, 90, 200], "changed with the encoding").await;
        ws.close(None).await.unwrap();
    }
    run(&mut state, json!({ "action": "close" })).await;
    let _ = std::fs::remove_dir_all(socket_dir());
}
