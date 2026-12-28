# Live Streaming

Stream a session's viewport over WebSocket and drive it with remote input. This is what a remote preview or embedded dashboard connects to: the browser runs wherever the daemon runs (a sandbox, a container, a CI box), and the client renders frames and sends clicks back.

**Related**: [commands.md](commands.md) for full command reference, [SKILL.md](../SKILL.md) for quick start.

## Contents

- [Enabling the stream](#enabling-the-stream)
- [Connecting](#connecting)
- [Messages from the server](#messages-from-the-server)
- [Messages from the client](#messages-from-the-client)
- [Frame rate and staleness](#frame-rate-and-staleness)
- [Limitations](#limitations)

## Enabling the stream

Streaming is always available; the server binds an OS-assigned localhost port unless told otherwise.

```bash
agent-browser stream status --json     # Report enabled, port, connected (the browser, not viewers), screencasting
agent-browser stream enable            # Create the server (--port to pin one)
agent-browser stream disable           # Tear it down
```

`AGENT_BROWSER_STREAM_PORT` asks for a port when the daemon starts; if it is taken, the daemon binds a free one without failing, and a later `stream enable` without `--port` picks a new one. Read the real port from `<session>.stream`.

These variables set the default frame encoding. The daemon reads them once, at startup:

| Variable | Default | Notes |
|---|---|---|
| `AGENT_BROWSER_STREAM_QUALITY` | `80` | 0 to 100, clamped |
| `AGENT_BROWSER_STREAM_MAX_WIDTH` | the viewport | caps the frame of clients that set none, does not resize the page |
| `AGENT_BROWSER_STREAM_MAX_HEIGHT` | the viewport | same |

The live stream requests jpeg, since a `frame` message carries no format field. On Chrome, clients never receive the png frames of an explicit `screencast_start`, so the format does not change mid-stream. Measured on a busy page at 1280x720: quality 80 gives ~54 KB per frame, quality 20 gives ~25 KB, and quality 20 at 640x360 gives ~9 KB. An unusable value leaves the default.

Read the port from `stream status --json` rather than assuming one; the OS-assigned default changes per daemon.

## Connecting

Every connection to the port, WebSocket or HTTP, must send `Authorization: Bearer <token>`, or it gets a 401. The token is in `<session>.stream-token` in the socket directory, next to `<session>.stream` (the port), owner-only on Unix. Every start of the stream server (daemon start, `stream enable`) writes a new token, and a new port unless `stream enable --port` pins it (`AGENT_BROWSER_STREAM_PORT` only asks for one at daemon start and falls back to a free port when it is taken); `stream disable` removes both files. The socket directory is `AGENT_BROWSER_SOCKET_DIR`, else `$XDG_RUNTIME_DIR/agent-browser`, else `~/.agent-browser` (the temp dir's `agent-browser` without a home), plus `namespaces/<namespace>/run` under `AGENT_BROWSER_NAMESPACE`. The example assumes `~/.agent-browser` and the `default` session. Browsers cannot send the header, so open the preview UI through `agent-browser dashboard`, whose proxy adds it. The `Origin` rules below apply on top of the token: a custom viewer's reverse proxy must add the header, and a client that sends no `Origin` still needs the token. Anyone who can reach that proxy controls the browser, and the `Origin` check does not stop a client that sends no `Origin`. So keep the proxy on `127.0.0.1` and forward the original `Host`. A page on a public host gets a `403` even with the token: for remote access, use `agent-browser dashboard start --allowed-origins <origin>`. The proxy in front of the dashboard must always set `Host` to the public host, not copy it from the client: the dashboard skips its own token when `Host` is `localhost` or another loopback address, so anyone who reaches such a proxy could run commands.

```bash
DIR=~/.agent-browser   # the default socket directory
PORT=$(cat "$DIR/default.stream")
TOKEN=$(cat "$DIR/default.stream-token")
curl -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:$PORT/api/status"
```

Connect a WebSocket client to `ws://127.0.0.1:<port>`. Frame delivery starts automatically once a client attaches, so there is no subscribe message. Browser clients are checked by the `Origin` and `Host` of the upgrade: the `Origin` host and port must equal the `Host` the client connected to, on `localhost`, `127.0.0.1` or `[::1]` (the server itself listens on 127.0.0.1). A page on another port, a `file://` page (`Origin: null`) and any other origin get a 403. A custom viewer works when its page and the WebSocket share one authority (a reverse proxy that forwards the original `Host`); a proxy that rewrites `Host` fails. Clients that send no `Origin`, such as a server-side WebSocket client, are not restricted.

The same port serves the preview UI and `/api/` JSON routes (`tabs`, `status`, `sessions`, `models`, `chat`, `command`). They are same-origin only: a `GET` may omit `Origin` and `Referer` when `Host` is loopback, while every `POST` needs a loopback-matching `Origin` or `Referer`. Anything else gets a 403 with no CORS headers. `AGENT_BROWSER_STREAM_DISABLE_COMMAND=1` in the daemon's environment turns off `/api/command` (404 even with the token); the other routes stay behind the token. The daemon reads it when it starts, not from `stream enable`, so `agent-browser close` a running session before setting it.

## Messages from the server

Every message is JSON text with a `type` field.

- `frame`: a viewport image plus its metadata. Delivered latest-first (see below).

```json
{
  "type": "frame",
  "seq": 41,
  "data": "<base64-encoded-jpeg>",
  "metadata": {
    "deviceWidth": 1280, "deviceHeight": 720, "pageScaleFactor": 1,
    "offsetTop": 0, "scrollOffsetX": 0, "scrollOffsetY": 0,
    "timestamp": 1785038682238
  }
}
```

`seq` is a monotonic frame id, echoed back under ack pacing and stable across browser relaunches. `metadata.timestamp` is the capture time in epoch milliseconds, so `Date.now() - timestamp` is the age of the frame being drawn. The other message types:

- `status`: connection state, screencasting flag, viewport size, engine, recording flag. Sent once on connect and again on change.
- `tabs`: the current tab list, sent on connect when tabs are known. The browser decides when else it is sent:
  - Chrome, Lightpanda, and other CDP browsers: at the end of a command, and on change between commands. A popup, a navigation, a closed tab, or a new title arrives within about a second without a command. A change made while a command runs is sent when that command ends, but a title a script sets then can arrive up to about a second later. A command refused before it runs, `fill --sealed`, and `get origin` do not send the list. Lightpanda does not create a tab for a `target=_blank` link or `window.open`, so those popups never appear. If a remote browser takes more than 250 ms to answer, the list may show a page's address as its title, and miss later titles, until a command switches to that tab, such as `tab t1`. That resets the refs and the selected frame, even if the tab is already active, so run `snapshot` again after it. `get title` returns the title but does not update the list.
  - Obscura: as other CDP browsers, except that a title a script sets is not reported. The list keeps the title the page loaded with until a command switches to that tab.
  - Firefox: about once a second while a client is connected, even if nothing changed, and at the end of a command.
  - WebDriver sessions (Safari, iOS): the tabs are not reported.
- `url`: on Chrome, full-document, History API, and fragment navigation in the active tab's main frame. Child-frame and background-tab navigation is ignored.
- `console`: console events.
- `action`: on Chrome, Lightpanda (whose layout, and so `box`, is approximate), and other CDP browsers, sent just before the agent acts on the page, as `{"type":"action","kind":"click","box":{"x":140,"y":100,"width":120,"height":50},"timestamp":1785038682238}`. `kind` is `click`, `type`, `key`, `scroll`, `read` (a snapshot), `hover`, `select`, or `drag` (two messages, source then destination). `box` is in CSS pixels of the page's viewport, the same space as `input_mouse`: `x * pageScaleFactor / deviceWidth`, from the latest frame's `metadata`, is its fraction of the frame width (`deviceHeight` for `y`; sizes scale the same way), and an `input_mouse` point is the inverse. It can be off inside a same-origin iframe under CSS `zoom`. A point has zero size, and `null` means nothing has focus or the target could not be measured. It never carries the text, key, value, or selector. The action can still fail after it (`select`, `scroll`, and `snapshot` can be announced and then refuse the target), and input from stream clients is not announced.

In `tabs` and `url` messages, `[sealed]` replaces a value filled with `fill --sealed` in the title and the address, except for the values the search does not find, such as those with fewer than four characters ([commands.md](commands.md) lists them). The value is forgotten when the tab it was filled in closes, when the session closes, or when the daemon restarts, so another tab that still has it in its address shows it again. The `result`, `console`, and `page_error` messages still carry the value as it is, and a `clipboard` message still carries part of it if only that part was selected, so do not show the stream to anyone who must not see it.

Status, tabs, url, console, and action travel on an ordered channel: they are delivered in order and are never replaced by a newer message the way frames are. They are not unconditionally durable. A client that falls far enough behind can lag out of that channel and lose messages it never saw, so treat console output as a live feed, not an audit log. A client that lost messages gets the current tab list again.

## Messages from the client

```json
{"type": "input_mouse", "eventType": "mousePressed", "x": 40, "y": 40, "button": "left", "clickCount": 1}
{"type": "input_keyboard", "eventType": "keyDown", "key": "a", "text": "a"}
{"type": "input_touch", "eventType": "touchStart", "touchPoints": []}
{"type": "config", "maxFps": 10}
{"type": "config", "pacing": "ack"}
{"type": "ack", "seq": 41}
```

Input dispatches to the browser on a task of its own, separate from frame delivery, so a click is not queued behind a frame write. Events are sent to the browser without waiting for its reply, so a click stays responsive behind a burst of mouse moves. Ordering is preserved: press never overtakes move. Mouse, keyboard, and touch input also reset the daemon idle timer, so an actively driven preview is not shut down by the idle timeout.

`config` sets a per-client frame cap: 1 to 120, or `0` for uncapped (the default). It takes effect immediately, including when it loosens the cap. Each client's cap is its own; other connected clients are unaffected. A value above 120 is clamped to 120; a negative or non-numeric value is ignored, leaving the current cap in place. Neither rejects the connection.

On Chrome, a cap also lowers the browser's CPU use when every connected client sets one between 1 and 30. The server then pauses the capture between frames and follows the highest cap. On a remote browser, each pause adds round trips, so the real rate can fall below the cap when a whole cycle takes longer than the frame interval. One client that is uncapped or above 30 returns the capture to full rate for as long as it stays connected. A change made during a pause arrives when the capture starts again. If Chrome refuses that start, for example while it replaces the page, the server repeats it until Chrome accepts, so the change can arrive late. The status message keeps `screencasting: true` throughout. `screencast_start` fails with `Screencast already active` while any client is connected. With no clients, the server stops capturing, which also ends an explicit screencast right away. To get frames on Chrome, connect a stream client instead. Lightpanda, the default engine, sends no frames and `screencast_start` fails there, so use `--engine chrome`. On Chrome, after `stream disable`, `screencast_start` and `screencast_stop` succeed, but the daemon acknowledges the frames and discards them, and `/api/command` is gone with the server. `screencast_stop` fails with `No screencast active` when no explicit screencast runs, and it never ends the capture that feeds the clients. Obscura is different: there the stream captures nothing by itself. `screencast_start` works next to clients, they receive its frames, and it ends with `screencast_stop` or when the active tab changes.

On Chrome only, a client can also ask for its own `quality` (0 to 100), `maxWidth` and `maxHeight`, in pixels, in a `config` message or on the URL: `ws://127.0.0.1:<port>/?quality=50&maxWidth=640&maxHeight=360`. All clients share one capture, so the server uses the highest value of each field. A client that does not ask for a field counts with the daemon's value: the matching `AGENT_BROWSER_STREAM_*` variable, or else quality 80 and the viewport size. One client can therefore receive larger frames than it asked for, but never worse ones. Send `null` in a `config` message to return a field to the daemon's value. A quality outside the range is clamped, and any other unusable value is ignored. A change applies at once, even on a still page, and sends no status message. Each one restarts the shared capture, at most once per frame, so a client that follows the size of a panel should still wait until the resize ends. The opening frame, and the first one after a change, can still have the previous encoding. Pointer coordinates do not change, because `metadata.deviceWidth` and `metadata.deviceHeight` keep the page size.

`pacing` and `maxFps` can also be declared on the URL, which is the only way to have them cover the connection's opening frame: `ws://127.0.0.1:<port>/?pacing=ack&maxFps=10`. A `config` message sent after connecting still wins.

## Frame rate and staleness

The server holds only the newest frame per client and reads it at send time. A frame produced while an earlier one is still being written is skipped, not queued, so the application never builds a backlog.

Push pacing (the default) stops there, and the transport underneath is still ordered: frames already accepted by the socket are delivered in order, so a client that stalls drains whatever the kernel buffered before the writer blocked.

Ack pacing closes that gap. Send `{"type":"config","pacing":"ack"}` and the server keeps at most one frame in flight, waiting for `{"type":"ack","seq":N}` before sending the next. Every frame carries a monotonic `seq`; echo the one you finished rendering. Frames produced while an ack is outstanding replace each other and never reach the socket, so a client that stalls for ten seconds and resumes gets the current page, not ten seconds of history.

Under ack pacing one frame is in flight at a time, so the rate is one frame per transfer plus one acknowledgement round trip. Both the link's bandwidth and its latency bound it, and a link whose bandwidth-delay product exceeds a single frame goes underused. Ack pacing bounds one hop. With a proxy in the path, forward the renderer's acks; acks generated on receipt leave frames queued on the far side. Acks are cumulative, so acknowledging a newer id covers any older one. A client that opts in and then stops acking simply stops receiving frames; status, tabs, url, console, and action messages keep flowing.

The two settings compose: `pacing` bounds how much is in flight, `maxFps` bounds the rate. A constrained preview usually wants both.

## Limitations

- Localhost only. Exposing the stream beyond the machine is the embedder's job (tunnel, proxy, or port forward), and the same-origin rule applies to browser clients.
- Frames are images, not a video codec. Bandwidth scales with viewport size and page activity; cap the rate for constrained links.
- In push pacing the server cannot tell a slow renderer from a fast one beyond transport backpressure. Use ack pacing when that distinction matters.
