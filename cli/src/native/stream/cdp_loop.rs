use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::{broadcast, watch, Mutex, RwLock};

use crate::native::cdp::client::CdpClient;
use crate::native::cdp::types::{session_matches, CdpEvent, ExceptionThrownEvent};
use crate::native::network;

use super::cast::{end_capture, CastDemands, Pacer};
use super::timestamp_ms;

/// Capture time of a screencast frame, in epoch milliseconds.
///
/// CDP sends `Network.TimeSinceEpoch`, a float in seconds; reading it as an
/// integer yields 0 for every frame. Milliseconds match this protocol's other
/// timestamps.
fn frame_timestamp_ms(meta: Option<&Value>) -> u64 {
    meta.and_then(|m| m.get("timestamp"))
        .and_then(|v| v.as_f64())
        .filter(|s| *s > 0.0)
        .map(|s| (s * 1000.0) as u64)
        .unwrap_or(0)
}

fn main_frame_id(frame_tree: &Value) -> Option<String> {
    frame_tree
        .get("frameTree")
        .and_then(|tree| tree.get("frame"))
        .and_then(|frame| frame.get("id"))
        .and_then(Value::as_str)
        .map(String::from)
}

async fn seed_main_frame_id(
    client: Arc<CdpClient>,
    session_id: Option<String>,
    delay: std::time::Duration,
    enabled: bool,
) -> Option<String> {
    if !enabled {
        std::future::pending::<()>().await;
    }
    tokio::time::sleep(delay).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        client.send_command_no_params("Page.getFrameTree", session_id.as_deref()),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .and_then(|tree| main_frame_id(&tree))
}

async fn publish_url(
    frame_tx: &broadcast::Sender<String>,
    last_tabs: &RwLock<Vec<Value>>,
    cdp_session_id: &RwLock<Option<String>>,
    event_session_id: Option<&str>,
    url: &str,
) {
    let active_session = cdp_session_id.read().await;
    if !session_matches(active_session.as_deref(), event_session_id) {
        return;
    }
    // Fork: neither the message nor the cached tab carries a sealed value.
    let url = crate::native::sealed::redact_str(url);
    {
        let mut tabs = last_tabs.write().await;
        for tab in tabs.iter_mut() {
            if tab.get("active").and_then(Value::as_bool).unwrap_or(false) {
                if let Some(tab) = tab.as_object_mut() {
                    tab.insert("url".to_string(), json!(url));
                }
            }
        }
    }
    let message = json!({
        "type": "url",
        "url": url,
        "timestamp": timestamp_ms(),
    });
    let _ = frame_tx.send(message.to_string());
}

struct CarriedEvents {
    client: Arc<CdpClient>,
    receiver: broadcast::Receiver<CdpEvent>,
    queued: VecDeque<CdpEvent>,
}

/// Frames queued while stopping belong to the old screencast. Discard them
/// after the stop attempt while retaining navigation and runtime events that
/// must survive the restart.
pub(super) fn preserve_queued_non_frame_events(
    receiver: &mut broadcast::Receiver<CdpEvent>,
    queued: &mut VecDeque<CdpEvent>,
) {
    loop {
        match receiver.try_recv() {
            Ok(event) if event.method != "Page.screencastFrame" => queued.push_back(event),
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                break
            }
        }
    }
}

/// Subscribes to the active page's CDP events and broadcasts stream updates.
///
/// Frames use `frame_watch` so the latest value wins. Other messages stay on
/// the ordered `frame_tx` channel. URL updates follow only the active main
/// frame. Chrome also includes History API and fragment navigation.
#[allow(clippy::too_many_arguments)]
pub(super) async fn cdp_event_loop(
    frame_tx: broadcast::Sender<String>,
    frame_watch: watch::Sender<Option<Arc<super::StreamFrame>>>,
    screencast_config: Arc<super::ScreencastConfig>,
    client_slot: Arc<RwLock<Option<Arc<CdpClient>>>>,
    client_notify: Arc<tokio::sync::Notify>,
    screencasting: Arc<Mutex<bool>>,
    client_count: Arc<Mutex<usize>>,
    cast: Arc<CastDemands>,
    cdp_session_id: Arc<RwLock<Option<String>>>,
    viewport_width: Arc<Mutex<u32>>,
    viewport_height: Arc<Mutex<u32>>,
    last_tabs: Arc<RwLock<Vec<Value>>>,
    last_engine: Arc<RwLock<String>>,
    recording: Arc<Mutex<bool>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    // CDP broadcasts are not replayed to new subscribers. Preserve the receiver
    // while restarting a screencast on the same client so navigation events
    // emitted during the restart remain queued for the rebound session.
    let mut carried_events: Option<CarriedEvents> = None;
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let session_id = cdp_session_id.read().await.clone();
                    if let Some(ref client) = *client_slot.read().await {
                        end_capture(client, session_id.as_deref(), &screencasting, &cast, false).await;
                    }
                    return;
                }
            }
            _ = client_notify.notified() => {}
        }

        let count = *client_count.lock().await;
        let guard = client_slot.read().await;

        if count > 0 {
            if let Some(ref client) = *guard {
                let (mut event_rx, mut queued_events) = match carried_events.take() {
                    Some(carried) if Arc::ptr_eq(&carried.client, client) => {
                        (carried.receiver, carried.queued)
                    }
                    _ => (client.subscribe(), VecDeque::new()),
                };
                let client_arc = Arc::clone(client);
                drop(guard);

                let session_id = cdp_session_id.read().await.clone();

                let vw = *viewport_width.lock().await;
                let vh = *viewport_height.lock().await;

                let eng = last_engine.read().await.clone();
                let supports_screencast =
                    crate::native::actions::engine_has_chrome_extensions(&eng);
                let supports_same_document_navigation = true;

                let cast_params = cast.params(&screencast_config, vw, vh);
                let mut pacer = Pacer::new(
                    Arc::clone(&client_arc),
                    session_id.clone(),
                    cast_params,
                    Arc::clone(&cast),
                );
                // An explicit screencast may run. The clients get its frames only
                // from an engine that this loop does not capture.
                if supports_screencast {
                    let session_id = session_id.as_deref();
                    end_capture(&client_arc, session_id, &screencasting, &cast, true).await;
                    preserve_queued_non_frame_events(&mut event_rx, &mut queued_events);
                    pacer.resume(&mut event_rx, &mut queued_events).await;
                } else {
                    // The tab can change after the last pass looked at it.
                    let explicit = cast.explicit.lock().await.clone();
                    if explicit.is_some() && explicit != session_id {
                        end_capture(&client_arc, None, &screencasting, &cast, false).await;
                    }
                }

                let rec = *recording.lock().await;
                let sc = *screencasting.lock().await;
                let status = json!({
                    "type": "status",
                    "connected": true,
                    "screencasting": sc,
                    "viewportWidth": vw,
                    "viewportHeight": vh,
                    "engine": eng,
                    "recording": rec,
                });
                let _ = frame_tx.send(status.to_string());

                // On a task of its own: a future of this loop stops while an arm
                // below runs. Stopped with the send lock of the client in hand,
                // it would block an arm that sends, and every other command.
                let mut frame_tree_seed = tokio::task::JoinSet::new();
                frame_tree_seed.spawn(seed_main_frame_id(
                    Arc::clone(&client_arc),
                    session_id.clone(),
                    std::time::Duration::ZERO,
                    supports_same_document_navigation,
                ));
                let mut seed_in_flight = supports_same_document_navigation;
                let mut active_main_frame_id = None;
                let mut pending_same_document = VecDeque::<(Option<String>, String, String)>::new();
                let mut demand = (count, cast.fps());

                loop {
                    tokio::select! {
                        biased;

                        Some(seeded) = frame_tree_seed.join_next() => {
                            seed_in_flight = false;
                            let seeded_frame_id = seeded.ok().flatten();
                            if active_main_frame_id.is_none() {
                                active_main_frame_id = seeded_frame_id;
                            }
                            if let Some(main_frame_id) = active_main_frame_id.as_deref() {
                                for (event_session_id, frame_id, url) in
                                    pending_same_document.drain(..)
                                {
                                    if frame_id == main_frame_id {
                                        publish_url(
                                            &frame_tx,
                                            &last_tabs,
                                            &cdp_session_id,
                                            event_session_id.as_deref(),
                                            &url,
                                        )
                                        .await;
                                    }
                                }
                            } else if !pending_same_document.is_empty() {
                                frame_tree_seed.spawn(seed_main_frame_id(
                                    Arc::clone(&client_arc),
                                    session_id.clone(),
                                    std::time::Duration::from_millis(250),
                                    true,
                                ));
                                seed_in_flight = true;
                            }
                        }
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                end_capture(&client_arc, session_id.as_deref(), &screencasting, &cast, false).await;
                                return;
                            }
                        }
                        _ = client_notify.notified() => {
                            let count = *client_count.lock().await;
                            let new_session_id = cdp_session_id.read().await.clone();
                            if count == 0 {
                                // The next client must not be seeded with the
                                // page as this one left it.
                                frame_watch.send_replace(None);
                                end_capture(&client_arc, session_id.as_deref(), &screencasting, &cast, false).await;
                                break;
                            }
                            let client_changed = {
                                let guard = client_slot.read().await;
                                let same = guard
                                    .as_ref()
                                    .is_some_and(|c| Arc::ptr_eq(c, &client_arc));
                                !same
                            };
                            let session_changed = new_session_id != session_id;
                            let new_vw = *viewport_width.lock().await;
                            let new_vh = *viewport_height.lock().await;
                            let viewport_changed = new_vw != vw || new_vh != vh;
                            if client_changed || session_changed || viewport_changed {
                                // The watch retains its latest value across CDP
                                // restarts. Invalidate it before stopping so a
                                // client cannot receive a frame from the old
                                // tab or viewport while the new cast starts.
                                frame_watch.send_replace(None);
                                // An explicit one has a size of its own.
                                if supports_screencast || client_changed || session_changed {
                                    end_capture(&client_arc, session_id.as_deref(), &screencasting, &cast, false).await;
                                }
                                if !client_changed {
                                    // The next pass drops the frames of the old capture.
                                    carried_events = Some(CarriedEvents {
                                        client: Arc::clone(&client_arc),
                                        receiver: event_rx,
                                        queued: queued_events,
                                    });
                                }
                                client_notify.notify_one();
                                break;
                            }
                            // Every command notifies, so only a change ends a pause.
                            let new_demand = (count, cast.fps());
                            if std::mem::replace(&mut demand, new_demand) != new_demand {
                                pacer.hurry();
                            }
                            pacer.update(cast.params(&screencast_config, vw, vh));
                        }
                        _ = pacer.due() => pacer.resume(&mut event_rx, &mut queued_events).await,
                        event = async {
                            match queued_events.pop_front() {
                                Some(event) => Ok(event),
                                None => event_rx.recv().await,
                            }
                        } => {
                            match event {
                                Ok(evt) => {
                                    if evt.method == "Page.frameNavigated" {
                                        if let Some(frame) = evt.params.get("frame") {
                                            let is_main = frame
                                                .get("parentId")
                                                .and_then(|v| v.as_str())
                                                .is_none_or(|s| s.is_empty());
                                            let is_active_session = session_matches(
                                                session_id.as_deref(),
                                                evt.session_id.as_deref(),
                                            );
                                            if is_main && is_active_session {
                                                pending_same_document.clear();
                                                pacer.hurry();
                                                active_main_frame_id = frame
                                                    .get("id")
                                                    .and_then(Value::as_str)
                                                    .map(String::from);
                                                let part = |key| frame.get(key).and_then(Value::as_str);
                                                if let Some(url) = part("url") {
                                                    // CDP keeps the fragment apart from `url`.
                                                    let fragment = part("urlFragment").unwrap_or("");
                                                    publish_url(
                                                        &frame_tx,
                                                        &last_tabs,
                                                        &cdp_session_id,
                                                        evt.session_id.as_deref(),
                                                        &format!("{url}{fragment}"),
                                                    )
                                                    .await;
                                                }
                                            }
                                        }
                                    } else if evt.method == "Page.navigatedWithinDocument" {
                                        let is_active_session = supports_same_document_navigation
                                            && session_matches(
                                                session_id.as_deref(),
                                                evt.session_id.as_deref(),
                                            );
                                        if is_active_session {
                                            if let (Some(frame_id), Some(url)) = (
                                                evt.params.get("frameId").and_then(Value::as_str),
                                                evt.params.get("url").and_then(Value::as_str),
                                            ) {
                                                if active_main_frame_id.is_none() {
                                                    if pending_same_document.len() == 64 {
                                                        pending_same_document.pop_front();
                                                    }
                                                    pending_same_document
                                                        .push_back((
                                                            evt.session_id.clone(),
                                                            frame_id.to_string(),
                                                            url.to_string(),
                                                        ));
                                                    if !seed_in_flight {
                                                        frame_tree_seed.spawn(seed_main_frame_id(
                                                            Arc::clone(&client_arc),
                                                            session_id.clone(),
                                                            std::time::Duration::ZERO,
                                                            true,
                                                        ));
                                                        seed_in_flight = true;
                                                    }
                                                } else if Some(frame_id)
                                                    == active_main_frame_id.as_deref()
                                                {
                                                    publish_url(
                                                        &frame_tx,
                                                        &last_tabs,
                                                        &cdp_session_id,
                                                        evt.session_id.as_deref(),
                                                        url,
                                                    )
                                                    .await;
                                                }
                                            }
                                        }
                                    } else if evt.method == "Page.screencastFrame" {
                                        let matches_loop_session = session_matches(
                                            session_id.as_deref(),
                                            evt.session_id.as_deref(),
                                        );
                                        let matches_bound_session = {
                                            let active_session = cdp_session_id.read().await;
                                            session_matches(
                                                active_session.as_deref(),
                                                evt.session_id.as_deref(),
                                            )
                                        };
                                        if !matches_loop_session || !matches_bound_session {
                                            continue;
                                        }
                                        let cast_id = evt.params.get("sessionId").and_then(|v| v.as_i64());
                                        if let Some(sid) = cast_id {
                                            let _ = client_arc.send_command(
                                                "Page.screencastFrameAck",
                                                Some(json!({ "sessionId": sid })),
                                                evt.session_id.as_deref(),
                                            ).await;
                                        }

                                        if let Some(data) = evt.params.get("data").and_then(|v| v.as_str()) {
                                            // Chrome can send the last frame of an explicit png
                                            // screencast after it answers the stop.
                                            if supports_screencast && data.starts_with("iVBOR") {
                                                continue;
                                            }
                                            let meta = evt.params.get("metadata");
                                            let seq = super::next_frame_seq();
                                            let positive_finite = |key: &str, fallback: f64| {
                                                meta.and_then(|m| m.get(key))
                                                    .and_then(|v| v.as_f64())
                                                    .filter(|v| v.is_finite() && *v > 0.0)
                                                    .unwrap_or(fallback)
                                            };
                                            let non_neg_finite = |key: &str| {
                                                meta.and_then(|m| m.get(key))
                                                    .and_then(|v| v.as_f64())
                                                    .filter(|v| v.is_finite() && *v >= 0.0)
                                                    .unwrap_or(0.0)
                                            };
                                            let msg = json!({
                                                "type": "frame",
                                                "seq": seq,
                                                "data": data,
                                                "metadata": {
                                                    "offsetTop": non_neg_finite("offsetTop"),
                                                    "pageScaleFactor": positive_finite("pageScaleFactor", 1.0),
                                                    "deviceWidth": positive_finite("deviceWidth", vw as f64),
                                                    "deviceHeight": positive_finite("deviceHeight", vh as f64),
                                                    "scrollOffsetX": meta.and_then(|m| m.get("scrollOffsetX")).and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(0.0),
                                                    "scrollOffsetY": meta.and_then(|m| m.get("scrollOffsetY")).and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(0.0),
                                                    "timestamp": frame_timestamp_ms(meta),
                                                }
                                            });

                                            // The session or viewport can change while the
                                            // frame acknowledgement is in flight. Hold the
                                            // shared state guards through publication so the
                                            // corresponding setter cannot clear the cache and
                                            // then have this old frame repopulate it.
                                            let active_client = client_slot.read().await;
                                            let same_client = active_client
                                                .as_ref()
                                                .is_some_and(|client| Arc::ptr_eq(client, &client_arc));
                                            let active_session = cdp_session_id.read().await;
                                            let active_vw = viewport_width.lock().await;
                                            let active_vh = viewport_height.lock().await;
                                            let frame_is_current = same_client
                                                && session_matches(
                                                    active_session.as_deref(),
                                                    evt.session_id.as_deref(),
                                                )
                                                && *active_vw == vw
                                                && *active_vh == vh;
                                            if !frame_is_current {
                                                continue;
                                            }
                                            frame_watch.send_replace(Some(Arc::new(
                                                super::StreamFrame {
                                                    seq: Some(seq),
                                                    json: msg.to_string(),
                                                },
                                            )));
                                            drop((active_vh, active_vw, active_session, active_client));
                                            pacer.after_frame(data, cast_id).await;
                                        }
                                    } else if evt.method == "Runtime.consoleAPICalled" {
                                        let level = evt.params.get("type")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("log");
                                        let raw_args = evt.params.get("args")
                                            .and_then(|v| v.as_array())
                                            .cloned()
                                            .unwrap_or_default();
                                        let text = network::format_console_args(&raw_args);
                                        if !text.is_empty() {
                                            let mut msg = json!({
                                                "type": "console",
                                                "level": level,
                                                "text": text,
                                                "timestamp": timestamp_ms(),
                                            });
                                            if !raw_args.is_empty() {
                                                msg.as_object_mut().unwrap().insert(
                                                    "args".to_string(),
                                                    Value::Array(raw_args),
                                                );
                                            }
                                            let _ = frame_tx.send(msg.to_string());
                                        }
                                    } else if evt.method == "Runtime.exceptionThrown" {
                                        if let Ok(event) = serde_json::from_value::<
                                            ExceptionThrownEvent,
                                        >(evt.params.clone())
                                        {
                                            let error = event.page_error();
                                            let msg = super::page_error_message(
                                                error.text, error.url, error.line, error.column,
                                            );
                                            let _ = frame_tx.send(msg.to_string());
                                        }
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    }
                }
            } else {
                carried_events = None;
                drop(guard);
            }
        } else {
            carried_events = None;
            // Not held while Chrome answers: closing the browser needs the slot.
            let client = guard.clone();
            drop(guard);
            if let Some(client) = client {
                let session_id = cdp_session_id.read().await.clone();
                end_capture(&client, session_id.as_deref(), &screencasting, &cast, false).await;
            } else {
                *screencasting.lock().await = false;
                *cast.explicit.lock().await = None;
            }
        }
    }
}

pub async fn start_screencast(
    client: &CdpClient,
    session_id: &str,
    format: &str,
    quality: i32,
    max_width: i32,
    max_height: i32,
) -> Result<(), String> {
    client
        .send_command(
            "Page.startScreencast",
            Some(json!({
                "format": format,
                "quality": quality,
                "maxWidth": max_width,
                "maxHeight": max_height,
                "everyNthFrame": 1,
            })),
            Some(session_id),
        )
        .await?;
    Ok(())
}

pub async fn stop_screencast(client: &CdpClient, session_id: &str) -> Result<(), String> {
    client
        .send_command_no_params("Page.stopScreencast", Some(session_id))
        .await?;
    Ok(())
}

pub async fn ack_screencast_frame(
    client: &CdpClient,
    session_id: &str,
    screencast_session_id: i64,
) -> Result<(), String> {
    client
        .send_command(
            "Page.screencastFrameAck",
            Some(json!({ "sessionId": screencast_session_id })),
            Some(session_id),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::websocket::ClientConfig;
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;

    async fn mock_cdp_with_seed_delay(
        main_frame_id: &str,
        seed_delay: std::time::Duration,
    ) -> (
        Arc<CdpClient>,
        mpsc::UnboundedSender<Value>,
        Arc<Mutex<Vec<String>>>,
    ) {
        mock_cdp_with_rebind_events(main_frame_id, seed_delay, 0).await
    }

    async fn mock_cdp_with_rebind_events(
        main_frame_id: &str,
        seed_delay: std::time::Duration,
        events_on_next_stop: usize,
    ) -> (
        Arc<CdpClient>,
        mpsc::UnboundedSender<Value>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "ws://127.0.0.1:{}/devtools/browser/mock",
            listener.local_addr().unwrap().port()
        );
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Value>();
        let methods = Arc::new(Mutex::new(Vec::new()));
        let recorded = methods.clone();
        let frame_id = main_frame_id.to_string();

        tokio::spawn(async move {
            let mut events_on_next_stop = events_on_next_stop;
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();

            loop {
                tokio::select! {
                    message = rx.next() => {
                        let Some(Ok(Message::Text(text))) = message else {
                            break;
                        };
                        let command: Value = serde_json::from_str(&text).unwrap();
                        let id = command["id"].as_u64().unwrap();
                        let method = command["method"].as_str().unwrap();
                        recorded.lock().await.push(method.to_string());
                        if method.ends_with("Screencast") {
                            let cast = format!("{method} {}", command["sessionId"]);
                            recorded.lock().await.push(cast);
                        }
                        let result = if method == "Page.getFrameTree" {
                            let delay = tokio::time::sleep(seed_delay);
                            tokio::pin!(delay);
                            loop {
                                tokio::select! {
                                    _ = &mut delay => break,
                                    event = event_rx.recv() => {
                                        let Some(event) = event else {
                                            break;
                                        };
                                        tx.send(Message::Text(event.to_string())).await.unwrap();
                                    }
                                }
                            }
                            json!({ "frameTree": { "frame": { "id": frame_id } } })
                        } else if method == "Page.stopScreencast" && events_on_next_stop > 0 {
                            let event_count = std::mem::take(&mut events_on_next_stop);
                            for _ in 0..event_count {
                                let event = tokio::time::timeout(
                                    std::time::Duration::from_secs(5),
                                    event_rx.recv(),
                                )
                                .await
                                .expect("test should inject an event while screencast stops")
                                .expect("test event channel should stay open");
                                tx.send(Message::Text(event.to_string())).await.unwrap();
                            }
                            json!({})
                        } else {
                            json!({})
                        };
                        let mut reply = json!({ "id": id, "result": result });
                        if command["sessionId"] == "S-REFUSED" {
                            reply = json!({ "id": id, "error": { "code": -32000, "message": "" } });
                        }
                        tx.send(Message::Text(reply.to_string())).await.unwrap();
                    }
                    event = event_rx.recv() => {
                        let Some(event) = event else {
                            break;
                        };
                        tx.send(Message::Text(event.to_string())).await.unwrap();
                    }
                }
            }
        });

        let client = Arc::new(CdpClient::connect(&url).await.unwrap());
        (client, event_tx, methods)
    }

    async fn mock_cdp(
        main_frame_id: &str,
    ) -> (
        Arc<CdpClient>,
        mpsc::UnboundedSender<Value>,
        Arc<Mutex<Vec<String>>>,
    ) {
        mock_cdp_with_seed_delay(main_frame_id, std::time::Duration::ZERO).await
    }

    async fn mock_cdp_with_first_seed_timeout(
        main_frame_id: &str,
    ) -> (
        Arc<CdpClient>,
        mpsc::UnboundedSender<Value>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "ws://127.0.0.1:{}/devtools/browser/retry",
            listener.local_addr().unwrap().port()
        );
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Value>();
        let methods = Arc::new(Mutex::new(Vec::new()));
        let recorded = methods.clone();
        let frame_id = main_frame_id.to_string();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();
            let mut frame_tree_requests = 0;

            loop {
                tokio::select! {
                    message = rx.next() => {
                        let Some(Ok(Message::Text(text))) = message else {
                            break;
                        };
                        let command: Value = serde_json::from_str(&text).unwrap();
                        let id = command["id"].as_u64().unwrap();
                        let method = command["method"].as_str().unwrap();
                        recorded.lock().await.push(method.to_string());
                        if method == "Page.getFrameTree" {
                            frame_tree_requests += 1;
                            if frame_tree_requests == 1 {
                                continue;
                            }
                            tx.send(Message::Text(json!({
                                "id": id,
                                "result": { "frameTree": { "frame": { "id": frame_id } } }
                            }).to_string()))
                            .await
                            .unwrap();
                        } else {
                            tx.send(Message::Text(json!({ "id": id, "result": {} }).to_string()))
                                .await
                                .unwrap();
                        }
                    }
                    event = event_rx.recv() => {
                        let Some(event) = event else {
                            break;
                        };
                        tx.send(Message::Text(event.to_string())).await.unwrap();
                    }
                }
            }
        });

        let client = Arc::new(CdpClient::connect(&url).await.unwrap());
        (client, event_tx, methods)
    }

    async fn silent_frame_tree_cdp() -> Arc<CdpClient> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "ws://127.0.0.1:{}/devtools/browser/silent",
            listener.local_addr().unwrap().port()
        );
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut tx, mut rx) = ws.split();
            while let Some(Ok(message)) = rx.next().await {
                match message {
                    Message::Text(text) => {
                        let command: Value = serde_json::from_str(&text).unwrap();
                        let method = command["method"].as_str().unwrap();
                        if method != "Page.getFrameTree" {
                            let id = command["id"].as_u64().unwrap();
                            tx.send(Message::Text(json!({ "id": id, "result": {} }).to_string()))
                                .await
                                .unwrap();
                        }
                    }
                    Message::Ping(payload) => {
                        tx.send(Message::Pong(payload)).await.unwrap();
                    }
                    _ => {}
                }
            }
        });
        Arc::new(CdpClient::connect(&url).await.unwrap())
    }

    struct LoopHarness {
        events: mpsc::UnboundedSender<Value>,
        messages: broadcast::Receiver<String>,
        frames: watch::Receiver<Option<Arc<super::super::StreamFrame>>>,
        last_tabs: Arc<RwLock<Vec<Value>>>,
        cdp_session_id: Arc<RwLock<Option<String>>>,
        viewport_width: Arc<Mutex<u32>>,
        client_notify: Arc<tokio::sync::Notify>,
        client_count: Arc<Mutex<usize>>,
        cast: Arc<CastDemands>,
        screencasting: Arc<Mutex<bool>>,
        shutdown: watch::Sender<bool>,
        task: tokio::task::JoinHandle<()>,
        methods: Arc<Mutex<Vec<String>>>,
    }

    async fn start_loop_with_seed_delay(
        active_session: Option<&str>,
        main_frame_id: &str,
        seed_delay: std::time::Duration,
    ) -> LoopHarness {
        let (client, events, methods) = mock_cdp_with_seed_delay(main_frame_id, seed_delay).await;
        start_loop_with_client(active_session, client, events, methods).await
    }

    async fn start_loop_with_client(
        active_session: Option<&str>,
        client: Arc<CdpClient>,
        events: mpsc::UnboundedSender<Value>,
        methods: Arc<Mutex<Vec<String>>>,
    ) -> LoopHarness {
        start_loop_with_client_and_engine(active_session, client, events, methods, "chrome").await
    }

    async fn start_loop_with_client_and_engine(
        active_session: Option<&str>,
        client: Arc<CdpClient>,
        events: mpsc::UnboundedSender<Value>,
        methods: Arc<Mutex<Vec<String>>>,
        engine: &str,
    ) -> LoopHarness {
        let (frame_tx, messages) = broadcast::channel(64);
        let (frame_watch, frames) = watch::channel(None);
        let client_slot = Arc::new(RwLock::new(Some(client)));
        let client_notify = Arc::new(tokio::sync::Notify::new());
        let client_count = Arc::new(Mutex::new(1));
        let cast = Arc::new(CastDemands::default());
        let screencasting = Arc::new(Mutex::new(false));
        let cdp_session_id = Arc::new(RwLock::new(active_session.map(String::from)));
        let viewport_width = Arc::new(Mutex::new(1280));
        let last_tabs = Arc::new(RwLock::new(vec![
            json!({ "tabId": "t1", "url": "https://active.test/", "active": true }),
            json!({ "tabId": "t2", "url": "https://background.test/", "active": false }),
        ]));
        let (shutdown, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(cdp_event_loop(
            frame_tx,
            frame_watch,
            Arc::new(super::super::ScreencastConfig::default()),
            client_slot,
            client_notify.clone(),
            screencasting.clone(),
            client_count.clone(),
            cast.clone(),
            cdp_session_id.clone(),
            viewport_width.clone(),
            Arc::new(Mutex::new(720)),
            last_tabs.clone(),
            Arc::new(RwLock::new(engine.to_string())),
            Arc::new(Mutex::new(false)),
            shutdown_rx,
        ));
        client_notify.notify_one();

        LoopHarness {
            events,
            messages,
            frames,
            last_tabs,
            cdp_session_id,
            viewport_width,
            client_notify,
            client_count,
            cast,
            screencasting,
            shutdown,
            task,
            methods,
        }
    }

    async fn start_loop(active_session: Option<&str>, main_frame_id: &str) -> LoopHarness {
        start_loop_with_seed_delay(active_session, main_frame_id, std::time::Duration::ZERO).await
    }

    async fn next_message_of_type(messages: &mut broadcast::Receiver<String>, kind: &str) -> Value {
        loop {
            let text = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
                .await
                .expect("timed out waiting for stream message")
                .expect("stream channel closed");
            let message: Value = serde_json::from_str(&text).unwrap();
            if message["type"] == kind {
                return message;
            }
        }
    }

    async fn expect_no_url(messages: &mut broadcast::Receiver<String>) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(250);
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let result = tokio::time::timeout(remaining, messages.recv()).await;
            let Ok(Ok(text)) = result else {
                return;
            };
            let message: Value = serde_json::from_str(&text).unwrap();
            assert_ne!(message["type"], "url", "unexpected URL message: {message}");
        }
    }

    async fn stop_loop(harness: LoopHarness) {
        let _ = harness.shutdown.send(true);
        harness.task.await.unwrap();
    }

    async fn wait_for_method(methods: &Mutex<Vec<String>>, expected: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if methods.lock().await.iter().any(|method| method == expected) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("timed out waiting for CDP method");
    }

    async fn publish_frame_and_wait(
        harness: &mut LoopHarness,
        session_id: &str,
        screencast_session_id: i64,
        data: &str,
    ) {
        harness
            .events
            .send(json!({
                "method": "Page.screencastFrame",
                "sessionId": session_id,
                "params": {
                    "sessionId": screencast_session_id,
                    "data": data,
                    "metadata": { "timestamp": 1.0 }
                }
            }))
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), harness.frames.changed())
            .await
            .expect("timed out waiting for test frame")
            .expect("frame watch should stay open");
        let frame = harness
            .frames
            .borrow()
            .clone()
            .expect("test frame should be cached");
        let payload: Value = serde_json::from_str(&frame.json).unwrap();
        assert_eq!(payload["data"], data);
    }

    /// Reading the float as an integer stamps every frame 0, so no client can
    /// measure frame age.
    #[test]
    fn test_frame_timestamp_converts_cdp_seconds_to_millis() {
        let meta = json!({ "timestamp": 1785038682.238_f64 });
        assert_eq!(frame_timestamp_ms(Some(&meta)), 1785038682238);
    }

    #[test]
    fn test_frame_timestamp_absent_or_zero_stays_zero() {
        assert_eq!(frame_timestamp_ms(None), 0);
        assert_eq!(frame_timestamp_ms(Some(&json!({}))), 0);
        assert_eq!(frame_timestamp_ms(Some(&json!({ "timestamp": 0 }))), 0);
        assert_eq!(frame_timestamp_ms(Some(&json!({ "timestamp": "nope" }))), 0);
    }

    #[tokio::test]
    async fn a_sealed_value_stays_out_of_the_url_message_and_the_cached_tab() {
        crate::native::sealed::tests::seal_here("loop S3cr3t");
        let mut harness = start_loop(Some("S-ACTIVE"), "F-MAIN").await;
        next_message_of_type(&mut harness.messages, "status").await;
        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frameId": "F-MAIN",
                    "url": "https://active.test/#loop%20S3cr3t",
                    "navigationType": "fragment"
                }
            }))
            .unwrap();
        let message = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(message["url"], "https://active.test/#[sealed]");
        assert_eq!(harness.last_tabs.read().await[0]["url"], message["url"]);
        tokio::time::timeout(std::time::Duration::from_secs(5), stop_loop(harness))
            .await
            .expect("the loop did not stop");
    }

    #[tokio::test]
    async fn test_same_document_navigation_tracks_active_main_frame_and_ignores_child() {
        let mut harness = start_loop(Some("S-ACTIVE"), "F-MAIN").await;
        next_message_of_type(&mut harness.messages, "status").await;

        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frameId": "F-MAIN",
                    "url": "https://active.test/spa",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();
        let history = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(history["url"], "https://active.test/spa");

        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frameId": "F-MAIN",
                    "url": "https://active.test/spa#section",
                    "navigationType": "fragment"
                }
            }))
            .unwrap();
        let fragment = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(fragment["url"], "https://active.test/spa#section");

        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frameId": "F-CHILD",
                    "url": "https://active.test/child",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();
        expect_no_url(&mut harness.messages).await;

        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-BACKGROUND",
                "params": {
                    "frameId": "F-BACKGROUND",
                    "url": "https://background.test/spa",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();
        expect_no_url(&mut harness.messages).await;
        assert_eq!(
            harness.last_tabs.read().await[0]["url"],
            "https://active.test/spa#section"
        );
        assert!(harness
            .methods
            .lock()
            .await
            .iter()
            .any(|method| method == "Page.getFrameTree"));

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_lightpanda_background_full_navigation_does_not_replace_active_url() {
        let (client, events, methods) = mock_cdp("F-MAIN").await;
        let mut harness = start_loop_with_client_and_engine(
            Some("S-ACTIVE"),
            client,
            events,
            methods,
            "lightpanda",
        )
        .await;
        next_message_of_type(&mut harness.messages, "status").await;

        harness
            .events
            .send(json!({
                "method": "Page.frameNavigated",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frame": {
                        "id": "F-MAIN",
                        "url": "https://active.test/full"
                    }
                }
            }))
            .unwrap();
        let active = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(active["url"], "https://active.test/full");

        harness
            .events
            .send(json!({
                "method": "Page.frameNavigated",
                "sessionId": "S-BACKGROUND",
                "params": {
                    "frame": {
                        "id": "F-BACKGROUND",
                        "url": "https://background.test/changed"
                    }
                }
            }))
            .unwrap();
        expect_no_url(&mut harness.messages).await;
        assert_eq!(
            harness.last_tabs.read().await[0]["url"],
            "https://active.test/full"
        );

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_old_session_event_cannot_replace_new_active_tab_url() {
        let mut harness = start_loop(Some("S-OLD"), "F-OLD").await;
        next_message_of_type(&mut harness.messages, "status").await;

        {
            let mut session = harness.cdp_session_id.write().await;
            let mut tabs = harness.last_tabs.write().await;
            *session = Some("S-NEW".to_string());
            *tabs = vec![
                json!({ "tabId": "t1", "url": "https://old.test/", "active": false }),
                json!({ "tabId": "t2", "url": "https://new.test/", "active": true }),
            ];
        }

        harness
            .events
            .send(json!({
                "method": "Page.frameNavigated",
                "sessionId": "S-OLD",
                "params": {
                    "frame": {
                        "id": "F-OLD",
                        "url": "https://old.test/late"
                    }
                }
            }))
            .unwrap();
        expect_no_url(&mut harness.messages).await;
        assert_eq!(
            harness.last_tabs.read().await[1]["url"],
            "https://new.test/"
        );

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_old_session_frame_is_ignored_before_rebind_notification() {
        let mut harness = start_loop(Some("S-OLD"), "F-OLD").await;
        next_message_of_type(&mut harness.messages, "status").await;

        *harness.cdp_session_id.write().await = Some("S-NEW".to_string());
        harness
            .events
            .send(json!({
                "method": "Page.screencastFrame",
                "sessionId": "S-OLD",
                "params": {
                    "sessionId": 6,
                    "data": "stale-frame",
                    "metadata": { "timestamp": 1.0 }
                }
            }))
            .unwrap();
        harness
            .events
            .send(json!({
                "method": "Runtime.consoleAPICalled",
                "sessionId": "S-OLD",
                "params": {
                    "type": "log",
                    "args": [{ "type": "string", "value": "frame barrier" }]
                }
            }))
            .unwrap();

        next_message_of_type(&mut harness.messages, "console").await;
        assert!(
            harness.frames.borrow().is_none(),
            "the previous session must stop publishing frames as soon as the binding changes"
        );

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_same_document_navigation_survives_session_rebind() {
        let (client, events, methods) =
            mock_cdp_with_rebind_events("F-NEW", std::time::Duration::ZERO, 2).await;
        let mut harness = start_loop_with_client(Some("S-OLD"), client, events, methods).await;
        next_message_of_type(&mut harness.messages, "status").await;
        publish_frame_and_wait(&mut harness, "S-OLD", 6, "previous-tab-frame").await;

        *harness.cdp_session_id.write().await = Some("S-NEW".to_string());
        harness.client_notify.notify_one();
        wait_for_method(&harness.methods, "Page.stopScreencast").await;
        harness
            .events
            .send(json!({
                "method": "Page.screencastFrame",
                "sessionId": "S-OLD",
                "params": {
                    "sessionId": 7,
                    "data": "stale-frame",
                    "metadata": { "timestamp": 1.0 }
                }
            }))
            .unwrap();
        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-NEW",
                "params": {
                    "frameId": "F-NEW",
                    "url": "https://new.test/immediate",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();

        let message = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(message["url"], "https://new.test/immediate");
        assert!(
            harness.frames.borrow().is_none(),
            "a frame from the old session must not reach the rebound stream"
        );

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_viewport_rebind_preserves_navigation_without_replaying_stale_frame() {
        let (client, events, methods) =
            mock_cdp_with_rebind_events("F-MAIN", std::time::Duration::ZERO, 2).await;
        let mut harness = start_loop_with_client(Some("S-ACTIVE"), client, events, methods).await;
        next_message_of_type(&mut harness.messages, "status").await;
        publish_frame_and_wait(&mut harness, "S-ACTIVE", 7, "previous-size-frame").await;

        *harness.viewport_width.lock().await = 800;
        harness.client_notify.notify_one();
        wait_for_method(&harness.methods, "Page.stopScreencast").await;
        harness
            .events
            .send(json!({
                "method": "Page.screencastFrame",
                "sessionId": "S-ACTIVE",
                "params": {
                    "sessionId": 8,
                    "data": "old-size-frame",
                    "metadata": { "timestamp": 2.0 }
                }
            }))
            .unwrap();
        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frameId": "F-MAIN",
                    "url": "https://active.test/resized",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();

        let message = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(message["url"], "https://active.test/resized");
        assert!(
            harness.frames.borrow().is_none(),
            "a frame captured at the old viewport must not be relabeled after restart"
        );

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_same_document_navigation_retries_after_seed_timeout() {
        let (client, events, methods) = mock_cdp_with_first_seed_timeout("F-MAIN").await;
        let mut harness = start_loop_with_client(Some("S-ACTIVE"), client, events, methods).await;
        next_message_of_type(&mut harness.messages, "status").await;
        wait_for_method(&harness.methods, "Page.getFrameTree").await;

        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frameId": "F-MAIN",
                    "url": "https://active.test/recovered",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();

        let message = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(message["url"], "https://active.test/recovered");
        assert_eq!(
            harness
                .methods
                .lock()
                .await
                .iter()
                .filter(|method| method.as_str() == "Page.getFrameTree")
                .count(),
            2
        );

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_same_document_navigation_waits_for_main_frame_seed() {
        let mut harness = start_loop_with_seed_delay(
            Some("S-ACTIVE"),
            "F-MAIN",
            std::time::Duration::from_millis(100),
        )
        .await;
        next_message_of_type(&mut harness.messages, "status").await;
        wait_for_method(&harness.methods, "Page.getFrameTree").await;

        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frameId": "F-MAIN",
                    "url": "https://active.test/immediate",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();
        let message = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(message["url"], "https://active.test/immediate");

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_same_document_seed_buffer_discards_oldest_event_at_capacity() {
        let mut harness = start_loop_with_seed_delay(
            Some("S-ACTIVE"),
            "F-MAIN",
            std::time::Duration::from_millis(100),
        )
        .await;
        next_message_of_type(&mut harness.messages, "status").await;
        wait_for_method(&harness.methods, "Page.getFrameTree").await;

        for index in 0..65 {
            harness
                .events
                .send(json!({
                    "method": "Page.navigatedWithinDocument",
                    "sessionId": "S-ACTIVE",
                    "params": {
                        "frameId": "F-MAIN",
                        "url": format!("https://active.test/{index}"),
                        "navigationType": "historyApi"
                    }
                }))
                .unwrap();
        }

        let first = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(first["url"], "https://active.test/1");

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_background_full_navigation_does_not_replace_active_url() {
        let mut harness = start_loop(Some("S-ACTIVE"), "F-MAIN").await;
        next_message_of_type(&mut harness.messages, "status").await;

        harness
            .events
            .send(json!({
                "method": "Page.frameNavigated",
                "sessionId": "S-ACTIVE",
                "params": {
                    "frame": {
                        "id": "F-MAIN",
                        "url": "https://active.test/full",
                        "urlFragment": "#/orders"
                    }
                }
            }))
            .unwrap();
        let active = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(active["url"], "https://active.test/full#/orders");

        harness
            .events
            .send(json!({
                "method": "Page.frameNavigated",
                "sessionId": "S-BACKGROUND",
                "params": {
                    "frame": {
                        "id": "F-BACKGROUND",
                        "url": "https://background.test/changed"
                    }
                }
            }))
            .unwrap();
        expect_no_url(&mut harness.messages).await;
        assert_eq!(
            harness.last_tabs.read().await[0]["url"],
            "https://active.test/full#/orders"
        );

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_direct_page_navigation_matches_empty_active_session() {
        let mut harness = start_loop(Some(""), "F-DIRECT").await;
        next_message_of_type(&mut harness.messages, "status").await;

        harness
            .events
            .send(json!({
                "method": "Page.navigatedWithinDocument",
                "params": {
                    "frameId": "F-DIRECT",
                    "url": "https://provider.test/spa",
                    "navigationType": "historyApi"
                }
            }))
            .unwrap();
        let message = next_message_of_type(&mut harness.messages, "url").await;
        assert_eq!(message["url"], "https://provider.test/spa");

        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_unanswered_frame_tree_seed_does_not_block_shutdown() {
        let client = silent_frame_tree_cdp().await;
        let (frame_tx, mut messages) = broadcast::channel(64);
        let (frame_watch, _) = watch::channel(None);
        let client_notify = Arc::new(tokio::sync::Notify::new());
        let (shutdown, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(cdp_event_loop(
            frame_tx,
            frame_watch,
            Arc::new(super::super::ScreencastConfig::default()),
            Arc::new(RwLock::new(Some(client.clone()))),
            client_notify.clone(),
            Arc::new(Mutex::new(false)),
            Arc::new(Mutex::new(1)),
            Arc::default(),
            Arc::new(RwLock::new(Some("S-ACTIVE".to_string()))),
            Arc::new(Mutex::new(1280)),
            Arc::new(Mutex::new(720)),
            Arc::new(RwLock::new(Vec::new())),
            Arc::new(RwLock::new("chrome".to_string())),
            Arc::new(Mutex::new(false)),
            shutdown_rx,
        ));
        client_notify.notify_one();

        next_message_of_type(&mut messages, "status").await;
        let started = tokio::time::Instant::now();
        let _ = shutdown.send(true);
        tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .expect("frame tree seed should not hold shutdown for the CDP timeout")
            .unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "shutdown waited for the default CDP command timeout"
        );
        assert_eq!(client.pending_len().await, 0);
    }

    const START: &str = r#"Page.startScreencast "S-1""#;
    const STOP: &str = r#"Page.stopScreencast "S-1""#;

    fn capped(max_fps: u32) -> ClientConfig {
        ClientConfig {
            max_fps,
            ..Default::default()
        }
    }

    /// Waits until the loop has sent exactly these screencast commands.
    async fn expect_casts(harness: &LoopHarness, expected: &[&str]) {
        let mut casts = Vec::new();
        for _ in 0..800 {
            casts = harness.methods.lock().await.clone();
            casts.retain(|method| method.contains("Screencast "));
            if casts == expected {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("expected {expected:?}, got {casts:?}");
    }

    /// Lets the loop finish with a frame it has already published.
    async fn settle() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    fn navigate(harness: &LoopHarness, session_id: &str) {
        let event = json!({
            "method": "Page.frameNavigated",
            "sessionId": session_id,
            "params": { "frame": { "id": "F-NEW", "url": "https://active.test/next" } }
        });
        harness.events.send(event).unwrap();
    }

    /// Returns once the loop has handled every event sent before this call.
    async fn loop_barrier(harness: &mut LoopHarness) {
        let event = json!({
            "method": "Runtime.consoleAPICalled",
            "params": { "args": [{ "type": "string", "value": "barrier" }] }
        });
        harness.events.send(event).unwrap();
        let limit = std::time::Duration::from_secs(5);
        let message = tokio::time::timeout(limit, harness.messages.recv()).await;
        let message = message.expect("the loop is blocked").unwrap();
        assert!(
            message.contains("barrier"),
            "a pause must not show: {message}"
        );
    }

    #[tokio::test]
    async fn test_cast_pauses_between_changed_frames() {
        let mut harness = start_loop(Some("S-1"), "F-MAIN").await;
        next_message_of_type(&mut harness.messages, "status").await;
        let demand = harness.cast.register_test(capped(1));
        publish_frame_and_wait(&mut harness, "S-1", 1, "a").await;
        expect_casts(&harness, &[START, STOP]).await;
        // Already on its way when the pause began: shown, but no second stop.
        publish_frame_and_wait(&mut harness, "S-1", 1, "late").await;
        loop_barrier(&mut harness).await;
        expect_casts(&harness, &[START, STOP, START]).await;

        // The page did not change in the pause: the screencast stays on.
        publish_frame_and_wait(&mut harness, "S-1", 2, "a").await;
        loop_barrier(&mut harness).await;
        expect_casts(&harness, &[START, STOP, START]).await;
        publish_frame_and_wait(&mut harness, "S-1", 2, "b").await;
        expect_casts(&harness, &[START, STOP, START, STOP]).await;

        // A client that connects or changes its cap ends the pause at once.
        let hurried = tokio::time::Instant::now();
        harness.client_notify.notify_one();
        expect_casts(&harness, &[START, STOP, START, STOP, START]).await;
        // Every command notifies. Without a change, that start is not repeated.
        harness.client_notify.notify_one();
        settle().await;
        expect_casts(&harness, &[START, STOP, START, STOP, START]).await;
        assert!(hurried.elapsed() < std::time::Duration::from_millis(500));

        // Neither do changes, or nobody would get a frame while they go on.
        let mut casts = vec![START, STOP, START, STOP, START];
        *harness.client_count.lock().await = 2;
        for fps in [10, 11, 10, 11, 1] {
            demand.0.send_modify(|config| config.max_fps = fps);
            harness.client_notify.notify_one();
            loop_barrier(&mut harness).await;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        expect_casts(&harness, &casts).await;

        // Nor do pages that replace each other faster than a stop and a start.
        for _ in 0..3 {
            navigate(&harness, "S-1");
        }
        settle().await;
        expect_casts(&harness, &casts).await;

        // No frame, and no event. One of the capture that the pause ended does
        // not count as an answer.
        publish_frame_and_wait(&mut harness, "S-1", 2, "b").await;
        settle().await;
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        tokio::time::resume();
        casts.extend([STOP, START]);
        expect_casts(&harness, &casts).await;
        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_repeated_start_drops_the_frames_of_the_one_before() {
        // The browser sends both events before it answers the stop.
        let (client, browser, methods) =
            mock_cdp_with_rebind_events("F-MAIN", std::time::Duration::ZERO, 2).await;
        let mut events = client.subscribe();
        let mut queued = VecDeque::new();
        let cast = Arc::new(CastDemands::default());
        let mut pacer = Pacer::new(client, Some("S-1".into()), json!({}), cast);
        pacer.resume(&mut events, &mut queued).await;
        let answer = async {
            settle().await;
            for method in ["Page.screencastFrame", "Page.frameNavigated"] {
                browser
                    .send(json!({ "method": method, "params": {} }))
                    .unwrap();
            }
        };
        tokio::join!(pacer.resume(&mut events, &mut queued), answer);
        settle().await;
        assert!(events.is_empty(), "an old frame would answer the new start");
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].method, "Page.frameNavigated");
        let mut casts = methods.lock().await.clone();
        casts.retain(|method| method.contains("Screencast "));
        assert_eq!(casts, [START, STOP, START]);
    }

    /// The wait for the first frame counts from the reply, not from the request.
    #[tokio::test]
    async fn test_slow_start_reply_leaves_time_for_the_first_frame() {
        let (client, _events, _) = mock_cdp("F-MAIN").await;
        let mut events = client.subscribe();
        let mut queued = VecDeque::new();
        let cast = Arc::new(CastDemands::default());
        let mut pacer = Pacer::new(client.clone(), Some("S-1".into()), json!({}), cast);
        let held = client.hold_sends().await;
        let slow = async {
            settle().await;
            tokio::time::pause();
            tokio::time::advance(std::time::Duration::from_secs(6)).await;
            tokio::time::resume();
            drop(held);
        };
        tokio::join!(pacer.resume(&mut events, &mut queued), slow);
        let due = futures_util::poll!(std::pin::pin!(pacer.due()));
        assert!(due.is_pending(), "a good capture would be repeated");
    }

    #[tokio::test]
    async fn test_client_takes_over_from_an_explicit_screencast() {
        let (client, events, methods) =
            mock_cdp_with_rebind_events("F-MAIN", std::time::Duration::ZERO, 1).await;
        let mut harness = start_loop_with_client(Some("S-1"), client, events, methods).await;
        // Set before the loop, which shares this thread, runs for the first time.
        *harness.cast.explicit.lock().await = Some("S-2".to_string());
        *harness.screencasting.lock().await = true;
        settle().await;
        // Its last frame, in a format that the clients do not expect.
        let frame = json!({
            "method": "Page.screencastFrame",
            "sessionId": "S-1",
            "params": { "sessionId": 1, "data": "png" }
        });
        harness.events.send(frame).unwrap();
        next_message_of_type(&mut harness.messages, "status").await;
        expect_casts(&harness, &[r#"Page.stopScreencast "S-2""#, START]).await;
        assert!(*harness.screencasting.lock().await);
        assert_eq!(*harness.cast.explicit.lock().await, None);
        loop_barrier(&mut harness).await;
        // Chrome can send one after it answers the stop too.
        let late = json!({
            "method": "Page.screencastFrame",
            "sessionId": "S-1",
            "params": { "sessionId": 2, "data": "iVBORw0KGgo=" }
        });
        harness.events.send(late).unwrap();
        loop_barrier(&mut harness).await;
        assert!(harness.frames.borrow().is_none(), "the clients got it");
        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_explicit_screencast_feeds_clients_of_an_engine_without_capture() {
        const PNG: &str = "iVBORw0KGgo=";
        let (client, events, methods) = mock_cdp("F-MAIN").await;
        let loop_client = client.clone();
        let mut harness =
            start_loop_with_client_and_engine(Some("S-1"), loop_client, events, methods, "obscura")
                .await;
        *harness.cast.explicit.lock().await = Some("S-1".to_string());
        *harness.screencasting.lock().await = true;
        next_message_of_type(&mut harness.messages, "status").await;
        publish_frame_and_wait(&mut harness, "S-1", 1, PNG).await;

        // The second of these frames is queued when the viewport changes.
        let held = client.hold_sends().await;
        for data in ["old", PNG] {
            let params = json!({ "sessionId": 1, "data": data, "metadata": {} });
            let event = json!({
                "method": "Page.screencastFrame", "sessionId": "S-1", "params": params
            });
            harness.events.send(event).unwrap();
        }
        settle().await;
        *harness.viewport_width.lock().await = 800;
        harness.client_notify.notify_one();
        drop(held);
        let status = next_message_of_type(&mut harness.messages, "status").await;
        assert_eq!(status["screencasting"], true);
        settle().await;
        let frame = harness.frames.borrow().clone().expect("the frame was lost");
        assert!(frame.json.contains(PNG));
        expect_casts(&harness, &[]).await;

        *harness.cdp_session_id.write().await = Some("S-2".to_string());
        harness.client_notify.notify_one();
        expect_casts(&harness, &[r#"Page.stopScreencast "S-1""#]).await;
        assert_eq!(*harness.cast.explicit.lock().await, None);
        stop_loop(harness).await;
    }

    /// A viewport change can restart the loop just before the tab changes.
    #[tokio::test]
    async fn test_explicit_screencast_of_another_tab_ends_when_the_loop_starts() {
        let (client, events, methods) = mock_cdp("F-MAIN").await;
        let mut harness =
            start_loop_with_client_and_engine(Some("S-2"), client, events, methods, "obscura")
                .await;
        // Set before the loop, which shares this thread, runs for the first time.
        *harness.cast.explicit.lock().await = Some("S-1".to_string());
        *harness.screencasting.lock().await = true;
        let status = next_message_of_type(&mut harness.messages, "status").await;
        assert_eq!(status["screencasting"], false);
        expect_casts(&harness, &[r#"Page.stopScreencast "S-1""#]).await;
        assert_eq!(*harness.cast.explicit.lock().await, None);
        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_shutdown_does_not_wait_for_a_browser_that_hangs() {
        let (client, _events, methods) = mock_cdp("F-MAIN").await;
        let server = super::super::StreamServer::start(0, client.clone(), "cast".into());
        let server = server.await.unwrap();
        *server.cdp_session_id.write().await = Some("S-1".to_string());
        // Holds back the first start.
        let held = client.hold_sends().await;
        let request = super::super::token::ws_request(server.port(), "/", Some(server.token()));
        let _viewer = tokio_tungstenite::connect_async(request).await.unwrap();
        let started = async {
            while !server.is_screencasting().await {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let limit = std::time::Duration::from_secs(5);
        let started = tokio::time::timeout(limit, started).await;
        started.expect("the loop did not start");
        let shutdown = tokio::spawn(async move { server.shutdown().await });
        settle().await;
        assert!(!shutdown.is_finished(), "the loop was not waiting");
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        tokio::time::resume();
        let limit = std::time::Duration::from_secs(1);
        let ended = tokio::time::timeout(limit, shutdown).await;
        assert!(ended.is_ok(), "shutdown waited for the browser");

        // The browser comes back: nothing may leave a capture on.
        drop(held);
        wait_for_method(&methods, STOP).await;
        settle().await;
        let sent = methods.lock().await;
        assert!(!sent.iter().any(|method| method == START), "{sent:?}");
    }

    #[tokio::test]
    async fn test_config_message_ends_the_pause() {
        let (client, events, methods) = mock_cdp("F-MAIN").await;
        let server = super::super::StreamServer::start(0, client, "cast".into());
        let server = server.await.unwrap();
        *server.cdp_session_id.write().await = Some("S-1".to_string());
        let request =
            super::super::token::ws_request(server.port(), "/?maxFps=1", Some(server.token()));
        let (mut viewer, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        wait_for_method(&methods, START).await;
        let frame = json!({
            "method": "Page.screencastFrame",
            "sessionId": "S-1",
            "params": { "sessionId": 1, "data": "a" }
        });
        events.send(frame).unwrap();
        wait_for_method(&methods, STOP).await;
        methods.lock().await.clear();
        let config = r#"{"type":"config","maxFps":0}"#.to_string();
        viewer.send(Message::Text(config)).await.unwrap();
        // Without the change, the start comes a second after the first one.
        let limit = std::time::Duration::from_millis(500);
        let resumed = tokio::time::timeout(limit, wait_for_method(&methods, START)).await;
        assert!(resumed.is_ok(), "the change waited for the pause");
        server.shutdown().await;
    }

    /// The frame tree request and the repeated start wait for the same lock.
    #[tokio::test]
    async fn test_repeated_start_does_not_block_the_connection() {
        let (client, events, methods) = mock_cdp("F-MAIN").await;
        let held = client.hold_sends().await;
        let mut harness =
            start_loop_with_client(Some("S-REFUSED"), client.clone(), events, methods).await;
        settle().await;
        // Queued behind the first start and ahead of the frame tree request.
        let next = client.hold_sends();
        tokio::pin!(next);
        assert!(futures_util::poll!(&mut next).is_pending());
        drop(held);
        let held = next.await;
        next_message_of_type(&mut harness.messages, "status").await;
        settle().await;
        navigate(&harness, "S-REFUSED");
        settle().await;
        drop(held);
        let start = r#"Page.startScreencast "S-REFUSED""#;
        let stop = r#"Page.stopScreencast "S-REFUSED""#;
        expect_casts(&harness, &[start, stop, start]).await;
        harness.task.abort();
    }

    /// After a rebind, a frame of the capture before it can come late.
    #[tokio::test]
    async fn test_late_frame_does_not_answer_a_refused_start() {
        let mut harness = start_loop(Some("S-REFUSED"), "F-MAIN").await;
        next_message_of_type(&mut harness.messages, "status").await;
        publish_frame_and_wait(&mut harness, "S-REFUSED", 1, "late").await;
        let start = r#"Page.startScreencast "S-REFUSED""#;
        let stop = r#"Page.stopScreencast "S-REFUSED""#;
        expect_casts(&harness, &[start, stop, start]).await;
        harness.task.abort();
    }

    #[tokio::test]
    async fn test_refused_start_is_repeated_until_accepted() {
        let mut harness = start_loop(Some("S-1"), "F-MAIN").await;
        next_message_of_type(&mut harness.messages, "status").await;
        *harness.cdp_session_id.write().await = Some("S-REFUSED".to_string());
        harness.client_notify.notify_one();
        next_message_of_type(&mut harness.messages, "status").await;
        let start = r#"Page.startScreencast "S-REFUSED""#;
        let stop = r#"Page.stopScreencast "S-REFUSED""#;
        let mut casts = vec![START, STOP, start, stop, start, stop, start, stop, start];
        // No event tells that Chrome accepts again. Each wait is twice as long:
        // the fourth start comes after 1750 ms, and the next one 2 s later.
        let refused = tokio::time::Instant::now();
        expect_casts(&harness, &casts).await;
        let repeated = refused.elapsed().as_millis();
        assert!((1500..3000).contains(&repeated), "{repeated} ms");
        settle().await;
        expect_casts(&harness, &casts).await;

        // A new page starts over with the short wait.
        navigate(&harness, "S-REFUSED");
        casts.extend([stop, start, stop, start]);
        let limit = std::time::Duration::from_secs(1);
        let repeated = tokio::time::timeout(limit, expect_casts(&harness, &casts)).await;
        assert!(repeated.is_ok(), "the wait did not start over");

        // The last tab closed. Nothing is left to capture.
        *harness.cdp_session_id.write().await = None;
        harness.client_notify.notify_one();
        next_message_of_type(&mut harness.messages, "status").await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        casts.push(stop);
        expect_casts(&harness, &casts).await;
        harness.task.abort();
    }

    #[tokio::test]
    async fn test_pause_ends_with_its_last_client_or_tab() {
        for (clients, casts) in [
            (0, vec![START, STOP, STOP]),
            (1, vec![START, STOP, STOP, r#"Page.startScreencast "S-2""#]),
        ] {
            // The browser does not answer the stop until the event below.
            let (client, events, methods) =
                mock_cdp_with_rebind_events("F-MAIN", std::time::Duration::ZERO, 1).await;
            let mut harness = start_loop_with_client(Some("S-1"), client, events, methods).await;
            next_message_of_type(&mut harness.messages, "status").await;
            let _demand = harness.cast.register_test(capped(1));
            publish_frame_and_wait(&mut harness, "S-1", 1, "a").await;
            expect_casts(&harness, &[START, STOP]).await;
            *harness.client_count.lock().await = clients;
            *harness.cdp_session_id.write().await = Some("S-2".to_string());
            harness.client_notify.notify_one();
            let cleared = harness.frames.changed();
            let cleared = tokio::time::timeout(std::time::Duration::from_secs(1), cleared).await;
            assert!(cleared.is_ok(), "the loop waited for the browser");
            assert!(harness.frames.borrow().is_none(), "stale frame kept");
            settle().await;
            let ending = harness.cast.explicit.try_lock().is_err();
            assert!(ending, "an explicit start now would be forgotten");
            assert!(harness.screencasting.try_lock().is_ok(), "readers wait");
            harness
                .events
                .send(json!({ "method": "Test.release" }))
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            expect_casts(&harness, &casts).await;
            stop_loop(harness).await;
        }
    }

    /// A client that follows the size of a panel, for example.
    #[tokio::test]
    async fn test_encoding_changes_do_not_hold_back_every_frame() {
        for max_fps in [0, 1] {
            let mut harness = start_loop(Some("S-1"), "F-MAIN").await;
            let demand = harness.cast.register_test(capped(max_fps));
            next_message_of_type(&mut harness.messages, "status").await;
            for (cast, first) in [(1, 10), (2, 20)] {
                let casts = [START, STOP, START, STOP, START];
                expect_casts(&harness, &casts[..cast as usize * 2 - 1]).await;
                for quality in first..first + 5 {
                    demand
                        .0
                        .send_modify(|config| config.quality = Some(quality));
                    harness.client_notify.notify_one();
                    loop_barrier(&mut harness).await;
                }
                settle().await;
                expect_casts(&harness, &casts[..cast as usize * 2 - 1]).await;
                // The frame arrives, and the last change applies right after it.
                publish_frame_and_wait(&mut harness, "S-1", cast, "a").await;
                expect_casts(&harness, &casts[..cast as usize * 2 + 1]).await;
            }
            // Without another change, the next frame does not restart it.
            publish_frame_and_wait(&mut harness, "S-1", 3, "b").await;
            settle().await;
            let casts = [START, STOP, START, STOP, START, STOP];
            expect_casts(&harness, &casts[..5 + max_fps as usize]).await;
            stop_loop(harness).await;
        }
    }

    #[tokio::test]
    async fn test_encoding_change_applies_while_frames_are_queued() {
        const FRAMES: usize = 50;
        let (client, events, methods) = mock_cdp("F-MAIN").await;
        let mut harness =
            start_loop_with_client(Some("S-1"), client.clone(), events, methods).await;
        next_message_of_type(&mut harness.messages, "status").await;
        let demand = harness.cast.register_test(capped(0));
        expect_casts(&harness, &[START]).await;
        demand.0.send_modify(|config| config.quality = Some(20));
        harness.client_notify.notify_one();
        loop_barrier(&mut harness).await;

        // The loop waits to acknowledge the first frame while the others arrive.
        let held = client.hold_sends().await;
        for data in 0..FRAMES {
            let params = json!({ "sessionId": 1, "data": data.to_string(), "metadata": {} });
            let event = json!({
                "method": "Page.screencastFrame", "sessionId": "S-1", "params": params
            });
            harness.events.send(event).unwrap();
        }
        settle().await;
        drop(held);
        expect_casts(&harness, &[START, STOP, START]).await;
        let sent = harness.methods.lock().await.clone();
        let acks = sent.iter().filter(|m| *m == "Page.screencastFrameAck");
        assert!(acks.count() < FRAMES, "restarted only after the last frame");
        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_encoding_change_sends_nothing_to_an_engine_without_screencast() {
        let (client, events, methods) = mock_cdp("F-MAIN").await;
        let mut harness =
            start_loop_with_client_and_engine(Some("S-1"), client, events, methods, "lightpanda")
                .await;
        next_message_of_type(&mut harness.messages, "status").await;
        let demand = harness.cast.register_test(capped(15));
        demand.0.send_modify(|config| config.quality = Some(20));
        harness.client_notify.notify_one();
        settle().await;
        expect_casts(&harness, &[]).await;
        stop_loop(harness).await;
    }

    #[tokio::test]
    async fn test_encoding_change_restarts_the_cast_without_old_frames() {
        for (max_fps, casts) in [
            (0, vec![START, STOP, START]),
            (1, vec![START, STOP, STOP, START]),
        ] {
            // The browser answers the first stop only after the event below.
            let (client, events, methods) =
                mock_cdp_with_rebind_events("F-MAIN", std::time::Duration::ZERO, 1).await;
            let mut harness = start_loop_with_client(Some("S-1"), client, events, methods).await;
            next_message_of_type(&mut harness.messages, "status").await;
            publish_frame_and_wait(&mut harness, "S-1", 1, "first").await;
            let demand = harness.cast.register_test(capped(max_fps));
            harness.client_notify.notify_one();
            loop_barrier(&mut harness).await;
            expect_casts(&harness, &[START]).await;

            publish_frame_and_wait(&mut harness, "S-1", 1, "a").await;
            demand.0.send_modify(|config| config.quality = Some(20));
            harness.client_notify.notify_one();
            expect_casts(&harness, &[START, STOP]).await;
            let late = json!({
                "method": "Page.screencastFrame",
                "sessionId": "S-1",
                "params": { "sessionId": 1, "data": "old encoding" }
            });
            harness.events.send(late).unwrap();
            expect_casts(&harness, &casts).await;
            loop_barrier(&mut harness).await;
            assert!(!harness.frames.has_changed().unwrap(), "old frame shown");
            stop_loop(harness).await;
        }
    }
}
