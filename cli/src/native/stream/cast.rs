//! Fork: captures at the rate the stream clients asked for. `maxFps` alone only
//! limits delivery, while Chrome keeps encoding every repaint. When every client
//! sets a low cap, the CDP loop stops the screencast after each frame and starts
//! it again when the next one is due.
//!
//! Invariant: every pause ends in a start, and a start that brings no frame is
//! repeated. A started screencast sends the current page first, so a change that
//! falls in a pause still arrives. If that frame equals the last one, the page is
//! still and the screencast stays on, waiting for the next change.
//!
//! The clients also set the encoding. It changes only by a stop and a start, and
//! frames in the old encoding are dropped between the two.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{broadcast, watch, Mutex};
use tokio::time::Instant;

use super::cdp_loop::preserve_queued_non_frame_events;
use super::websocket::ClientConfig;
use super::ScreencastConfig;
use crate::native::cdp::client::CdpClient;
use crate::native::cdp::types::CdpEvent;

/// Above this rate the pause is too short to pay off.
const MAX_PAUSED_FPS: u32 = 30;

/// Wait before repeating a start that Chrome refused. It does that for a moment
/// while it replaces the page.
const REFUSED: Duration = Duration::from_millis(250);

/// Wait before repeating a start that brought no frame.
const NO_FRAME: Duration = Duration::from_secs(5);

/// What the stream clients want from the screencast.
#[derive(Default)]
pub(crate) struct CastDemands {
    /// One per connection. The connection owns it, so an aborted one withdraws
    /// its demand too.
    clients: std::sync::Mutex<Vec<Weak<Demand>>>,
    /// The CDP session whose capture belongs to an explicit `screencast_start`,
    /// with its own format and size, until the CDP loop ends it.
    explicit: std::sync::Mutex<Option<String>>,
    /// Orders the starts and stops: held from the decision to send one until
    /// Chrome answers and the result is registered. The `screencasting` flag has
    /// a lock of its own, which nobody holds during that wait, so a browser that
    /// went silent does not block who only reads the flag.
    pub(super) order: Mutex<()>,
}

type Demand = watch::Receiver<ClientConfig>;

impl CastDemands {
    pub(super) fn register(&self, config: Demand) -> Arc<Demand> {
        let demand = Arc::new(config);
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        clients.retain(|client| client.strong_count() > 0);
        clients.push(Arc::downgrade(&demand));
        demand
    }

    fn configs(&self) -> Vec<ClientConfig> {
        let clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        let demands = clients.iter().filter_map(Weak::upgrade);
        demands.map(|demand| *demand.borrow()).collect()
    }

    pub(super) fn set_explicit(&self, session_id: Option<&str>) {
        *self.explicit.lock().unwrap_or_else(|e| e.into_inner()) = session_id.map(String::from);
    }

    pub(super) fn is_explicit(&self, session_id: Option<&str>) -> bool {
        let explicit = self.explicit.lock().unwrap_or_else(|e| e.into_inner());
        explicit.is_some() && explicit.as_deref() == session_id
    }

    pub(super) fn explicit_session(&self) -> Option<String> {
        let explicit = self.explicit.lock().unwrap_or_else(|e| e.into_inner());
        explicit.clone()
    }

    /// The rate that satisfies every client, or `None` to never pause.
    pub(crate) fn fps(&self) -> Option<u32> {
        let configs = self.configs().into_iter();
        let caps = configs.map(|config| match config.max_fps {
            0 => u32::MAX,
            fps => fps,
        });
        caps.max().filter(|fps| *fps <= MAX_PAUSED_FPS)
    }

    /// The start parameters that satisfy every client. One that asks for nothing
    /// counts as asking for the daemon's encoding, so nobody else can lower it.
    pub(super) fn params(&self, daemon: &ScreencastConfig, vw: u32, vh: u32) -> Value {
        let mut configs = self.configs();
        if configs.is_empty() {
            configs.push(ClientConfig::default());
        }
        let quality = configs.iter().map(|c| c.quality.unwrap_or(daemon.quality));
        let width = configs.iter().map(|c| c.max_width.or(daemon.max_width));
        let height = configs.iter().map(|c| c.max_height.or(daemon.max_height));
        json!({
            "format": "jpeg",
            "quality": quality.max(),
            "maxWidth": width.map(|width| width.unwrap_or(vw)).max(),
            "maxHeight": height.map(|height| height.unwrap_or(vh)).max(),
            "everyNthFrame": 1,
        })
    }
}

/// Ends the capture of a session, an explicit one too. One that already runs in
/// the next session keeps its owner.
pub(super) async fn end_capture(
    client: &CdpClient,
    session_id: Option<&str>,
    screencasting: &Mutex<bool>,
    demands: &CastDemands,
) {
    let _order = demands.order.lock().await;
    let active = std::mem::take(&mut *screencasting.lock().await);
    let explicit = demands.is_explicit(session_id);
    if active || explicit {
        let stop = client.send_command_no_params("Page.stopScreencast", session_id);
        let _ = stop.await;
    }
    if explicit {
        demands.set_explicit(None);
    }
}

/// Pauses the screencast of one CDP session between frames.
pub(super) struct Pacer {
    client: Arc<CdpClient>,
    session_id: Option<String>,
    params: Value,
    demands: Arc<CastDemands>,
    screencasting: Arc<Mutex<bool>>,
    paused: bool,
    /// `params` changed after the last start.
    restart: bool,
    /// When the last start was sent. Rates count from start to start, so the
    /// wait for the first frame does not add to the period.
    started: Instant,
    /// When to send the next start.
    due: Option<Instant>,
    last: String,
    /// `sessionId` of the screencast the last pause ended. Chrome gives each one
    /// a new id.
    ended: Option<i64>,
}

impl Pacer {
    pub(super) fn new(
        client: Arc<CdpClient>,
        session_id: Option<String>,
        params: Value,
        demands: Arc<CastDemands>,
        screencasting: Arc<Mutex<bool>>,
    ) -> Self {
        Self {
            client,
            session_id,
            params,
            demands,
            screencasting,
            // The first `resume` starts the capture.
            paused: true,
            restart: false,
            started: Instant::now(),
            due: None,
            last: String::new(),
            ended: None,
        }
    }

    /// Pauses after a published frame, unless the page is still, a client wants
    /// every frame, or `screencast_stop` ended the capture.
    // shortcut: on a remote browser the round trips can make a cycle longer than
    // the frame interval, and the real rate then falls below `maxFps`; keep the
    // capture on if a provider needs the full rate.
    pub(super) async fn after_frame(&mut self, data: &str, cast: Option<i64>) {
        // A frame that was already on its way when the pause began says nothing
        // about the start that follows, which Chrome may have refused.
        if self.paused || (cast.is_some() && cast == self.ended) {
            return;
        }
        self.due = None;
        if self.restart {
            self.due = Some(Instant::now());
            return;
        }
        // Held from the check to the stop: an explicit start in between would be
        // stopped, and nothing would start it again.
        let _order = self.demands.order.lock().await;
        let active = *self.screencasting.lock().await;
        let explicit = self.demands.is_explicit(self.session_id.as_deref());
        let wanted = self.demands.fps();
        let Some(fps) = wanted.filter(|_| !explicit && self.last != data) else {
            return;
        };
        self.last = data.to_string();
        if active {
            let session_id = self.session_id.as_deref();
            let stop = self
                .client
                .send_command_no_wait("Page.stopScreencast", None, session_id);
            let _ = stop.await;
            self.paused = true;
            self.ended = cast;
            self.due = Some(self.started + Duration::from_secs(1) / fps);
        }
    }

    /// Restarts the capture when the clients' demands change its encoding. One that
    /// waits for its first frame restarts after it: a client that keeps changing
    /// its encoding could hold back every frame.
    pub(super) fn update(&mut self, params: Value) {
        if self.params == params {
            return;
        }
        self.params = params;
        self.restart = true;
        if self.paused || self.due.is_none() {
            // Counts as running, so that `resume` drops the old encoding's frames.
            self.paused = false;
            self.due = Some(Instant::now());
        }
    }

    /// Ends the pause: the clients changed what they want. A start that waits for
    /// its first frame stays. A client that keeps changing its cap would repeat it
    /// before every frame, and nobody would receive one.
    pub(super) fn demand_changed(&mut self) {
        if self.paused {
            self.hurry();
        }
    }

    /// Sends the pending start now: a new page may have replaced the one Chrome
    /// refused to capture.
    pub(super) fn hurry(&mut self) {
        if self.due.is_some() {
            self.due = Some(Instant::now());
        }
    }

    /// Resolves when `resume` has work to do.
    pub(super) async fn due(&self) {
        match self.due {
            Some(due) => tokio::time::sleep_until(due).await,
            None => std::future::pending().await,
        }
    }

    pub(super) async fn resume(
        &mut self,
        events: &mut broadcast::Receiver<CdpEvent>,
        queued: &mut VecDeque<CdpEvent>,
    ) {
        self.due = None;
        self.restart = false;
        let repeated = !std::mem::take(&mut self.paused);
        // An explicit start or stop holds it until it is registered, so none is in
        // flight here.
        let _order = self.demands.order.lock().await;
        let active = *self.screencasting.lock().await;
        if active && !self.demands.is_explicit(self.session_id.as_deref()) {
            if repeated {
                // Chrome refuses to start a screencast that is still active. Its
                // reply comes after the last frame of the old one, so a frame
                // that arrives later answers the start below.
                let session_id = self.session_id.as_deref();
                let stop = self
                    .client
                    .send_command_no_params("Page.stopScreencast", session_id);
                let _ = stop.await;
                preserve_queued_non_frame_events(events, queued);
            }
            self.started = Instant::now();
            self.due = Some(self.started + NO_FRAME);
            // The reply comes before the first frame, so waiting costs no time.
            let params = Some(self.params.clone());
            let session_id = self.session_id.as_deref();
            let start = self
                .client
                .send_command("Page.startScreencast", params, session_id);
            if start.await.is_err() {
                self.due = Some(Instant::now() + REFUSED);
            }
        }
    }
}

#[cfg(test)]
impl CastDemands {
    /// A client that stays until the pair is dropped.
    pub(super) fn register_test(
        &self,
        config: ClientConfig,
    ) -> (watch::Sender<ClientConfig>, Arc<Demand>) {
        let (sender, receiver) = watch::channel(config);
        (sender, self.register(receiver))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_most_demanding_client_sets_the_rate() {
        let demands = CastDemands::default();
        let capped = |max_fps| ClientConfig {
            max_fps,
            ..Default::default()
        };
        assert_eq!(demands.fps(), None);
        let _slow = demands.register_test(capped(5));
        let fast = demands.register_test(capped(15));
        assert_eq!(demands.fps(), Some(15));
        let uncapped = demands.register_test(capped(0));
        assert_eq!(demands.fps(), None);
        drop(uncapped);
        assert_eq!(demands.fps(), Some(15));
        fast.0.send_replace(capped(31));
        assert_eq!(demands.fps(), None);
        drop(fast);
        assert_eq!(demands.fps(), Some(5));
    }

    #[test]
    fn test_most_demanding_client_sets_each_encoding_field() {
        let demands = CastDemands::default();
        let daemon = ScreencastConfig {
            quality: 60,
            max_width: Some(800),
            max_height: None,
        };
        let encoding = || {
            let params = demands.params(&daemon, 1280, 720);
            ["quality", "maxWidth", "maxHeight"].map(|field| params[field].as_u64().unwrap())
        };
        let asking = |quality, width, height| ClientConfig {
            quality: Some(quality),
            max_width: Some(width),
            max_height: Some(height),
            ..Default::default()
        };
        assert_eq!(encoding(), [60, 800, 720]);
        let _wide = demands.register_test(asking(10, 640, 90));
        let _tall = demands.register_test(asking(30, 160, 360));
        assert_eq!(encoding(), [30, 640, 360]);
        let silent = demands.register_test(ClientConfig::default());
        assert_eq!(encoding(), [60, 800, 720]);
        drop(silent);
        let _above = demands.register_test(asking(90, 1920, 1080));
        assert_eq!(encoding(), [90, 1920, 1080]);
    }
}
