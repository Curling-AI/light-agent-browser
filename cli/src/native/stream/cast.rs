//! Fork: captures at the rate the stream clients asked for. `maxFps` alone only
//! limits delivery, while Chrome keeps encoding every repaint. When every client
//! sets a low cap, the CDP loop stops the screencast after each frame and starts
//! it again when the next one is due.
//!
//! Invariant: every pause ends in a start, and a start that brings no frame is
//! repeated. A started screencast sends the current page first, so a change that
//! falls in a pause still arrives. If that frame equals the last one, the page is
//! still and the screencast stays on, waiting for the next change.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{broadcast, Mutex};
use tokio::time::Instant;

use super::cdp_loop::preserve_queued_non_frame_events;
use crate::native::cdp::client::CdpClient;
use crate::native::cdp::types::CdpEvent;

/// Above this rate the pause is too short to pay off.
const MAX_PAUSED_FPS: u32 = 30;

/// Wait before repeating a start that Chrome refused. It does that for a moment
/// while it replaces the page. Doubles up to `NO_FRAME` while it keeps refusing.
const REFUSED: Duration = Duration::from_millis(250);

/// Wait before repeating a start that brought no frame.
const NO_FRAME: Duration = Duration::from_secs(5);

/// What the stream clients want from the screencast.
#[derive(Default)]
pub(crate) struct CastDemands {
    /// One `maxFps` per connection. The connection owns it, so an aborted one
    /// withdraws its demand too.
    clients: std::sync::Mutex<Vec<Weak<AtomicU32>>>,
    /// The CDP session of an explicit `screencast_start`. It runs only while no
    /// client is connected: the stream ends it, and refuses one next to a client.
    explicit: std::sync::Mutex<Option<String>>,
    /// Held from the decision to start or stop an explicit screencast, or to take
    /// over from one, until Chrome answers and the result is registered. The
    /// `screencasting` flag has a lock of its own, which nobody holds during that
    /// wait, so a browser that went silent does not block who only reads the flag.
    pub(super) order: Mutex<()>,
}

impl CastDemands {
    pub(super) fn register(&self, max_fps: u32) -> Arc<AtomicU32> {
        let demand = Arc::new(AtomicU32::new(max_fps));
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        clients.retain(|client| client.strong_count() > 0);
        clients.push(Arc::downgrade(&demand));
        demand
    }

    pub(super) fn set_explicit(&self, session_id: Option<&str>) {
        *self.explicit.lock().unwrap_or_else(|e| e.into_inner()) = session_id.map(String::from);
    }

    pub(super) fn is_explicit(&self, session_id: &str) -> bool {
        let explicit = self.explicit.lock().unwrap_or_else(|e| e.into_inner());
        explicit.as_deref() == Some(session_id)
    }

    fn take_explicit(&self) -> Option<String> {
        let mut explicit = self.explicit.lock().unwrap_or_else(|e| e.into_inner());
        explicit.take()
    }

    /// The rate that satisfies every client, or `None` to never pause.
    pub(super) fn fps(&self) -> Option<u32> {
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

/// Ends the capture that runs, of the stream in `session_id` or an explicit one,
/// and registers whether the stream captures from now on. An explicit start is
/// refused as long as it does, so nothing else has to look for one.
pub(super) async fn end_capture(
    client: &CdpClient,
    session_id: Option<&str>,
    screencasting: &Mutex<bool>,
    demands: &CastDemands,
    next: bool,
) {
    let _order = demands.order.lock().await;
    let active = std::mem::replace(&mut *screencasting.lock().await, next);
    let explicit = demands.take_explicit();
    if active {
        let session_id = explicit.as_deref().or(session_id);
        let stop = client.send_command_no_params("Page.stopScreencast", session_id);
        let _ = stop.await;
    }
}

/// Pauses the screencast of one CDP session between frames.
pub(super) struct Pacer {
    client: Arc<CdpClient>,
    session_id: Option<String>,
    params: Value,
    demands: Arc<CastDemands>,
    paused: bool,
    /// The wait before the next start, if Chrome refuses this one.
    refused: Duration,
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
    ) -> Self {
        Self {
            client,
            session_id,
            params,
            demands,
            // The first `resume` starts the capture.
            paused: true,
            refused: REFUSED,
            started: Instant::now(),
            due: None,
            last: String::new(),
            ended: None,
        }
    }

    /// Pauses after a published frame, unless the page is still or a client wants
    /// every frame.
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
        let Some(fps) = self.demands.fps().filter(|_| self.last != data) else {
            return;
        };
        self.last = data.to_string();
        let session_id = self.session_id.as_deref();
        let stop = self
            .client
            .send_command_no_wait("Page.stopScreencast", None, session_id);
        let _ = stop.await;
        self.paused = true;
        self.ended = cast;
        self.due = Some(self.started + Duration::from_secs(1) / fps);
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
        self.refused = REFUSED;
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
        let repeated = !std::mem::take(&mut self.paused);
        // No tab is left, or the browser is gone. The loop starts over with the next.
        if self.session_id.is_none() || !self.client.is_transport_open() {
            return;
        }
        let session_id = self.session_id.as_deref();
        if repeated {
            // Chrome refuses to start a screencast that is still active. The
            // frames of the old one mostly come before the reply. They must not
            // count as an answer to the start below.
            let stop = self
                .client
                .send_command_no_params("Page.stopScreencast", session_id);
            let _ = stop.await;
            preserve_queued_non_frame_events(events, queued);
        }
        self.started = Instant::now();
        // The reply comes before the first frame, so waiting costs no time.
        let params = Some(self.params.clone());
        let start = self
            .client
            .send_command("Page.startScreencast", params, session_id);
        let wait = if start.await.is_ok() {
            self.refused = REFUSED;
            NO_FRAME
        } else {
            let longer = (self.refused * 2).min(NO_FRAME);
            std::mem::replace(&mut self.refused, longer)
        };
        // Counts from the reply, which a slow browser can take long to send.
        self.due = Some(Instant::now() + wait);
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
