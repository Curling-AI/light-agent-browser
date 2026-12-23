//! Fork: captures at the rate the stream clients asked for. `maxFps` alone only
//! limits delivery, while Chrome keeps encoding every repaint. When every client
//! sets a low cap, the CDP loop stops the screencast after each frame and starts
//! it again when the next one is due.
//!
//! Invariant: every pause ends in a start, and a start that brings no frame is
//! repeated. A started screencast sends the current page first, so a change that
//! falls in a pause still arrives. If that frame equals the last one, the page is
//! still and the screencast stays on, waiting for the next change.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::native::cdp::client::CdpClient;

/// Above this rate the pause is too short to pay off.
const MAX_PAUSED_FPS: u32 = 30;

/// Wait before repeating a start. Commands are written without waiting for the
/// reply, so a start that brings no frame is how a refused stop or start shows.
const RETRY: Duration = Duration::from_secs(5);

/// What the stream clients want from the screencast.
#[derive(Default)]
pub(crate) struct CastDemands {
    /// One `maxFps` per connection. The connection owns it, so an aborted one
    /// withdraws its demand too.
    clients: std::sync::Mutex<Vec<Weak<AtomicU32>>>,
}

impl CastDemands {
    pub(super) fn register(&self, max_fps: u32) -> Arc<AtomicU32> {
        let demand = Arc::new(AtomicU32::new(max_fps));
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        clients.retain(|client| client.strong_count() > 0);
        clients.push(Arc::downgrade(&demand));
        demand
    }

    /// The rate that satisfies every client, or `None` to never pause.
    pub(crate) fn fps(&self) -> Option<u32> {
        let clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        let caps = clients.iter().filter_map(Weak::upgrade);
        caps.map(|cap| match cap.load(Ordering::SeqCst) {
            0 => u32::MAX,
            fps => fps,
        })
        .max()
        .filter(|fps| *fps <= MAX_PAUSED_FPS)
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
    /// When the last start was sent. Rates count from start to start, so the
    /// wait for the first frame does not add to the period.
    started: Instant,
    /// When to send the next start.
    due: Option<Instant>,
    last: String,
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
            paused: false,
            started: Instant::now(),
            due: None,
            last: String::new(),
        }
    }

    async fn send(&self, method: &str, params: Option<Value>) {
        let session_id = self.session_id.as_deref();
        let sent = self.client.send_command_no_wait(method, params, session_id);
        let _ = sent.await;
    }

    /// Pauses after a published frame, unless the page is still, a client wants
    /// every frame, or `screencast_stop` ended the capture.
    // shortcut: a remote browser adds a round trip to each cycle, so the real
    // rate falls below `maxFps`; discount it if a provider needs the full rate.
    pub(super) async fn after_frame(&mut self, data: &str) {
        // A frame that was already on its way when the pause began.
        if self.paused {
            return;
        }
        self.due = None;
        let Some(fps) = self.demands.fps().filter(|_| self.last != data) else {
            return;
        };
        self.last = data.to_string();
        if *self.screencasting.lock().await {
            self.send("Page.stopScreencast", None).await;
            self.paused = true;
            self.due = Some(self.started + Duration::from_secs(1) / fps);
        }
    }

    /// Schedules another start, after Chrome refused the first one.
    pub(super) fn retry(&mut self) {
        self.due = Some(Instant::now() + RETRY);
    }

    /// Sends the pending start now: what the clients want may have changed, or a
    /// new page may have replaced the one Chrome refused to capture.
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

    pub(super) async fn resume(&mut self) {
        self.due = None;
        let repeated = !std::mem::take(&mut self.paused);
        if *self.screencasting.lock().await {
            if repeated {
                // Chrome refuses to start a screencast that is still active.
                self.send("Page.stopScreencast", None).await;
            }
            self.started = Instant::now();
            self.due = Some(self.started + RETRY);
            let params = Some(self.params.clone());
            self.send("Page.startScreencast", params).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_most_demanding_client_sets_the_rate() {
        let demands = CastDemands::default();
        assert_eq!(demands.fps(), None);
        let _slow = demands.register(5);
        let fast = demands.register(15);
        assert_eq!(demands.fps(), Some(15));
        let uncapped = demands.register(0);
        assert_eq!(demands.fps(), None);
        drop(uncapped);
        assert_eq!(demands.fps(), Some(15));
        fast.store(31, Ordering::SeqCst);
        assert_eq!(demands.fps(), None);
        drop(fast);
        assert_eq!(demands.fps(), Some(5));
    }
}
