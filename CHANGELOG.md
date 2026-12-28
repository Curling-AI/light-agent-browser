# light-agent-browser

## 0.46.0

<!-- release:start -->
### Breaking Changes

- **The stream port needs a token** - Every WebSocket upgrade and HTTP route on a session's stream port now needs `Authorization: Bearer <token>`, and answers `401` without it. The daemon writes a new token to `<session>.stream-token`, next to `<session>.stream`, each time the stream server starts. `agent-browser dashboard` sends the token by itself, but a dashboard left running from an older version does not: run `agent-browser dashboard stop` after upgrading. `dashboard start` refuses to reuse a dashboard from another version, and `doctor` warns about it. Browsers cannot add the header to a page load or a WebSocket, so opening the stream port directly and custom viewers in a page now get `401`: use `agent-browser dashboard`, or a reverse proxy that adds the header. Anyone who can reach that proxy controls the browser, and the `Origin` check does not stop a client that sends no `Origin`. So keep the proxy on `127.0.0.1` and forward the original `Host`. A page on a public host gets a `403` even with the token: for remote access, use `agent-browser dashboard start --allowed-origins <origin>`. The proxy in front of the dashboard must always set `Host` to the public host, not copy it from the client: the dashboard skips its own token when `Host` is `localhost` or another loopback address, so anyone who reaches such a proxy could run commands (#54)
- **`screencast_stop` fails when the stream server already ended the screencast** - As before, the stream server, which is on by default, ends an explicit screencast right away when no stream client is connected. The `screencast_stop` that follows used to report success and now fails with `No screencast active`, on every browser that supports it. On Chrome, `screencast_start` also fails with `Screencast already active` while a client is connected. To get frames on Chrome, connect a stream client instead of starting an explicit screencast. Lightpanda, the default engine, has no screencast and sends no frames: use `--engine chrome`. On Chrome, after `stream disable` both commands succeed, but the daemon discards the frames, and `/api/command` is gone too (#60)

### New Features

- **Turn off `/api/command`** - With `AGENT_BROWSER_STREAM_DISABLE_COMMAND=1` set before the daemon starts, `/api/command` answers `404` even with the token. The other routes, including `/api/chat` and `POST /api/sessions`, stay available behind the token (#54)
- **Agent actions in the stream** - The stream sends an `action` message just before the agent acts, with its kind (`click`, `type`, `key`, `scroll`, `read`, `hover`, `select`, or `drag`) and the box of its target, so a viewer can draw a cursor over it. The message never carries the text, key, value, or selector. Chrome, Lightpanda, and other CDP browsers only (#58)
- **Quality and size per stream client** - A client can ask for its own `quality`, `maxWidth`, and `maxHeight`, in a `config` message or on the URL of the stream port. Through the dashboard, only the `config` message works. Clients share one capture, which uses the highest value of each field. A client that asks for nothing counts with the daemon's values, by default quality 80 and the viewport size, so one such client cancels the savings of the others. On an animated 1280x720 page at 15 fps, quality 50 at 640x360 took the traffic from 990 to 235 kB/s. Chrome only (#61)

### Improvements

- **`maxFps` lowers Chrome's CPU use** - When every stream client asks for 1 to 30 fps, the daemon pauses the screencast between frames instead of dropping frames that Chrome already produced. On an animated page at 15 fps, Chrome went from 66% to 39% of one core. Chrome only (#60)
- **Tab changes reach the stream between commands** - On Chrome, Lightpanda, and other CDP browsers, a popup, a navigation, or a new title now sends a `tabs` message while a client is connected, without waiting for the next command. Lightpanda opens no tab for a `target=_blank` link or `window.open`, so those popups send nothing, and Obscura does not report a title that a script sets. A client that fell behind and lost messages now gets the current list (#59)

### Bug Fixes

- **Sealed values in stream titles and addresses** - The `tabs` and `url` messages, `/api/tabs`, and text copied by a stream client show `[sealed]` in place of a value filled with `fill --sealed`. In every response and HAR file, the search now also finds values that the browser encoded only in part or as windows-1252 (`ã` as `%E3`), values whose line breaks changed, and values that overlap. Versions 0.44.0 to 0.45.1 missed those, so their HARs and logs may hold a value. On a windows-1252 page, two places still keep most of a value that has accented letters, because it is decoded as UTF-8 before the search: a HAR's `queryString`, and `multipart/form-data` and `text/plain` form bodies in a HAR and in `network requests`. The search is still a safety net, not a guarantee: it does not find a value written another way, such as `&` returned as `&amp;` by `get html`, `\u0026` in a server's JSON, or digits logged as a number, and a HAR is the only file it searches. It skips values with fewer than four characters, as before, and line breaks no longer count. The stream's `result`, `console`, and `page_error` messages still carry the value. The sealed fill section of the commands docs explains the limits (#59)
- **Stream clients that connect during a navigation get the page** - Chrome refuses to start a screencast while a page is being replaced, and that error was dropped, so some clients never got a frame of the new page. The daemon now repeats a refused start (#60)
- **`url` messages keep the fragment** - The message sent after a full navigation now includes the part after `#` (#59)
- **`dashboard stop` works after an upgrade on macOS** - Once an upgrade had deleted the old install directory, `dashboard stop` said that no dashboard was running, and an old daemon that had to be killed was skipped the same way and kept running. Both are now recognized by their process name. If the old `dashboard stop` already ran, it deleted the file that points to the dashboard, so the new one does not find it either: stop the process that listens on the dashboard port (4848 by default) with `kill $(lsof -ti tcp:4848 -sTCP:LISTEN)` (#54)

### Contributors

- @Miguel-MCM
<!-- release:end -->

## 0.45.1

### Bug Fixes

- **Clicks below a fixed header on Lightpanda** - Lightpanda ignores the `block` option of `scrollIntoView` and puts every click target at the top of the viewport, under a fixed or sticky header, so the click was refused as covered even when the target was already visible. The click now restores the requested alignment: a visible target stays where it is, and one outside the viewport is centered. A modal over the target still refuses the click, and Chrome scrolls as before (#55)

### Improvements

- **Upstream sync** - Merged upstream agent-browser's `main` at 04a1760c, which includes its v0.45.1, with a merge commit (#56). Highlights:
  - less latency on a warm browser and when the daemon starts (#3039);
  - `--capture flow` starts in the running browser instead of relaunching it, and refuses while a HAR recording is active (#2945);
  - safer flow runs: a cookie jar per run, parameters substituted by slot, ambiguous targets refused for writes, soft errors behind HTTP 200 detected, and `session_required` for a run without a login (#2937, #2938, #2939, #2940, #2941, #2969);
  - a boolean flag set to `false`, such as `--debug false`, overrides the environment in the daemon (#2935);
  - Chrome starts when agent-browser itself runs inside a macOS sandbox (#3037);
  - trace and profiler stop keep their events on busy pages (#2954);
  - downloads keep their filename across repeated events (#2952), and `chat` reads the whole piped prompt (#2949).
- **Dependencies with known advisories updated** - `zip` 9, `rustls`, `rand`, `serde_json`, and `url` in the CLI, and the npm packages of the docs, dashboard, examples, and benchmarks (#53)

### Contributors

- @m4n3z40
- @nickgs1337

## 0.45.0

### Bug Fixes

- **A navigation that runs out of time stops loading** - Against a site that accepts the connection and never answers, a navigation now ends when its deadline runs out, and the tab stops loading instead of loading behind the next command, so the session's next command runs at once (#50)
- **Eval scripts stop after 20 seconds** - `eval` passes V8 a 20-second run limit, which Chrome and Lightpanda both honor. A script stuck in a loop now returns an error that says it was stopped, and the page stays usable for the next command, instead of holding the session past the CLI's 30-second wait. Use `wait` to wait for an element or text (#50)

### Improvements

- **Upstream sync** - Merged upstream agent-browser's `main` at fd77245d with a merge commit (#51). Highlights:
  - an opt-in `--observe` flag that returns a delta snapshot after page-changing commands and waits, with the network and page errors they caused, and an `observe` parameter on the MCP tools (#2886, #2927, #2928, #2934);
  - snapshot deltas that render as readable diffs (#2929);
  - `--capabilities` and protocol-agnostic provider plugins (#2877);
  - an opt-in concurrent session limit (#2898);
  - machine-readable codes for engine and driver failures (#2921);
  - a cold Chrome start that no longer wedges the daemon, and one deadline for a navigation and its load (#2911);
  - snapshots scoped to an open modal dialog (#2894, #2910);
  - failed requests recorded in `network requests` and HAR (#2914);
  - remote CDP WebSockets tunneled through the environment proxy (#2895);
  - the documented action policy categories enforced across the CLI, daemon, and `--confirm-actions` (#2896);
  - Firefox now runs over WebDriver BiDi only, as upstream removed the Firefox RDP backend (#2873).
- **Captcha solve under action policies** - `captcha solve` is a named-only action: a policy that denies by default blocks it until the policy names it (#51)

### Contributors

- @m4n3z40

## 0.44.2

### Bug Fixes

- **Sealed values stay out of Chrome's profile** - Chrome writes what a form without a password field sends into its profile: the POST body into its session file, the fields into its autofill database, a GET form's URL into its history, and the pages into its cache. Without `--profile`, agent-browser now opens Chrome's pages in an off-the-record browser context, so none of that reaches the temporary profile on disk, including a value `fill --sealed` keeps out of every response. New tabs, popups, the `state save` scratch page, downloads, and permission grants use the same context, and a session that attaches over `--cdp` to such a local browser opens its pages there too. With `--profile` or `--extension`, Chrome keeps its default context and writes to the profile as before (#48)
- **Sealed fill on Lightpanda accepts fields in a line** - Lightpanda gives an input no width, so the button or label that follows a field starts on top of it, and `fill --sealed` refused visible fields, such as a password next to its sign-in button or a lone one-time code field, as `not_visible` (`covered`). On Lightpanda a field now counts as covered only when the element at its center sits in an overlay with `position: absolute` or `fixed` that takes pointer events and is not the field's own label (#48)

### Contributors

- @m4n3z40

## 0.44.1

### Improvements

- **Captcha solver in its own MCP profile** - `agent_browser_captcha_solve` moves from the `state` tools profile to a new `brightdata` profile that holds only that tool, because only a `-p brightdata` session can answer it. Enable it with `agent-browser mcp --tools core,brightdata`; `--tools all` still includes it. `agent_browser_tools_profiles` and `agent-browser mcp --help` list the new profile (#46)

### Contributors

- @m4n3z40

## 0.44.0

### New Features

- **Sealed fill** - `fill <selector> --sealed --origin <origin>` fills a secret, such as a password, a card, or an identity number, that the caller passes on stdin and must not show to whoever reads the page, such as an AI agent. The fill is refused unless the field's frame has exactly that origin and the field takes text and is visible: not hidden, not zero-size, not disabled or readonly, and not covered by another element. The filled field is then sealed. The snapshot shows `[sealed]` instead of its value, and `get value`, `get text`, `get html`, and `get attr` on it are refused with code `sealed`. `eval`, `wait --fn`, `addscript`, and `addinitscript` are refused with code `sealed_page` until the main frame navigates. Screenshots draw the field masked. Every response, console message, request log, HAR, and recorded flow has the value replaced by `[sealed]`, also URL-, form-, and JSON-encoded. The value stays in the daemon's memory until its tab closes. Refusals carry stable codes: `origin_mismatch` (with `data.origin`), `not_visible` (with `data.reason`), `not_fillable`, `stale_ref`, `no_value`, and `unsupported` on Firefox and WebDriver backends. It works on Chrome and Lightpanda. MCP has no sealed fill, because the value must come from a trusted caller and not from a model's tool arguments (#44)
- **Field origin** - `get origin <selector>` returns the origin of the field's frame, whether the field is visible, the reason when it is not, and the field's tag, type, and autocomplete, so a caller can check both before it fetches a secret. MCP has it as `agent_browser_get_origin` (#44)

### Improvements

- **Password values stay masked** - `get value` on a password field returns `********`, and the screenshot renderer masks password fields with a fixed `********` instead of one star per character, so a reader no longer learns a password or its length (#44)

### Contributors

- @m4n3z40

## 0.43.0

### New Features

- **Captcha solve on the Bright Data provider** - `captcha solve [--timeout <ms>]` asks the Browser API's solver to solve the captcha on the active page, with Bright Data's `Captcha.solve` CDP command, and prints its answer: `solve_finished`, `solve_failed`, `not_detected`, or `invalid`, with the captcha's type when the solver gives it. The Browser API solves the captchas it meets while a page loads; this is for one a page shows after it loaded, such as a challenge a script brings up a moment later. Once the solver solves a captcha, Bright Data submits its form, so the page usually moves on. The command waits up to 60 seconds by default and looks for a captcha for up to 30 of them. Any other browser has no solver, and the command fails with an error that says it needs a `-p brightdata` session. MCP has it as `agent_browser_captcha_solve` (#41)

### Improvements

- **Upstream sync** - Merged upstream agent-browser's `main` after v0.45.0 with a merge commit (#43). Highlights: Chrome and Firefox launch with smooth scrolling off, and `--smooth-scrolling` turns it back on (#2830); `scroll` and `scrollintoview` move in one jump, follow the frame selected with `frame`, and `scroll` reports the movement it measured (#2831); input commands on Chrome and Firefox return after the scrolling they started settles (#2832, #2833); snapshot refs survive back and forward navigation from the back-forward cache (#2772) and work on the WebDriver backends (#2754); a new tab becomes the active tab only when the active tab opens it during a click, a key press, `eval`, or another command that sends input or script (#2603); the credential origin guard also covers the default login navigation (#2835); `Meta+a` selects all on macOS and `press` recovers when a dialog opens (#2838); and an experimental `poppy join` command (#2650)
- **Human mode keeps smooth scrolling** - A person's Chrome animates its scrolls, so a `--human-mode` session keeps smooth scrolling on instead of taking the new default (#43)

### Contributors

- @m4n3z40

## 0.42.0

### New Features

- **Human mode** - `--human-mode`, or `AGENT_BROWSER_HUMAN_MODE=1`, makes a session's input look like a person at a desktop Chrome, for sites whose anti-bot checks watch how input arrives. A click on a ref lands on a random point in the middle 40% of the element after a pause, with the button held 55 to 140 ms. `type` and `fill` press a key for each character a US keyboard types, 40 to 120 ms apart, and `scroll` moves the pointer over the target and turns the wheel. The session runs on Chrome with the coherent fingerprint: an unset engine resolves to Chrome, and `--engine lightpanda`, `firefox`, or `obscura` is refused. Human input is slow: on Chrome 158, a click, a fill, a type, and a scroll took 4.6 s instead of 46 ms, so turn it on only for sites that need it. MCP accepts the flag in `extraArgs` (#39)
- **Bright Data Browser API provider** - `-p brightdata` attaches to Bright Data's Browser API, a remote Chrome on Bright Data's residential network with its own fingerprints, unblocking, and CAPTCHA solving, for sites that block datacenter and proxy addresses even in Chrome. Set `BRIGHTDATA_BROWSER_WS` to the zone's endpoint, or `BRIGHTDATA_BROWSER_AUTH` to the zone's `USERNAME:PASSWORD`, and `BRIGHTDATA_BROWSER_COUNTRY` to pick the exit country. The credentials go in an `Authorization` header, never in the URL agent-browser reports. A session browses one domain: opening another fails with an error that says to run `close` first. The CLI waits longer for the Browser API's slow page loads instead of failing with `Resource temporarily unavailable`, and reads CDP errors whose code is a string, as Bright Data's refusals send, instead of reporting a malformed response (#38)

### Bug Fixes

- Fixed **coherent Chrome sending no client hints** - With `AGENT_BROWSER_COHERENT_CHROME=1`, Chrome launched with a `--user-agent` flag sends no `Sec-CH-UA` headers and leaves `navigator.userAgentData.brands` empty, which a real Chrome never does. Coherent sessions now report the brands, full versions, and platform details a real Chrome of the same build sends, on the first tab and on every tab they open, and the User-Agent fix now covers macOS and Windows as well as Linux. A User-Agent set with `--user-agent` still wins, without client hints. A popup's first request still goes out without client hints, before the daemon attaches to it (#36)

### Contributors

- @m4n3z40

## 0.41.0

### New Features

- **Several tabs on Lightpanda** - `tab new`, `click --new-tab`, `tab <ref>`, `tab list`, and `tab close` now work on Lightpanda, from the CLI and from MCP, instead of failing with "Lightpanda opens one page per session". Each tab keeps its own page and JavaScript state, the tabs share cookies and storage, and background tabs keep running at full speed. Session setup such as `--allowed-domains` and `--headers` applies to new tabs, and `tab <targetId>` accepts Lightpanda target ids. Three things still need Chrome, and each now fails with an error that says what to do: a link with `target=_blank` or a page's `window.open` does not create a tab (use `click --new-tab`), `window new` cannot open an isolated window, and `tab keep frozen` cannot freeze a tab. Tabs need Lightpanda 1.0.4 or newer; an older build refuses a second tab with an error that says to run `agent-browser install` (#32)

### Improvements

- **Lightpanda 1.0.6** - `agent-browser install` now downloads Lightpanda 1.0.6 instead of 1.0.0 (#31). Run it after upgrading: until then the installed 1.0.0 keeps working, with one tab per session. Lightpanda's own screenshots now place the page text where its layout puts it, but they still draw no styles, images, or form controls, so `--screenshot-renderer auto` keeps rendering Lightpanda pages in Chrome
- **Upstream sync** - Merged upstream agent-browser v0.44.0, v0.45.0, and the fixes published after it with a merge commit (#31). Highlights: a Firefox engine over WebDriver BiDi (`--engine firefox`, or attach with `--cdp`) (#2205, #2227), a Ladybird provider (#2721), refs from a replaced document fail instead of acting on the wrong element (#2685), `fill`, `type`, `check`, `uncheck`, and `select` check their target first (#2687), `frame` resolves iframes by selector or ref and commands run inside the selected frame (#2737, #2738, #2739), an allowlist that lists no domain is an error (#2683), MCP tool arguments can no longer be read as global flags (#2681), and `install --with-chrome` works on Linux ARM64 (#2773)
- **Engine docs** - The help, docs, and core skill list `firefox` next to the Lightpanda default, and no longer say Lightpanda has no layout engine: it does not paint pages, which is why screenshots go through Chrome (#31)

### Contributors

- @m4n3z40

## 0.40.1

### Bug Fixes

- Fixed **`click`, `dblclick`, `hover`, and `check` on a ref failing on Lightpanda** - The upstream sync in 0.40.0 brought a check that confirms each ref click with the browser before pressing (vercel-labs/agent-browser#2611). It relies on `DOM.getNodeForLocation`, which Lightpanda does not implement, so these commands failed with `Cannot confirm which element would receive a click` from the CLI and from MCP. On browsers without that method, the check now uses `document.elementFromPoint` in an isolated world, which names the same element Lightpanda delivers the press to. Commands that take a CSS selector were not affected (#29)

### Contributors

- @m4n3z40

## 0.40.0

### Bug Fixes

- Fixed **a false outdated-Chrome warning on every Lightpanda session** - Upstream's new check compares the browser's reported version with Chrome's stable release. Lightpanda reports a fixed `Chrome/124` product, so each Lightpanda session warned about hundreds of CVEs that do not apply to it. Lightpanda sessions are no longer checked; Chrome sessions still are (#26)

### Improvements

- **Upstream sync** - Merged upstream agent-browser v0.40.0 through v0.43.0 and the fixes published after it with a merge commit (#26). Highlights: saved flows (experimental) record a task once and replay its requests (#2236), unknown command flags are rejected (#2665), `click` and `dblclick` take `--button` and `--modifiers` (#2594), `select` drives custom ARIA comboboxes (#2592), `tab keep live` and `tab keep frozen` control background tabs (#2624, #2627), each session gets one daemon under a spawn lock (#2648), the daemon decides session reuse and relaunch in one place (#2396), and Chrome sessions warn when the browser is behind stable with later CVE fixes (#2309)
- **Packaging** - Upstream now publishes its binaries as `@agent-browser/cli-*` npm packages (#2150). light-agent-browser keeps bundling every platform binary in its own package. With upstream's new launcher, the global `agent-browser` command links to the native binary on its first run when the package manager blocks install scripts, as npm 12, pnpm, and Bun do by default (#26)
- **Core skill and README** - Both follow upstream's shorter layout and keep the Lightpanda guidance: stay on Lightpanda, one page per session, `file://` pages, and the screenshot renderer (#26)

### Contributors

- @m4n3z40

## 0.39.7

### New Features

- **Coherent Chrome (`AGENT_BROWSER_COHERENT_CHROME=1`)** - Off by default. With the variable set, Chrome launches without the markers that give headless away to anti-bot checks: the Linux headless User-Agent drops `HeadlessChrome` (set with `--user-agent` at launch, so popups and service workers get it too), and the screen matches the window through `--screen-info`, sized from the last explicit `--window-size`, else the viewport, else 1920x1080. Flags the user passes still win. macOS and Windows keep the stock User-Agent, since a Linux one would contradict `navigator.platform` (#24)

### Bug Fixes

- Fixed **the Chrome version query hanging when a launcher leaves a child holding stdout** - the read now runs under the same 10s deadline as the process, in `doctor` too, and Chrome launches with its stock User-Agent when no version comes back (#24)

## 0.39.6

### New Features

- **`file://` pages on Lightpanda** - Lightpanda refuses every scheme but http(s), so opening a local file used to relaunch the session with Chrome. `open file:///path/page.html` now stays on Lightpanda: the daemon serves the page, its scripts, stylesheets, images, links, and folder listings from disk through a reserved host (`http://file.agent-browser.invalid/...`) that never leaves the machine, and `open`, `get url`, `back`, and `tab list` show the `file://` URL. Pages can only load files from the folders the session opened (403 elsewhere, `..` and symlinks resolved first); `--allow-file-access` lifts that limit and no longer forces Chrome. Screenshots and PDFs of local pages read their stylesheets and images from the same folders. Local `.pdf` files still relaunch with Chrome, since Lightpanda has no PDF viewer (#20)

### Bug Fixes

- Fixed **a command right after `close` failing with `Invalid response: EOF`** - `close` answered before the daemon exited, and the daemon kept accepting connections meanwhile, so an `open` sent right after it reached the dying daemon. The CLI now waits for the daemon to exit after a successful `close` (about 0.13s), so the next command starts a fresh one. Upstream tracks the same bug as vercel-labs/agent-browser#2134 (#21)
- Fixed **`tab new` and `click --new-tab` on Lightpanda failing with a raw `TargetAlreadyLoaded` CDP error** - Lightpanda serves one page per session. Both commands now refuse up front with an error that suggests `open <url>`, a separate `--session`, or `--engine chrome`, and leave the session's refs untouched (#21)

### Security

- **MCP renderer URLs come from the server only** - The MCP `screenshot`, `pdf`, and `diff_screenshot` tools accepted a renderer URL in their `renderer` argument, which let an MCP caller send the page's DOM and cookies to any host. The argument now accepts `auto`, `chrome`, or `native`; set a renderer URL with `AGENT_BROWSER_SCREENSHOT_RENDERER` or `screenshotRenderer` in the server's config. This follows upstream's rule that MCP callers cannot change network access (#22)

### Improvements

- **Upstream sync** - Merged upstream agent-browser v0.39.2 and the fixes published after it with merge commits (#19, #22). Highlights: `click` fails on hidden, disabled, or off-viewport elements instead of reporting success (#2173), an unreadable policy file denies actions (#2179), MCP rejects undeclared tool arguments (#2175) and `extraArgs` flags that change network, file, policy, or host access (#2181), an auto-discovered `./agent-browser.json` can no longer set `executablePath`, `args`, or `plugins` (#2180), the inspect WebSocket rejects other origins (#2182), the daemon only signals its own processes (#2183), `--cdp` sessions keep the attached browser across commands (#2155), ambiguous stale refs fail instead of picking another element (#2145), and commas inside `--args` values are kept (#2141)

### Contributors

- @m4n3z40

## 0.39.5

### Improvements

- **Core skill: Lightpanda first, one Chrome session** - The engine guidance said to pass `--engine chrome` "for sites that need full Chrome fidelity", and models read it as a default: in a Kubernetes deployment most Chrome launches came before Lightpanda was tried, with up to six Chrome sessions alive in one pod. The core skill now says to stay on Lightpanda, to switch only after a page fails or renders blank or broken there (or for recording, streaming, or WebMCP), that switching a running session's engine loses the open page, and to keep a single Chrome session, opening more pages with `tab new` (#18)
- **Core skill: memory in long loops** - New troubleshooting entry: a single-page app driven in one tab for hours can keep growing (one tab reached 1.8 GB of heap after 50 minutes of scripted clicks); reload it every few dozen iterations (#18)

### Contributors

- @m4n3z40

## 0.39.4

### Bug Fixes

- Fixed **a capture with no page reporting "The page has no document to render"** - On a Lightpanda session with no open page, `screenshot` and `pdf` now say no page is open and to run `open <url>`. The usual cause was a background daemon restart: `AGENT_BROWSER_DEBUG` and the other daemon settings are part of its configuration, so a command run with a different value restarts it and closes the page. A failed command that restarted the daemon now says so in its error (before, only successful responses got `restartedBackground`), and a settings-change restart warns on stderr like a version mismatch does (#15)

### Improvements

- **Upstream sync** - Merged upstream agent-browser main with a merge commit (#16): an error when the domain filter blocks a redirect (#2114), paused requests no longer dropped when the CDP broadcast lags (#2110), and native E2E without live sites or the Obscura binary (#2113). The fork's per-session event buffer for the renderer stays: upstream's lossless taps only see broadcast events

### Contributors

- @m4n3z40

## 0.39.3

### Improvements

- **Upstream sync** - Merged upstream agent-browser v0.39.1 with a merge commit, so the fork no longer shows as behind `vercel-labs/agent-browser`. Upstream v0.39.1 only ships #2085 (no re-send of mutating commands after a lost response), which light-agent-browser already includes since 0.39.2. No behavior change

### Contributors

- @m4n3z40

## 0.39.2

### Bug Fixes

- Fixed **Chrome refusing to start in a hardened Kubernetes pod** - A non-root pod under containerd with cgroup v2 has none of the container markers the sandbox check looked for (`/.dockerenv`, `/run/.containerenv`, a `kubepods` cgroup path), so Chrome kept its sandbox, found no user namespaces and exited, and `renderer serve` crash-looped. `KUBERNETES_SERVICE_HOST` now counts as a container marker (#12)
- Fixed **commands running twice after a lost response** - A response lost after the request reached the daemon (EOF, reset, read timeout) was retried up to 5 times, so `click`, `fill`, `eval` or a navigation could run twice. Mutating and launch commands now fail with code `outcome_unknown`; read-only actions still retry (upstream #2085, #11)

### Contributors

- @m4n3z40

## 0.39.1

### Bug Fixes

- Fixed **an empty `AGENT_BROWSER_ENGINE` relaunching the browser** - The CLI read `AGENT_BROWSER_ENGINE=` as an engine choice, so every command sent a launch for the default engine. A session moved to Chrome for a `file://` page was relaunched back to Lightpanda on the next command and landed on `about:blank`. Empty now counts as unset in the CLI, as it already did in the daemon (#9)

### Contributors

- @m4n3z40

## 0.39.0 (light-agent-browser)

### Breaking Changes

- **`renderer serve` requires a token off loopback** - The service refuses to listen on a non-loopback address unless `AGENT_BROWSER_RENDERER_TOKEN` or `AGENT_BROWSER_RENDERER_HMAC_KEY` is set, because render requests carry page cookies. Pass `--allow-unauthenticated` to keep the old behavior (#5)

### New Features

- **Hardened renderer service** - `agent-browser renderer serve` now treats requests as untrusted: page scripts stay off, every subresource is checked and only http(s) to public addresses loads (cloud metadata, loopback and private networks are blocked), renders have an 85s deadline, viewports are capped, Chrome is recycled every 200 renders (`--recycle-after`) (#5)
- **Live captures for charts** - Pages with a visible `<canvas>` (Chart.js, ECharts) or a chart that measures its own SVG (ApexCharts, Google Charts) are captured by a short-lived local Chrome that runs the page (`renderer: chrome-live`, `rendererReason`). With a remote renderer, local pages (`file://`, localhost, private addresses) are captured live too. When a live capture is needed but no Chrome is installed, the command warns (`rendererWarning`) (#6)
- **`file://` with Lightpanda** - Navigating to a `file://` URL relaunches a default-engine session with Chrome; an explicit `--engine lightpanda` fails with a hint instead. An empty `AGENT_BROWSER_ENGINE` counts as the default, so an orchestrator can clear an engine an image pinned (#6)
- **Per-caller renderer tokens, limits and metrics** - `renderer serve` accepts per-caller HMAC tokens (`AGENT_BROWSER_RENDERER_HMAC_KEY`, `agent-browser renderer token <caller>`), limits each caller's concurrent and per-minute renders with `429` and `Retry-After`, exposes `GET /metrics`, and logs one JSON line per request (#7)

### Improvements

- **Based on agent-browser 0.39.0** - Includes upstream 0.39.0: the experimental Obscura engine, private CA trust for CLI HTTPS requests, and the snapshot, auto-connect and daemon fixes listed under 0.39.0 below

### Contributors

- @m4n3z40

## 0.38.3

### New Features

- **PDFs through the renderer** - With Lightpanda, `agent-browser pdf` now prints the page through the same Chrome renderer as screenshots (local or `agent-browser renderer serve`), so PDFs keep the page's layout, styles, and form values instead of Lightpanda's text-only output. `--screenshot-renderer` applies to PDFs too, `native` keeps the text-only PDF, and the MCP `agent_browser_pdf` tool accepts `renderer` (#3)

### Improvements

- **Renderer version check** - A renderer service that predates PDF support now fails with a clear "update the renderer service" error instead of saving an image as a PDF (#3)
- **Trusted publishing** - Releases publish to npm through npm trusted publishing instead of a long-lived token (#2)

### Contributors

- @m4n3z40

## 0.38.2 (light-agent-browser)

### New Features

- **First light-agent-browser release** - Published to npm as `light-agent-browser`, a fork of agent-browser 0.38.2. It installs the same `agent-browser` command and keeps upstream commands, flags, environment variables, and config files
- **Lightpanda as the default engine** - Local launches use Lightpanda unless `--engine` is set. Chrome is used automatically, with a warning, on Windows, when Lightpanda is not installed, with a non-Lightpanda `--executable-path`, or with Chrome-only options such as `--headed`, `--profile`, and `--extension`
- **Lightpanda install** - `agent-browser install` downloads Lightpanda 1.0.0 (`AGENT_BROWSER_LIGHTPANDA_VERSION` overrides it). `--with-chrome` also installs Chrome, and `--engine chrome install` keeps the Chrome-only install
- **Visual screenshots for Lightpanda** - Screenshots render the current Lightpanda DOM, cookies, and viewport in Chrome, with selector, full page, annotation, and JPEG support. `--screenshot-renderer` (or `AGENT_BROWSER_SCREENSHOT_RENDERER`) selects `auto`, `chrome`, `native`, or a remote renderer URL
- **Shared screenshot renderer** - `agent-browser renderer serve` runs the renderer as an HTTP service with bearer token auth (`AGENT_BROWSER_RENDERER_TOKEN`), plus a container image and Kubernetes example in `docker/renderer/`

### Improvements

- **Upgrade** - `agent-browser upgrade` installs `light-agent-browser@latest`
- **Response warnings** - Warnings now print for every command, including `open`

### Contributors

- @m4n3z40

## 0.39.0

### New Features

- Added an experimental **Obscura engine** (`--engine obscura`), launched and cleaned up locally like Chrome with bounded startup and CLI/MCP support. Obscura still has accessibility and rendering gaps, so review the engine page before choosing it (#1876)
- Added **private CA trust for CLI HTTPS requests** so `read`, `install`, `upgrade` and `doctor` work behind TLS inspection. `--ca-cert` now applies to them on every platform, the new `--use-system-ca` uses the operating system trust store, and `SSL_CERT_FILE` is a fallback. Certificate verification always stays on (#2006)

### Bug Fixes

- Fixed **selector-scoped snapshots** (`snapshot -s`) so elements under ignored wrappers are no longer printed twice and shadow root content of a selected custom element is no longer dropped (#2043)
- Fixed **`--auto-connect`** to wait up to 30s while Chrome 144+ shows the remote-debugging prompt, so it no longer opens repeated prompts or fails with "No running Chrome instance found" (#2026)
- Fixed **daemon responsiveness during long commands** so it keeps accepting connections, including `close`, while a command holds the state lock, and a SIGTERM sent in that window is no longer lost (#2059)

### Documentation

- Migrated the **docs site** to Geistdocs (#1887)

### Contributors

- @NamanSatish
- @Railly
- @SGavrl
- @SUSINDRAREDDY
- @godtail
- @jadenfix
- @niieani

## 0.38.2

### Bug Fixes

- Fixed **auth vault login** to pick usable controls when hidden duplicates exist, and to bind credential entry to the selected field so replaced fields or redirected focus are rejected before submitting (#2014)
- Fixed **chat mode** to allow `webmcp`, `skills`, and other top-level browser commands, so the model uses page WebMCP tools instead of falling back to `eval` (#2015)
- Fixed **Kernel profiles** so `KERNEL_PROFILE_NAME` sessions send the profile as an object instead of failing with a 400, and added `KERNEL_PROFILE_SAVE_CHANGES` to opt into saving changes back (#2004)
- Fixed **Chrome freezing after launch** by draining its stderr for the browser's lifetime, so a full log pipe no longer blocks the browser (#2003)
- Fixed **Browser Use** by switching to Cloud V4, which creates, attaches to, and stops the same browser with bounded timeouts (#1879)
- Fixed **Vercel Sandbox shared memory detection** by measuring `/dev/shm` capacity and adding `--disable-dev-shm-usage` below 256 MiB, so Chrome no longer terminates renderers on the undersized mount (#1890)

### Improvements

- Upgraded the **eve integration** from eve 0.47.3 to 0.57.0, so apps on eve 0.50 and later build again (#1945)

### Documentation

- Updated the **contact sheet example** with the loading-flash demo output (#1871)

### Contributors

- @Railly
- @benjamincanac
- @boatri
- @luxleader
- @petehunt
- @robertjamesprior
- @simonellefsen
- @zyz619963502zyz

## 0.38.1

### Bug Fixes

- Fixed **recording cursor and mouse movement timing** so cursor rendering stays synchronized with page content during drags and timed mouse moves (#1869)

### Documentation

- Added Vercel Labs product and project status badges to the README (#1868)

### Contributors

- @ctate
- @Railly

## 0.38.0

### New Features

- Added **conditional screenshots** with `screenshot --if-changed` to skip unchanged captures and `--threshold <0-1>` to tolerate small pixel differences. Screenshot history is scoped to each tab and capture mode, and unchanged captures omit the image path to save tokens (#1813)
- Added **automatic snapshot deltas** with `snapshot --delta`, which returns a full baseline followed by an unchanged revision or compact structural changes. Use `--full` to refresh the baseline (#1811)
- Added **persistent snapshot refs** for surviving DOM elements across same-document changes. Replaced elements and navigated pages or iframes invalidate their refs without recycling identifiers (#1812)
- Added **human-like pointer movement** with session `--input-mode`, per-action `--human` for clicks and drags, and reproducible curved `mouse move` paths (#1810)
- Added **recording presentation tools**: `--cursor` renders an animated pointer and click ripple, while `--contact-sheet` saves a timestamped PNG summary of visual changes (#1807, #1808)
- Added **stateful auth vault login** with `auth login --no-navigate`, which fills an already prepared login page after verifying its origin against the credential URL (#1771)
- Added **WebMCP catalog updates** to normal browser responses. Concise, content-bounded summaries appear on initial discovery and catalog changes, while full schemas remain opt-in (#1842)

### Improvements

- Improved **recording frame timing** by holding the latest Chrome frame between repaints so the output duration follows the requested frame rate (#1806)

### Bug Fixes

- Fixed **CDP transport recovery and shutdown** so malformed transport messages do not strand unrelated commands and failed initialization disconnects cleanly (#1739)
- Fixed **dropdown label matching** to normalize whitespace, including non-breaking spaces, when selecting options by visible label (#1736)

### Documentation

- Clarified **reliable browser wait strategies** by recommending page-specific selectors, text, URLs, or JavaScript conditions and reserving `networkidle` for pages known to become quiet (#1834)

### Contributors

- @ctate
- @Railly
- @mauricioantolin
- @mecampbellsoup
- @evrenverse
- @judegao
- @petehunt

## 0.37.1

### Bug Fixes

- Fixed **Windows headless Chrome desktop artifacts** by isolating owned headless Chrome on a private desktop and ensuring its process tree is cleaned up when the daemon exits or is forcibly terminated. Headed and externally connected browsers retain their existing desktop behavior (#1498, #1820)

### Contributors

- @ctate

## 0.37.0

### New Features

- Added **higher-quality video recording**: `record start` and `record restart` now capture the current active page at 30 fps by default, support `--fps 1-60`, use `Page.startScreencast` for smoother motion, and preserve wall-clock timing. WebM and MP4 output are documented, and `doctor` reports the ffmpeg recording dependencies (#1763, #1776, #1778)
- Added **WebMCP availability output** so navigation responses advertise when a page exposes allowed WebMCP tools, including availability metadata for CLI, JSON, and MCP clients (#1760)
- Added **session setup inheritance for new tabs**. Tabs opened with `tab new` or through page clicks now inherit the active session's headers, credentials, user agent, locale, timezone, geolocation, offline mode, routes, color scheme, and init scripts before their first navigation (#1777)

### Bug Fixes

- Fixed **recording startup validation** so missing ffmpeg, extensionless output paths, and invalid recording options fail before browser or recording state changes. Failed replacements preserve the active take, and ffmpeg errors now include useful diagnostics (#1778)
- Fixed **recording navigation state** so URL navigation during recording clears stale element refs, frame scope, and page WebMCP state like normal navigation (#1776)

### Contributors

- @jamesvclements
- @ctate
- @Railly

## 0.36.0

### New Features

- Added experimental **WebMCP support** for discovering and invoking tools provided by the current page, including frame-aware tool selection, detached results, cancellation, bounded metadata and output handling, and an opt-in MCP tool profile. WebMCP is enabled by default for locally managed Chrome and can be disabled with `--no-webmcp` or `AGENT_BROWSER_NO_WEBMCP`.
- Added a **WebMCP generation skill** that helps agents expose existing page workflows as validated page tools while recording safety constraints, deterministic checks, and fallback behavior.

### Improvements

- Updated the **eve integration** to 0.47.3 and raised its compatibility floor to 0.39.1.
- Updated **brace-expansion dependency resolutions** across the project lockfiles.

### Bug Fixes

- Removed the obsolete **Lightpanda session timeout** argument so launches use the current supported server options.

### Contributors

- @ctate
- @Railly
- @anupamme
- @arrufat

## 0.35.2

### Security

- Hardened **dashboard origin validation and reverse-proxy access** with same-origin provenance enforcement that defends against DNS rebinding, form/header smuggling, and cross-origin requests. Reverse-proxied origins now require exact HTTPS allowlisting and generated token authentication, while tokenless IPv4 and IPv6 loopback access remains supported. Dashboard options are validated strictly, and CLI and MCP lifecycle behavior is aligned (#1738)

### Bug Fixes

- Fixed **root remote CDP WebSocket URLs with query strings** to insert the required slash before the query while preserving the encoded query (#1735)

### Contributors

- @ctate
- @Railly

## 0.35.1

### Bug Fixes

- Fixed **Windows ARM64 launcher selection** to prefer a native ARM64 executable when present and fall back to the published x64 executable through Windows emulation when it is not (#1725)
- Fixed **stream URL tracking** to emit active main-frame URL updates for full-document, History API, and fragment navigation, while rebinding correctly after active-tab changes and ignoring child-frame or background-tab navigation (#1682)
- Fixed **snapshot diff element references** by resetting ref numbering for each diff, invalidating refs across URL navigations, and preserving the previous refs when a diff fails (#1719)

### Improvements

- Updated **Rust dependencies** to `rustls-webpki` 0.103.13 and `quinn-proto` 0.11.17 (#1723, #1720)

### Contributors

- @ctate
- @Railly
- @Angelmmiguel
- @anupamme
- @nexxusbruno-ship-it

## 0.35.0

### New Features

- Added **private proxy CA trust for locally launched Chromium on Linux**. Use `--ca-cert <path>`, `AGENT_BROWSER_CA_CERT`, or `caCert` in config and MCP to import a PEM bundle or DER certificate into an isolated NSS trust store without disabling hostname, validity, or unrelated-authority verification. The effective CA persists across commands in a running session, equivalent certificate content reuses Chromium, and `--no-ca-cert` explicitly clears retained trust. Unsupported launch modes and conflicting CA options return actionable errors (#1669)

### Improvements

- Added a bundled **protected Vercel deployments skill** that guides agents through short-lived Trusted Sources OIDC authentication, authorized automation bypasses, and explicit human handoffs for dashboard-only configuration (#1705)

### Contributors

- @Railly
- @ctate
- @bilby91

## 0.34.0

### New Features

- Added **persistent session-to-tab binding for shared Chrome sessions**. Named sessions connected through `--cdp` or `--auto-connect` now remember their CDP target across commands and daemon restarts, and CDP target ids can be used directly as tab references. Start each session with `--pin-tab` to make the binding strict, so a tab closed externally returns a stable `tab_gone` error instead of silently adopting a neighboring tab. JSON output includes `data.targetId` and an optional sanitized `data.lastUrl`; batch exposes the same recovery data under `result` (#1589)

### Improvements

- Added a **Remote Agent Browser provider guide** covering Vercel authentication, disposable and stable sessions, custom VCR images, snapshots, and live-view URLs (#1648)

### Bug Fixes

- Fixed **parallel sessions sharing one Chrome hijacking each other's tabs**. Event-discovered targets no longer steal a pinned session's active tab, re-attach restores the persisted target instead of selecting index 0, and preliminary plus existing-daemon `--cdp` and `--auto-connect` paths preserve explicit pin enable and disable. Agent skill guidance now requires a named `--session` before the first command (#1589)
- Fixed **`agent-browser doctor` hanging on Chrome version detection**. Windows reads the version from the executable resource table without spawning Chrome; other platforms bound the version subprocess with a deadline, kill, and reap so inherited output handles cannot block forever or leave an orphan browser (#1641)

### Contributors

- @Railly
- @huozhi
- @soichisumi
- @dandaka
- @mvanhorn

## 0.33.2

### New Features

- Added **input priority and per-client delivery settings** to the stream server: each WebSocket connection now splits into a reader task and a writer loop, so clicks and keystrokes dispatch to the browser without queueing behind a frame write. Adds a per-client `{"type":"config","maxFps":N}` cap (1 to 120, `0` uncapped) and opt-in ack pacing via `{"type":"config","pacing":"ack"}` with `{"type":"ack","seq":N}`, which keeps one frame in flight so a stalled client never drains a backlog. Both settings can also be declared on the connection URL (`?pacing=ack&maxFps=10`), the only way to cover the opening frame. Every frame now carries a monotonic `seq` (#1594)
- Added **configurable stream encoding**: frames were hardcoded to jpeg quality 80 at the session viewport, so frame rate was the only bandwidth lever. `AGENT_BROWSER_STREAM_QUALITY`, `AGENT_BROWSER_STREAM_MAX_WIDTH` and `AGENT_BROWSER_STREAM_MAX_HEIGHT` are read once per daemon and cut bytes without dropping frames: on a busy page at 1280x720, quality 20 takes a frame from 54 KB to 25 KB, and quality 20 at 640x360 takes it to 9 KB, frame rate unchanged in both. Width and height default to the session viewport, so a larger viewport is never downscaled unless both are set (#1626)

### Behavior Changes

- **Frame delivery is now latest-wins.** The stream server holds only the newest frame and reads it at send time, so frames produced while an earlier one is still being written are skipped. A client that assumed it received every frame from the WebSocket now receives fewer. Nothing in this repo consumes the stream that way, since `record` captures through CDP and the dashboard is a viewer, so this affects external consumers only (#1594)
- **`metadata.timestamp` now carries a real value.** It was always 0, because CDP sends the capture time as a float in seconds and the code read it as an integer. It is now epoch milliseconds, so a client can measure how stale the frame it is drawing is. A client that treated 0 as unknown is unaffected (#1594)

### Bug Fixes

- Fixed **keyboard input over the stream**, which worked in none of the three shapes the docs publish: an absent `key`, `code`, or `text` reached CDP as an explicit null, which rejects the whole command, so every key release and every non-printable key was silently dropped, the dashboard's own payloads included (#1594)
- Fixed **click latency behind mouse movement**: input dispatch awaited Chrome's reply before reading the next message, so a click sat one round trip behind every queued mouse move. After a 300-event sweep a click landed 2471ms late; it now lands in 6ms (#1627)
- Fixed **`stream disable`** returning while a slow client's input reader was still running (#1594)

### Contributors

- @Railly
- @kevingatera
- @WebCloud

## 0.33.1

### Behavior Changes

- The daemon now ships a **default idle timeout of 1 hour**: after an hour with no commands or dashboard input it saves configured restore state, closes the browser, and exits, so integrations that die without calling `close` no longer leak the daemon and its Chrome tree indefinitely. Sessions without `--restore` or another restore key discard transient browser state and open tabs when they shut down. Set `AGENT_BROWSER_IDLE_TIMEOUT_MS=0` to restore the old always-persist behavior, or any other value to tune it. Dashboard mouse, keyboard, and touch input reset the timer. The default never closes headed browsers, including Safari and iOS WebDriver sessions, or user-attached browsers that may be in direct human use. Provider-owned cloud browsers remain eligible for cleanup, and an explicitly configured timeout applies to all browsers, as before (#1605)

### Bug Fixes

- Fixed **tab recovery and selection** to avoid daemon hangs on Memory Saver-discarded tabs by selecting a live renderer on CDP connect, reviving tabs on switch or after close, treating dialog-blocked tabs as live, preserving refs on rejected operations, and surfacing recovery state across CLI, JSON, and MCP output (#1543)
- Fixed **a11y selector errors** to report invalid CSS selectors cleanly instead of exposing raw browser evaluation stack traces in text and JSON output (#1604)

### Contributors

- @ctate
- @Railly
- @joelhooks
- @jadenfix

## 0.33.0

### New Features

- Added **axe-core accessibility audits** with `agent-browser a11y [url]`, WCAG tag filtering, selector scoping, iframe-aware text and JSON results, an embedded offline and CSP-safe audit engine, and a matching MCP tool (#1596)

### Contributors

- @ctate

## 0.32.4

### Bug Fixes

- Fixed **find role** to match implicit ARIA roles and browser-computed accessible names through the accessibility tree, so semantic elements like `<h2>` (heading) and `<ul>` (list) resolve, with case-insensitive substring name matching that mirrors Playwright's `getByRole` (#1552)
- Fixed **element-not-found errors** to preserve the locator detail (selector, role, name, or index) instead of flattening every miss into one generic message, and aligned the advertised `find` actions with the set the dispatcher actually accepts (#1553)

### Contributors

- @Railly
- @cooleryu

## 0.32.3

### New Features

- Added **HAR response body capture** with text bodies embedded by default and configurable `all`, `text`, and `none` content modes across the CLI and MCP surfaces (#1578)
- Added a **derive-client skill** for recording browser traffic and generating reusable API clients from HAR request and response data (#1578)

### Contributors

- @ctate

## 0.32.2

### Improvements

- Updated **eve extension packaging** for eve 0.25.1, adopting the new source and dist extension manifest format, updating the eve example to stable AI SDK releases, and keeping extension tests aligned with eve's scoped config registry (#1570)

### Contributors

- @AndrewBarba

## 0.32.1

### Improvements

- Widened **eve compatibility** for `@agent-browser/eve` to accept eve 0.23 and future major releases without peer-resolution warnings (#1563)

### Documentation

- Standardized **eve branding** to use lowercase styling across the docs, examples, package readmes, and release notes (#1557)

### Contributors

- @ctate

## 0.32.0

### New Features

- **eve extension** - Added `@agent-browser/eve`, an eve extension that mounts the agent-browser tool set with namespaced browser tools, sandbox bootstrap helpers, docs, examples, CI, and release packaging (#1547)

### Security

- Hardened **domain allowlists** by blocking WebRTC bypasses, applying network containment across launch modes, workers, popups, restored state, and reused daemon sessions, rejecting unsafe startup arguments, and adding Chrome regression coverage (#1546)

### Bug Fixes

- Fixed **completed-page waits** so load and DOMContentLoaded waits resolve immediately when the current document is already ready, with structured eve wait timeout handling and focused coverage (#1554)

### Contributors

- @ctate
- @dnukumamras

## 0.31.2

### New Features

- **WebGPU launch preset** - Added `--webgpu` across the CLI, config, environment, and MCP surfaces, with hardware backends on macOS and Windows, software Vulkan on Linux, automatic Xvfb for displayless headed sessions, and a `doctor --webgpu` render and screenshot probe (#1529)

### Improvements

- Added periodic **restore-state autosaves** while the browser remains open, preserving recent state after a browser window is closed by hand and capturing background page changes while honoring the restore save policy. The interval is configurable with `AGENT_BROWSER_AUTOSAVE_INTERVAL_MS` (#1509)

### Contributors

- @ctate

## 0.31.1

### Bug Fixes

- Fixed the **React renderer** so it picks the react-dom renderer instead of hardcoding renderer id 1, which prevented reading an empty tree on Next.js 16.3 Turbopack (#1491)

### Contributors

- @gaojude

## 0.31.0

### New Features

- **Restore workflow** - Added `--restore`, `--restore-save`, restore validation flags, worktree-scoped `session id`, `session info`, and `--namespace` so agent runs can use stable, isolated, automatically restored browser state without managing state files by hand (#1486)

### Improvements

- Hardened **session lifecycle handling** with explicit daemon and browser compatibility checks, lifecycle status output, MCP support for restore options, and safer auto-save behavior that avoids overwriting good state after a failed restore or failed validation (#1486)

### Bug Fixes

- Fixed **restore lifecycle edge cases** around switching restore keys with a live browser, daemon configuration startup races, launch mode validation, and clearing restore failures after an explicit state load (#1486)

### Contributors

- @ctate

## 0.30.1

### Bug Fixes

- Fixed **URL waits** so `wait --url` and `waitforurl` honor glob patterns such as `**/dashboard` against the full active URL (#1483)

### Contributors

- @gaearon

## 0.30.0

### New Features

- **Read command** - Added `agent-browser read [url]` and the matching MCP tool for agent-readable text extraction. URL reads prefer Markdown, try `.md` and nearby `llms.txt` docs, support outlines, filters, raw and JSON output, headers, and domain/output safeguards; omitting the URL reads the rendered active tab DOM with current browser state (#1480)

### Contributors

- @ctate

## 0.29.1

### Improvements

- Defaulted **sandbox system dependency installs** so the eve and Vercel sandbox helpers install Chromium's required libraries unless explicitly disabled, making first-run sandbox setup simpler (#1469)

### Contributors

- @ctate

## 0.29.0

### New Features

- **Sandbox package** - Added `@agent-browser/sandbox` with shared, eve, and Vercel Sandbox helpers, example projects, and docs for running agent-browser in hosted sandbox environments (#1465)

### Improvements

- Updated **sandbox release flow** so the new package stays version-synced with the CLI release and publishes from the correct workspace path (#1465)
- Reflowed **documentation prose** across the README, docs site, examples, and skills so Markdown and MDX wrap naturally in editors and renderers (#1466)

### Contributors

- @ctate

## 0.28.0

### New Features

- **MCP server** - Added `agent-browser mcp`, a stdio Model Context Protocol server with typed tools, paginated discovery, protocol negotiation, and startup tool profiles. The default `core` profile keeps context small, while `--tools all` exposes full CLI parity and composed profiles such as `core,network,react` are supported (#1454)
- **Plugin system** - Added out-of-process plugin support over the `agent-browser.plugin.v1` stdio protocol, with `plugin add/list/show/run`, manifest discovery, npm and GitHub refs, credential providers, browser provider plugins, launch mutators, custom command capabilities, config and env registry support, and capability-scoped policy gates (#1452)

### Infrastructure

- Added **context footprint eval coverage** for CLI skills, MCP core, and MCP full-profile surfaces, plus MCP parity tests to keep tool behavior aligned with the CLI (#1454)

### Contributors

- @ctate

## 0.27.3

### Bug Fixes

- Fixed **Windows ARM64 installs** by falling back to the Windows x64 binary during postinstall, avoiding failed downloads for a native ARM64 artifact that is not published (#1269)

### Contributors

- @EternalRights

## 0.27.2

### Bug Fixes

- Fixed **click reliability** by scrolling off-viewport elements into view before resolving coordinates, handling JavaScript dialogs promptly, recovering mouse state after dialog-opening clicks, and detecting click interception by overlays before dispatching input (#1432, #1434)
- Fixed **frame-scoped selectors and waits** so CSS-selector actions and `wait` respect the selected iframe, including cross-process iframes, with translated click coordinates (#1432)
- Fixed **wait timeout handling** so the documented 25s default is used, `--timeout` is honored across wait variants, and long waits receive an appropriate client read budget (#1432)
- Fixed **agent-facing form commands** so `find label` matches `aria-label` and `aria-labelledby`, `select` errors when no option matches, and `type` parses `--clear` and `--delay` instead of typing them as text (#1432)

### Improvements

- Cut **warm CLI command latency** from about 150ms to about 1ms by removing the unconditional daemon settle sleep and retrying once when a stale daemon socket is discovered (#1432)
- Extended **daemon respawn and retry** handling to batch commands so batches recover from a daemon exit after the initial liveness check (#1432)

### Infrastructure

- Pinned **GNU Linux release artifacts** to glibc 2.28 with zigbuild, added a release guard for newer GLIBC symbols, and aligned Docker release helpers with the pinned target (#1417)

### Contributors

- @ctate
- @heshamkhaledd

## 0.27.1

### Improvements

- Improved **`vitals` command** output formatting for better readability (#1404)

### Documentation

- Surfaced agent-browser feature coverage in documentation (#1403)

## 0.27.0

### New Features

- **React introspection** - First-class React DevTools integration with new `react tree`, `react inspect <fiberId>`, `react renders start|stop`, and `react suspense` commands for full component-tree visibility, per-fiber props/hooks/state inspection, render profiling with mount/re-render counts and change details, and Suspense boundary classification with root-cause grouping and recommendations. React DevTools hook is vendored (MIT) and embedded in the binary with zero runtime dependencies (#1257)
- **Web Vitals** - New `vitals [url]` command that reports Core Web Vitals (LCP, CLS, TTFB, FCP, INP) plus React hydration phases for any page (#1257)
- **SPA navigation** - New `pushstate <url>` command for client-side SPA navigations without a full page load (#1257)
- **Init scripts and feature flags** - New `--init-script <path>` flag (repeatable; env `AGENT_BROWSER_INIT_SCRIPTS`) to register scripts before first navigation, and `--enable <feature>` flag (repeatable; env `AGENT_BROWSER_ENABLE`) for built-in init scripts such as `react-devtools` (#1257)
- **Network route resource type filter** - `network route` now accepts `--resource-type <csv>` to filter intercepted requests by CDP resource type (#1257)
- **cURL cookie import** - `cookies set --curl <file>` auto-detects JSON, cURL, and Cookie-header formats for bulk cookie import (#1257)
- **Dashboard proxy support** - The observability dashboard now works from proxied origins via a same-origin proxy, enabling deployment behind reverse proxies and path-based routing (#1111)

### Bug Fixes

- Fixed **`doctor` command** generating duplicate check ids when called multiple times in the same process (#1330)

### Infrastructure

- Switched npm publishing to **trusted publishing** via GitHub Actions OIDC, removing the need for manually managed npm tokens (#1273)

### Contributors

- @ctate
- @quuu
- @shaper
- @ThomasK33

## 0.26.0

### New Features

- **`doctor` command** - Added `agent-browser doctor` for one-shot diagnosis of an install. Checks environment, Chrome, running daemons, config files, security, providers, and network connectivity; auto-cleans stale daemon sidecar files on every run; and performs a live headless launch test. Supports `--offline` to skip network probes, `--quick` to skip the launch test, `--fix` for opt-in repairs (install missing Chrome, close version-mismatched daemons, prune expired state files), and `--json` for structured output (#1254)
- **Stable tab ids and labels** - Tabs now have stable string ids like `t1`, `t2`, `t3` that don't shift when other tabs close or popups appear. Tabs can be created with a memorable label via `tab new --label <name> [<url>]`, and labels are interchangeable with `t<N>` ids everywhere a tab ref is accepted (`tab <id|label>`, `tab close <id|label>`). Bare-integer input is rejected with a teaching error so agents can't mistake stable handles for positional indices (#892, #1249, #1250)
- **`core` skill** - Renamed the built-in `agent-browser` skill to `core` and replaced its ~40-line discovery stub with a ~420-line usage guide covering the core snapshot-ref-act loop, reading, interacting, waiting, common workflows, troubleshooting, and global flags. `agent-browser skills get core` now returns content agents can use directly; `--full` adds references and templates. Added a `hidden:` frontmatter flag so the original `agent-browser` stub stays reachable for `npx skills add` discovery without polluting `skills list` (#1253)
- **JSON Schema for config files** - Added `agent-browser.schema.json` describing every config option with types and descriptions, enabling IDE autocomplete and validation when referenced via `$schema` in `agent-browser.json` or `~/.agent-browser/config.json`. The schema is served from the docs site at `https://agent-browser.dev/schema.json` (#1242, #1248)

### Bug Fixes

- Fixed **`--state` / `AGENT_BROWSER_STATE`** not actually loading saved browser state (cookies and localStorage) at launch. The flag had been fully plumbed through parsing, env propagation, and validation since the native Rust rewrite, but the load step was never wired up. Storage state now loads after launch across all four paths: explicit launch, auto-connect, provider, and local Chrome (#1241)

### Documentation

- `--help` output now shows the **skills** section first so agents discover `skills get core` (the canonical usage guide) before the core command list (#1251)

### Contributors

- @ctate
- @DJRHails
- @michael-farah
- @tomdale

## 0.25.5

### Bug Fixes

- Fixed **`--auto-connect` CDP discovery** preferring HTTP endpoint discovery over the DevToolsActivePort websocket path, which could fail on some setups. The CLI now reads the websocket path from DevToolsActivePort first and only falls back to HTTP discovery (#1218)
- Fixed **recording context viewport** not inheriting the active viewport dimensions, causing recordings to use default resolution instead of the configured viewport (#1208)
- Fixed **`get box` and `get styles`** printing no data in text mode (#1231, #1233)
- Fixed **active page changing** when closing or removing earlier tabs. The previously focused page is now preserved correctly (#1220)

### Contributors

- @ctate
- @jin-2-kakaoent
- @officialasishkumar

## 0.25.4

### New Features

- **`skills` command** - Added `agent-browser skills` command for discovering and installing agent skills, with built-in evaluation support for testing skills against live browser sessions (#1225, #1227)

### Bug Fixes

- Fixed **custom viewport dimensions** not being used in streaming frame metadata and image resolution (#1033)
- Fixed **`--ignore-https-errors`** not being re-applied to recording contexts, causing TLS errors during screen recordings (#1178)
- Fixed **duplicate option numbering** in the auth skill documentation (#1161)

### Documentation

- The docs site header now **dynamically fetches** the GitHub star count (#1202)

### Contributors

- @ctate
- @jin-2-kakaoent
- @juniper929
- @Marshall-Sun

## 0.25.3

### Bug Fixes

- Fixed **hidden radio/checkbox inputs missing from snapshot refs** when a `<label>` wraps a `display:none` `<input type="radio">` or `<input type="checkbox">`. Chrome excludes these inputs from the accessibility tree entirely, making it impossible for AI agents to identify radio buttons and checkboxes via refs. Hidden inputs inside elements are now detected during cursor-interactive scanning and their parent nodes are promoted to the correct role with proper name and checked state (#1085)

### Documentation

- Added **clickable heading anchors** to the docs site, making it easy to link directly to any section (#1175)

### Contributors

- @ctate
- @jin-2-kakaoent
- @hyunjinee

## 0.25.2

### Bug Fixes

- Fixed **Chrome being killed after ~10s idle on Linux** caused by `PR_SET_PDEATHSIG` tracking the blocking thread that spawned Chrome rather than the daemon process. When Tokio reaped the idle thread, the kernel sent SIGKILL to Chrome even though the daemon was still alive. Orphan cleanup is handled by the existing process-group kill in `ChromeProcess::kill()` (#1157, #1173)

### Contributors

- @ctate

## 0.25.1

### Improvements

- **Embedded dashboard** - The observability dashboard is now bundled directly into the CLI binary using `rust-embed`, eliminating the need for `dashboard install`. The dashboard is available immediately after installing agent-browser (#1169)

### Contributors

- @ctate

## 0.25.0

### New Features

- **AI chat command** - Added `chat` command for AI-powered browser automation. Supports single-shot mode (`chat "open google.com"`) and an interactive REPL. The AI agent can execute any agent-browser command via tool calls. Requires `AI_GATEWAY_API_KEY`. Configure the model with `--model` or `AI_GATEWAY_MODEL` (#1160, #1163)
- **Dashboard AI chat** - The observability dashboard now includes a built-in AI chat interface for conversational browser control alongside live session views (#1160, #1163)
- **`snapshot --urls`** - New `-u`/`--urls` flag to include href URLs for link elements in snapshot output, giving agents direct access to link targets without additional queries (#1160)
- **Batch argument mode** - The `batch` command now accepts commands as inline arguments in addition to reading from stdin, simplifying single-invocation multi-command workflows (#1160)

### Bug Fixes

- Fixed **`getByRole`** matching wrong elements (e.g. `<link>` stylesheet elements instead of `<a>` anchors) by rewriting the implementation to use the CDP accessibility tree with ref-based element resolution instead of CSS selectors (#1145)
- Fixed **`upload` command** not supporting accessibility tree refs (`@eN`) for file upload element selection (#1156)
- Fixed **`AGENT_BROWSER_DEFAULT_TIMEOUT`** not being applied to `wait` commands. The environment variable now propagates to all wait variants (`wait`, `wait --url`, `wait --text`, `wait --load`, `wait --fn`, `wait --download`) (#1153)
- Fixed **dashboard download** error handling with improved retry logic for more reliable dashboard installation (#1154)

### Tests

- Fixed CI test failures on Windows and E2E (#1165)

### Contributors

- @ctate
- @jin-2-kakaoent
- @hyunjinee

## 0.24.1

### New Features

- **Chrome profile login state reuse** - `--profile <name>` now resolves Chrome profile names (e.g. `Default`, `Profile 1`) and copies the profile to a temp directory to reuse login state, cookies, and extensions without modifying the original. Added `profiles` command to list available Chrome profiles with `--json` support (#1131)

### Bug Fixes

- Fixed **`--ignore-https-errors`** not passing `--ignore-certificate-errors` as a Chrome launch flag, causing TLS errors like `ERR_SSL_PROTOCOL_ERROR` to be rejected at the network layer before CDP could intervene (#1132)
- Fixed **orphaned Chrome processes** on daemon exit by spawning Chrome in its own process group and killing the entire group on shutdown. On Linux, `PR_SET_PDEATHSIG` ensures Chrome is killed even if the daemon is OOM-killed (#1137)
- Fixed **CDP attach hang on Chrome 144+** when connecting to real browser sessions. Targets paused waiting for the debugger after attach are now resumed with `Runtime.runIfWaitingForDebugger` (#1133)
- Fixed **stale daemon after upgrade** silently reusing the old daemon process with broken CDP behavior. The daemon now writes a `.version` sidecar file and auto-restarts on version mismatch (#1134)
- Fixed **stale daemon/socket recovery** where `close --all` failed to clean up zombie daemons and stale files. Unreachable daemons are now force-killed and orphaned socket/pid files are removed (#1136)
- Fixed **idle timeout** not being respected because the sleep future was recreated on every select loop iteration, preventing the deadline from being reached (#1110)
- Fixed **browser not relaunching** when launch options change (e.g. adding extensions to `config.json`) between consecutive launch commands (#996)
- Fixed **`auto_launch()`** not honouring `AGENT_BROWSER_PROVIDER` for cloud providers, causing non-launch commands to fall back to local Chrome instead of connecting via the provider API (#1126)
- Fixed **HAR capture missing API requests** under heavy traffic by increasing the CDP broadcast buffer from 256 to 4096 events, reducing the drain interval from 500ms to 100ms, and enabling network tracking in cross-origin iframes (#1135)

### Tests

- Fixed **`e2e_relaunch_on_options_change`** launching headed Chrome on CI where no display is available. The test now stays headless and only changes extensions to trigger the relaunch (#996)
- Fixed **`e2e_auth_login`** flake by reducing the SPA render delay from 1200ms to 800ms, giving more headroom within the selector wait window on slower CI runners

### Contributors

- @ctate
- @desenmeng
- @jin-2-kakaoent
- @snese

## 0.24.0

### New Features

- **AWS Bedrock AgentCore provider** - Added AWS Bedrock AgentCore as a cloud browser provider. Connect with `--provider agentcore` or `AGENT_BROWSER_PROVIDER=agentcore`. Uses lightweight manual SigV4 signing for authentication with support for the full AWS credential provider chain (environment variables, AWS CLI, SSO, IAM roles). Configure with `AGENTCORE_REGION`, `AGENTCORE_PROFILE_ID`, and `AGENTCORE_BROWSER_ID` environment variables. Returns session ID and Live View URL in the launch response (#397)

### Documentation

- Added AgentCore provider page to docs site, README options table, SKILL.md, and dashboard provider icons (#1120)

### Contributors

- @ctate
- @pahud

## 0.23.4

### Bug Fixes

- Fixed **daemon hang on Linux** caused by a `waitpid(-1)` race condition in the SIGCHLD handler that stole exit statuses from Rust's `Child` handles, leaving the daemon in a broken state. Replaced the global signal handler with targeted crash detection via the existing drain interval (#1098)

## 0.23.3

### Bug Fixes

- Fixed **drag and drop** not working because `mouseMoved` events during the drag omitted the `buttons` bitmask, causing the browser to see `event.buttons === 0` and never fire `dragstart`/`dragover`/`drop` (#1087)

## 0.23.2

### Patch Changes

- 3c942e2: ### New Features

  - **Dashboard session creation** - Sessions can now be created directly from the dashboard UI. A new session dialog provides a unified selector grid for local engines (Chrome, Lightpanda) and cloud providers (Browserbase, Browserless, Browser Use, Kernel) with async creation, loading state, and error display (#1092)
  - **Dashboard provider icons** - The session sidebar now shows the provider or engine icon for each session, making it easy to identify which backend a session is using (#1092)

  ### Bug Fixes

  - Fixed **Browser Use** provider using an intermediate API call instead of connecting directly via WSS (`wss://connect.browser-use.com`), which caused connection failures (#1092)
  - Fixed **Browserbase** provider not sending an explicit JSON body and `Content-Type` header, causing session creation to fail (#1092)
  - Fixed **provider navigation** hanging because `wait_for_lifecycle` waited for page load events that remote providers may not emit. Navigation with `--provider` now automatically sets `waitUntil=none` (#1092)
  - Fixed **remote CDP connections** timing out by increasing the CDP connect timeout from 10s to 25s for cloud providers (#1092)
  - Fixed **zombie daemon processes** not being cleaned up when a provider connection fails during session creation from the dashboard (#1092)

## 0.23.1

### Patch Changes

- fbcab37: ### New Features

  - **Auto-dismissal for alert and beforeunload dialogs** - JavaScript `alert()` and `beforeunload` dialogs are now automatically accepted to prevent the agent from blocking indefinitely. `confirm` and `prompt` dialogs still require explicit `dialog accept/dismiss` commands. Disable with `--no-auto-dialog` flag or `AGENT_BROWSER_NO_AUTO_DIALOG` environment variable (#1075)
  - **Puppeteer browser cache fallback** - Chrome discovery now searches `~/.cache/puppeteer/chrome/` (or `PUPPETEER_CACHE_DIR`) for Chrome binaries, so users with an existing Puppeteer installation can use agent-browser without a separate install step (#1088)
  - **Console output improvements** - `console.log` of objects now shows the actual object preview (e.g. `{userId: "abc", count: 42}`) instead of `"Object"`. JSON output includes a raw `args` array for programmatic access (#1040)

  ### Bug Fixes

  - Fixed **same-document navigation** (e.g. SPA hash routing) hanging forever because `wait_for_lifecycle` waited for a `Page.loadEventFired` that never fires on same-document navigations (#1059)
  - Fixed **save_state** only capturing cookies and localStorage for the current origin, silently dropping cross-domain data (e.g. SSO/CAS auth cookies). Now uses `Network.getAllCookies` and collects localStorage from all visited origins (#1064)
  - Fixed **externally opened tabs** not appearing in `tab list` when using `--cdp` mode. Tabs opened by the user or another CDP client are now detected and tracked (#1042)
  - Fixed **dashboard server** not picking up installed files without a restart. `dashboard install` now takes effect immediately on a running server (#1066)
  - Fixed **Windows Chrome extraction** failing because zip path normalization used forward slashes while the extraction code expected backslashes (#1088)

## 0.23.0

### Minor Changes

- 0f0f300: ### New Features

  - **Observability dashboard** - Added a local web UI (`dashboard`) that shows live browser viewports, command activity feeds, console output, network requests, storage, and extensions for all sessions. Manage it with `dashboard start`, `dashboard stop`, and `dashboard install`. The dashboard runs as a standalone background process and all sessions stream to it automatically (#1034)
  - **Runtime stream management** - Added `stream enable`, `stream disable`, and `stream status` commands to control WebSocket streaming at runtime. Streaming is now always enabled by default; `AGENT_BROWSER_STREAM_PORT` overrides the port instead of toggling the feature (#951)
  - **Close all sessions** - Added `close --all` flag to close every active browser session at once

  ### Bug Fixes

  - Fixed **Lightpanda engine** compatibility (#1050)
  - Fixed **Windows daemon TCP bind** failing when Hyper-V reserves the port by falling back to an OS-assigned port and writing it to a `.port` file (#1041)
  - Fixed **Windows dashboard relay** using Unix socket instead of TCP (#1038)
  - Fixed **radio/checkbox elements** being dropped from compact snapshot tree because the `ref=` check required a leading `[` that those elements lack (#1008)

## 0.22.3

### Patch Changes

- eb64ca4: ### Bug Fixes

  - **Re-apply download behavior on recording context** - Fixed an issue where downloads were silently dropped in recording contexts because `Browser.setDownloadBehavior` set at launch only applied to the default context. The download behavior is now re-applied when a new recording context is created (#1019)
  - **Reap zombie Chrome process and fast-detect crash for auto-restart** - Added a non-blocking process-exit check before attempting CDP connection checks. This prevents a 3-second CDP timeout when Chrome has already crashed or exited, enabling faster detection and auto-restart of the browser (#1023)
  - **Route keyboard `type` through text input** - Fixed keyboard `type` subaction to correctly route through the text input handler, and added support for an `insertText` subaction using `Input.insertText` (#1014)
  - **Handle `--clear` flag in `console` command** - Fixed the `console` command to accept and process a `clear` parameter, allowing console event history to be cleared (#1015)

## 0.22.2

### Patch Changes

- a098197: ### New Features

  - **Dialog status command** - Added `dialog status` command to check whether a JavaScript dialog is currently open (#999)
  - **Dialog warning field** - Command responses now include a `warning` field when a JavaScript dialog is pending, indicating the dialog type and message (#999)

  ### Improvements

  - **Standard proxy environment variables** - The proxy setting now automatically falls back to standard environment variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and their lowercase variants), with `NO_PROXY`/`no_proxy` respected for bypass rules (#1000)
  - **Font packages for `--with-deps`** - Installing with `--with-deps` now includes CJK and emoji font packages on Linux (Debian, RPM, and yum-based distros) to prevent missing glyphs when rendering international content (#1002)

  ### Bug Fixes

  - Fixed `state show` always failing with "Missing 'path' parameter" due to a mismatched JSON field name (`filename` → `path`) (#994)
  - Fixed `console` command returning only `Done` due to a JSON field name mismatch in the response (#986)
  - Fixed browser-domain CDP events being dropped during downloads due to a `sessionId` mismatch (#998)
  - Fixed proxy authentication by handling credentials via the CDP `Fetch.authRequired` event rather than passing them inline (#1000)

## 0.22.1

### Patch Changes

- 3a3317b: ### Bug Fixes

  - Fixed **modifier key chords** (e.g. `Control+a`, `Shift+Enter`, `Control+Shift+a`) not being handled correctly when using `press`. Modifier keys (`Alt`, `Control`/`Ctrl`, `Meta`/`Cmd`, `Shift`) are now parsed and forwarded as CDP modifier bitmasks rather than treated as part of the key name (#980)
  - Fixed **query parameters being dropped** from `--cdp` HTTP URLs (e.g. `http://host:9222?mode=Hello`). Query strings are now preserved and forwarded to the remote CDP endpoint (#982)

## 0.22.0

### Minor Changes

- be30bc9: ### New Features

  - **Cross-origin iframe support** - Added support for snapshots and interactions within cross-origin iframes via `Target.setAutoAttach` (#949)
  - **Network request detail and filtering** - Added `network request <requestId>` command to view full request/response detail, and new filtering options for `network requests` including `--type` (e.g. `xhr,fetch`), `--method` (e.g. `POST`), and `--status` (e.g. `2xx`, `400-499`) (#935)

  ### Improvements

  - **Snapshot usability** - Reduced AI cognitive load by filtering semantic noise from snapshot output; cursor-interactive elements are now included by default, making the `-C` flag unnecessary (#968)
  - **Upgrade command** - Improved robustness of installation method detection in the upgrade command (#960)
  - **Target tracking** - Enhanced target tracking and page information handling for more reliable browser session management (#969)

  ### Bug Fixes

  - Fixed **viewport dimensions** being reported incorrectly in streaming status messages and screencast (#952)
  - Fixed **`find` command** flags such as `--exact` and `--name` leaking into fill values when used with fill actions (#955)
  - Fixed **state commands** incorrectly starting the daemon when no `session_name` is provided (#677, #964)
  - Fixed **auto-connect** triggering when the daemon is already running, preventing duplicate connections (#971)
  - Fixed **Enter key press** not working by adding a text field to `keyDown` events (#972)
  - Fixed **download command** to properly handle absolute paths and correctly click target elements (#970)

  ### Breaking Changes

  - The `-C` / `--cursor` flag for `snapshot` is deprecated; cursor-interactive elements are now included by default and the flag has no additional effect (#968)

  ### Documentation

  - Updated `README.md` with new `network requests` filtering options and `network request <requestId>` command usage
  - Removed references to the deprecated `-C` / `--cursor` snapshot flag from docs and command reference

## 0.21.4

### Patch Changes

- aed466b: ### Bug Fixes

  - **Auth login readiness** - `agent-browser auth login` now navigates with `load`, waits for usable login form selectors, and uses staged username detection (targeted email/username selectors first, then broad text-input fallback). This reduces SPA timing failures, avoids false matches on unrelated text fields, and prevents `networkidle` hangs on pages with continuous background requests.

## 0.21.3

### Patch Changes

- 6daad22: ### Bug Fixes

  - **WebSocket keepalive for remote browsers** - Added WebSocket Ping frames and TCP `SO_KEEPALIVE` to prevent CDP connections from being silently dropped by intermediate proxies (reverse proxies, load balancers, service meshes) during idle periods (#936)
  - **XPath selector support** - Fixed element resolution to correctly handle the `xpath=` selector prefix (#908)

  ### Performance

  - **Fast-path for identical snapshots** - Short-circuits the Myers diff algorithm when comparing a snapshot to itself, avoiding unnecessary computation in retry and loop workloads where repeated identical snapshots are common (#922)

  ### Documentation

  - Migrated page metadata from MDX files to `layout.tsx` (#904)
  - Added search functionality and color improvements to docs (#927)
  - Fixed desktop browser list in the iOS comparison table (#926)
  - Created a new `providers/` section with dedicated provider pages (#928)

## 0.21.2

### Patch Changes

- 757626f: ### Bug Fixes

  - **Deduplicate text content in snapshots** - Fixed an issue where duplicate text content appeared in page snapshots (#909)
  - **Native mouse drag state** - Fixed incorrect raw native mouse drag state not being properly tracked across `down`, `move`, and `up` events (#872)
  - **Chrome headless launch failures** - Fixed browser launch failures caused by the `--enable-unsafe-swiftshader` flag in Chrome headless mode (#915)
  - **Origin-scoped `--headers` persistence** - Restored correct persistence of origin-scoped headers set via `--headers` across navigation commands (#894)
  - **Relative URLs in WebSocket domain filter** - Fixed handling of relative URLs in the WebSocket domain filter script (#624)

## 0.21.1

### Patch Changes

- 1e7619d: ### New Features

  - **HAR 1.2 network capture** - Added commands to capture and export network traffic in HAR 1.2 format, including accurate request/response timing, headers, body sizes, and resource types sourced from Chrome DevTools Protocol events (#864)
  - **Built-in `upgrade` command** - Added `agent-browser upgrade` to self-update the CLI; automatically detects your installation method (npm, Homebrew, or Cargo) and runs the appropriate update command (#898)

  ### Documentation

  - Added `upgrade` command to the README command reference and installation guide
  - Added a dedicated **Updating** section to the README with usage instructions for `agent-browser upgrade`

## 0.21.0

### Minor Changes

- c6de80b: ### New Features

  - **`batch` command** -- Execute multiple commands from stdin in a single invocation. Accepts a JSON array of string arrays and returns results sequentially. Supports `--bail` to stop on first error and `--json` for structured output (#865)
  - **iframe support** -- CLI interactions and snapshots now traverse into iframe content, enabling automation of cross-frame pages (#869)
  - **`network har start/stop` command** -- Capture and export network traffic in HAR 1.2 format (#874)
  - **WebSocket fallback for CDP discovery** -- When HTTP-based CDP endpoint discovery fails, the CLI now falls back to a WebSocket connection automatically (#873)

  ### Improvements

  - **`--full`/`-f` refactored to command-level flag** -- Moved from a global flag to a per-command flag for clearer scoping (#877)
  - **Enhanced Chrome launch** -- Added `--user-data-dir` support and configurable launch timeout for more reliable browser startup (#852)

  ### Bug Fixes

  - Fixed `/json/list` fallback when `/json/version` endpoint is unavailable, improving compatibility with non-standard CDP implementations (#861)
  - Fixed daemon liveness detection for PID namespace isolation (e.g. `unshare`). Uses socket connectivity as the sole liveness check instead of `kill(pid, 0)`, which fails when the caller cannot see the daemon's PID (#879)
  - Fixed Ubuntu dependency install accidentally removing system packages (#884)

## 0.20.14

### Patch Changes

- c0d4cf6: ### New Features

  - **Idle timeout for daemon auto-shutdown** - Added `--idle-timeout` CLI flag (and `AGENT_BROWSER_IDLE_TIMEOUT_MS` environment variable) to automatically shut down the daemon after a period of inactivity. Accepts human-friendly formats such as `10s`, `3m`, `1h`, or raw milliseconds (#856)
  - **Cursor-interactive elements in snapshot tree** - Cursor-interactive elements are now embedded directly into the snapshot tree for richer context (#855)

  ### Bug Fixes

  - Fixed **remote host support** in CDP discovery, enabling connection to browsers running on non-local hosts (#854)
  - Fixed **CDP flag propagation** to the daemon process, ensuring reliable CDP reconnection across sessions (#857)
  - Fixed **Windows auto-connect profiling** to correctly handle browser connection on Windows (#835, #840)
  - Fixed **Windows transient error detection** by recognising Windows-specific socket error codes (`os error 10061` connection refused, `os error 10054` connection reset) during daemon reconnection attempts

## 0.20.13

### Patch Changes

- eda956b: ### Bug Fixes

  - **Network idle detection for cached pages** - Fixed an issue where `poll_network_idle` could return immediately when no network events were observed (e.g. pages served from cache). The idle timer is now only satisfied after a consistent **500 ms idle period** has elapsed, preventing false-positive idle detection. The core polling logic has also been extracted into a standalone `poll_network_idle` function to improve testability (#847)

## 0.20.12

### Patch Changes

- 5fa2396: ### Bug Fixes

  - Fixed **`snapshot -C`** and **`screenshot --annotate`** hanging when connected over WSS (WebSocket Secure) due to sequential CDP round-trips per interactive element (#842)

  ### Performance

  - **`snapshot -C` (cursor-interactive mode)** now batches CDP calls instead of issuing N×2 sequential round-trips per cursor-interactive element, preventing timeouts on high-latency WSS connections (#842)
  - **`screenshot --annotate`** now batches element queries, reducing completion time from potentially 20–40s (e.g. 50+ buttons over WSS) to within expected bounds (#842)

## 0.20.11

### Patch Changes

- 4b5fc78: ### Bug Fixes

  - **Material Design checkbox/radio parity** - Restored Playwright-parity behavior for `check`/`uncheck` actions on Material Design controls. These components hide the native `<input>` off-screen and use overlay elements that intercept coordinate-based clicks; the actions now detect this pattern and fall back to a JS `.click()` to correctly toggle state. Also improves `ischecked` to handle nested hidden inputs and ARIA-only checkboxes (#837)
  - **Punctuation handling in `type` command** - Fixed incorrect virtual key (VK) codes being used for punctuation characters (e.g. `.`, `@`) in the `type` action, which previously caused those characters to be dropped or mistyped (#836)

## 0.20.10

### Patch Changes

- a3d9662: ### Bug Fixes

  - **Restored WebSocket streaming** - Fixed broken WebSocket streaming in the native daemon by keeping the **StreamServer** instance alive so the broadcast channel remains open, and ensuring CDP session IDs and connection status are correctly propagated to stream clients (#826)
  - **Filtered internal Chrome targets** - Fixed auto-connect discovery incorrectly attempting to attach to Chrome-internal pages (e.g. `chrome://`, `chrome-extension://`, `devtools://` URLs), which could cause unexpected connection failures (#827)

## 0.20.9

### Patch Changes

- 51d9ab4: ### Bug Fixes

  - **Appium v3 iOS capabilities** - Added `appium:` vendor prefix to iOS capabilities (e.g., `appium:automationName`, `appium:deviceName`, `appium:platformVersion`) to comply with the Appium v3 WebDriver protocol requirements (#810)
  - **Snapshot `--selector` scoping** - Fixed `snapshot --selector` so that the output is properly scoped to the matched element's subtree rather than returning the full accessibility tree. The selector now resolves the target DOM node's backend IDs and filters the accessibility tree to only include nodes within that subtree (#825)

## 0.20.8

### Patch Changes

- daf7263: ### Bug Fixes

  - Fixed **video duration** being reported incorrectly when using real-time ffmpeg encoding for screen recording (#812)
  - Removed obsolete **`BrowserManager` TypeScript API** references that no longer reflect the current CLI-based usage model (#821)

  ### Documentation

  - Updated README to replace outdated **`BrowserManager` programmatic API** examples with the current CLI-based approach using `execSync` and `agent-browser` commands (#821)
  - Removed the **Programmatic API** section covering `BrowserManager` screencast and input injection methods, which are no longer part of the public API (#821)

## 0.20.7

### Patch Changes

- 25a1526: ### New Features

  - **Brave Browser support** - Added auto-discovery of Brave Browser for CDP connections on macOS, Linux, and Windows. The agent will now automatically detect and connect to Brave alongside Chrome, Chromium, and Canary installations (#817)

  ### Improvements

  - **Postinstall message** - The post-install message now detects existing Chrome installations on the system. If a compatible browser is found, it confirms the path and notes it will be used automatically instead of prompting an install. If no browser is detected, the warning is clearer and mentions that installation can be skipped when using `--cdp`, `--provider`, `--engine`, or `--executable-path` (#815)

## 0.20.6

### Patch Changes

- fa91c22: ### Bug Fixes

  - **Stale accessibility tree reference fallback** - Fixed an issue where interacting with an element whose **`backend_node_id`** had become stale (e.g. after the DOM was replaced) would fail with a `Could not compute box model` CDP error. Element resolution now re-queries the accessibility tree using role/name lookup to obtain a fresh node ID before retrying the operation (#806)

## 0.20.5

### Patch Changes

- fc091d2: ### Bug Fixes

  - **Daemon panic on broken stderr pipe** - Replaced all `eprintln!` calls with `writeln!(std::io::stderr(), ...)` wrapped in `let _ =` to silently discard write errors, preventing the daemon from panicking when the parent process drops the stderr pipe during Chrome launch (#802)

## 0.20.4

### Patch Changes

- e2ebde2: ### Bug Fixes

  - **Broadcast channel lag handling** - Fixed an issue where **broadcast channel lag** errors were incorrectly treated as stream closure, causing premature termination of event listeners in reload, response body, download, and navigation wait operations. Lagged messages are now skipped and the loop continues instead of breaking (#797)

  ### Improvements

  - Removed unused **pnpm setup** steps from the `global-install` CI job, simplifying the workflow configuration (#798)

## 0.20.3

### Patch Changes

- e365909: ### Bug Fixes

  - **Chrome launch retry** - Chrome will now retry launching up to 3 times with a 500ms delay between attempts, improving resilience against transient startup failures (#791)
  - **Remote CDP snapshot hang** - Resolved an issue where snapshots would hang indefinitely over remote CDP (WSS) connections by removing WebSocket message and frame size limits to accommodate large responses (e.g. `Accessibility.getFullAXTree`), accepting binary frames from remote proxies such as Browserless, and immediately clearing pending commands when the connection closes rather than waiting for the 30-second timeout (#792)

## 0.20.2

### Patch Changes

- 944fa01: ### New Features

  - **Linux musl (Alpine) builds** - Added pre-built binaries for **linux-musl** targeting both **x64** and **arm64** architectures, enabling native support for Alpine Linux and other musl-based distributions without requiring glibc (#784)

  ### Improvements

  - **Consecutive `--auto-connect` commands** - Added support for issuing multiple consecutive `--auto-connect` commands without requiring a full browser relaunch; external connections are now correctly identified and reused (#786)
  - **External browser disconnect behavior** - When using `--auto-connect` or `--cdp`, closing the agent session now disconnects cleanly without shutting down the user's browser process

  ### Bug Fixes

  - **Restored `refs` dict in `--json` snapshot output** - The `refs` map containing role and name metadata for referenced elements is now correctly included in JSON snapshot responses (#787)
  - Fixed e2e test assertions for `diff_snapshot` and `domain_filter` to correctly reflect expected behavior (#783)
  - Fixed Chrome temp-dir cleanup test failing on Windows (#766)

## 0.20.1

### Patch Changes

- bd05917: ### Bug Fixes

  - Fixed **AX tree deserialization** to accept integer `nodeId` and `childIds` values for compatibility with Lightpanda, which sends numeric IDs where Chrome sends strings (#775)
  - Fixed **misleading SIGPIPE comment** to accurately describe the default Rust SIGPIPE behavior and why it is reset to `SIG_DFL` (#776)
  - Fixed **WebM recording output** to use the VP9 codec (`libvpx-vp9`) instead of H.264, producing valid WebM files; also adds a padding filter to ensure even frame dimensions (#779)

## 0.20.0

### Minor Changes

- 235fa88: ### Full Native Rust

  - **100% native Rust** -- Removed the entire Node.js/Playwright daemon. The Rust native daemon is now the only implementation. No Node.js runtime or Playwright dependency required. (#754)
  - **99x smaller install** -- Install size reduced from 710 MB to 7 MB by eliminating the Node.js dependency tree.
  - **18x less memory** -- Daemon memory usage reduced from 143 MB to 8 MB.
  - **1.6x faster cold start** -- Cold start time reduced from 1002ms to 617ms.
  - **Benchmarks** -- Added benchmark suite comparing native vs Node.js daemon performance.
  - **Chromium installer hardened** -- Fixed zip path traversal vulnerability in Chrome for Testing installer.

  ### Bug Fixes

  - Fixed `--headed false` flag not being respected in CLI (#757)
  - Fixed "not found" error pattern in `to_ai_friendly_error` incorrectly catching non-element errors (#759)
  - Fixed storage local key lookup parsing and text output (#761)
  - Fixed Lightpanda engine launch with release binaries (#760)
  - Hardened Lightpanda startup timeouts (#762)

## 0.19.0

### Minor Changes

- 56bb92b: ### New Features

  - **Browserless.io provider** -- Added browserless.io as a browser provider, supported in both Node.js and native daemon paths. Connect to remote Browserless instances with `--provider browserless` or `AGENT_BROWSER_PROVIDER=browserless`. Configurable via `BROWSERLESS_API_KEY`, `BROWSERLESS_API_URL`, and `BROWSERLESS_BROWSER_TYPE` environment variables. (#502, #746)
  - **`clipboard` command** -- Read from and write to the browser clipboard. Supports `read`, `write <text>`, `copy` (simulates Ctrl+C), and `paste` (simulates Ctrl+V) operations. (#749)
  - **Screenshot output configuration** -- New global flags `--screenshot-dir`, `--screenshot-quality`, `--screenshot-format` and corresponding `AGENT_BROWSER_SCREENSHOT_DIR`, `AGENT_BROWSER_SCREENSHOT_QUALITY`, `AGENT_BROWSER_SCREENSHOT_FORMAT` environment variables for persistent screenshot settings. (#749)

  ### Bug Fixes

  - Fixed `wait --text` not working in native daemon path (#749)
  - Fixed `BrowserManager.navigate()` and package entry point (#748)
  - Fixed extensions not being loaded from `config.json` (#750)
  - Fixed scroll on page load (#747)
  - Fixed HTML retrieval by using `browser.getLocator()` for selector operations (#745)

## 0.18.0

### Minor Changes

- 942b8cd: ### New Features

  - **`inspect` command** - Opens Chrome DevTools for the active page by launching a local proxy server that forwards the DevTools frontend to the browser's CDP WebSocket. Commands continue to work while DevTools is open. Implemented in both Node.js and native paths. (#736)
  - **`get cdp-url` subcommand** - Retrieve the Chrome DevTools Protocol WebSocket URL for the active page, useful for external debugging tools. (#736)
  - **Native screenshot annotate** - The `--annotate` flag for screenshots now works in the native Rust daemon, bringing parity with the Node.js path. (#706)

  ### Improvements

  - **KERNEL_API_KEY now optional** - External credential injection no longer requires `KERNEL_API_KEY` to be set, making it easier to use Kernel with pre-configured environments. (#687)
  - **Browserbase simplified** - Removed the `BROWSERBASE_PROJECT_ID` requirement, reducing setup friction for Browserbase users. (#625)

  ### Bug Fixes

  - Fixed Browserbase API using incorrect endpoint to release sessions (#707)
  - Fixed CDP connect paths using hardcoded 10s timeout instead of `getDefaultTimeout()` (#704)
  - Fixed lone Unicode surrogates causing errors by sanitizing with `toWellFormed()` (#720)
  - Fixed CDP connection failure on IPv6-first systems (#717)
  - Fixed recordings not inheriting the current viewport settings (#718)

## 0.17.1

### Patch Changes

- 94cd888: Added support for device scale factor (retina display) in the viewport command via an optional scale parameter. Also added webview target type support for better Electron application compatibility, and the pages list now includes target type information.

## 0.17.0

### Minor Changes

- 94521e7: ### New Features

  - **Lightpanda browser engine support** - Added `--engine <name>` flag to select the browser engine (`chrome` by default, or `lightpanda`), implying `--native` mode. Configurable via `AGENT_BROWSER_ENGINE` environment variable (#646)
  - **Dialog dismiss command** - Added support for `dismiss` subcommand in dialog command parsing (#605)

  ### Improvements

  - **Daemon startup error reporting** - Daemon startup errors are now surfaced directly instead of showing an opaque timeout message (#614)
  - **CDP port discovery** - Replaced broken hand-rolled HTTP client with `reqwest` for more reliable CDP port discovery (#619)
  - **Chrome extensions** - Extensions now load correctly by forcing headed mode when extensions are present (#652)
  - **Google Translate bar suppression** - Suppressed the Google Translate bar in native headless mode to avoid interference (#649)
  - **Auth cookie persistence** - Auth cookies are now persisted on browser close in native mode (#650)

  ### Bug Fixes

  - Fixed native auth login failing due to incompatible encryption format (#648)

  ### Documentation

  - Improved snapshot usage guidance and added reproducibility check (#630)
  - Added `--engine` flag to the README options table

  ### Performance

  - Added benchmarks to the CLI codebase (#637)

## 0.16.3

### Patch Changes

- 7d2c895: Fixed an issue where the --native flag was being passed to child processes even when not explicitly specified on the command line. The flag is now only forwarded when the user explicitly provides it, consistent with how other CLI flags like --allow-file-access and --download-path are handled.

## 0.16.2

### Patch Changes

- 01ac557: Added AGENT_BROWSER_HEADED environment variable support for running the browser in headed mode, and improved temporary profile cleanup when launching Chrome directly. Also includes documentation clarification that browser extensions work in both headed and headless modes.

## 0.16.1

### Patch Changes

- c4180c8: Improved Chrome launch reliability by automatically detecting containerized environments (Docker, Podman, Kubernetes) and enabling --no-sandbox when needed. Added support for discovering Playwright-installed Chromium browsers and enhanced error messages with helpful diagnostics when Chrome fails to launch.

## 0.16.0

### Minor Changes

- 05018b3: Added experimental native Rust daemon (`--native` flag, `AGENT_BROWSER_NATIVE=1` env, or `"native": true` in config). The native daemon communicates with Chrome directly via CDP, eliminating Node.js and Playwright dependencies. Supports 150+ commands with full parity to the default Node.js daemon. Includes WebDriver backend for Safari/iOS, CDP protocol codegen, request tracking, frame context management, and comprehensive e2e and parity tests.

## 0.15.3

### Patch Changes

- 62241b5: Fixed Windows compatibility issues including proper handling of extended-length path prefixes from canonicalize(), prevention of MSYS/Git Bash path translation that could mangle arguments, and improved daemon startup reliability. Also added ARM64 Windows support in postinstall shims and expanded CI testing with a full daemon lifecycle test on Windows.

## 0.15.2

### Patch Changes

- 6aea316: Documentation site improvements and internal tooling updates including enhanced code blocks, mobile navigation, and docs chat components. CLI connection and output handling refinements. Skill creator reference documentation and scripts have been reorganized.

## 0.15.1

### Patch Changes

- 7bd8ce9: Added support for chrome:// and chrome-extension:// URLs in navigation and recording commands. These special browser URLs are now preserved as-is instead of having https:// incorrectly prepended.

## 0.15.0

### Minor Changes

- 2e38882: - Added security hardening: authentication vault, content boundary markers, domain allowlist, action policy, action confirmation, and output length limits.
  - Added `--download-path` flag (and `AGENT_BROWSER_DOWNLOAD_PATH` env / `downloadPath` config key) to set a default download directory.
  - Added `--selector` flag to `scroll` command for scrolling within specific container elements.

## 0.14.0

### Minor Changes

- b7665e5: - Added `keyboard` command for raw keyboard input -- type with real keystrokes, insert text, and press shortcuts at the currently focused element without needing a selector.
  - Added `--color-scheme` flag and `AGENT_BROWSER_COLOR_SCHEME` env var for persistent dark/light mode preference across browser sessions.
  - Fixed IPC EAGAIN errors (os error 35/11) by adding backpressure-aware socket writes, command serialization, and lowering the default Playwright timeout to 25s (configurable via `AGENT_BROWSER_DEFAULT_TIMEOUT`).
  - Fixed remote debugging (CDP) reconnection.
  - Fixed state load failing when no browser is running.
  - Fixed `--annotate` flag warning appearing when not explicitly passed via CLI.

## 0.13.0

### Minor Changes

- ebd8717: Added new diff commands for comparing snapshots, screenshots, and URLs between page states. You can now run visual pixel diffs against baseline images, compare accessibility tree snapshots with customizable depth and selectors, and diff two URLs side-by-side with optional screenshot comparison.

## 0.12.0

### Minor Changes

- 69ffad0: Add annotated screenshots with the new --annotate flag, which overlays numbered labels on interactive elements and prints a legend mapping each label to its element ref. This enables multimodal AI models to reason about visual layout while using the same @eN refs for subsequent interactions. The flag can also be set via the AGENT_BROWSER_ANNOTATE environment variable.

## 0.11.1

### Patch Changes

- c6fc7df: Added documentation for command chaining with && across README, CLI help output, docs, and skill files, explaining how to efficiently chain multiple agent-browser commands in a single shell invocation since the browser persists via a background daemon.

## 0.11.0

### Minor Changes

- 5dc40b4: Added configuration file support with automatic loading from user and project directories, new profiler commands for Chrome DevTools profiling, computed styles getter, browser extension loading, storage state management, and iOS device emulation. Expanded click command with new-tab option, improved find command with additional actions and filtering options, and enhanced CDP connection to accept WebSocket URLs. Documentation has been significantly expanded with new sections for configuration, profiling, and proxy support.

## 0.10.0

### Minor Changes

- 1112a16: Added session persistence with automatic save/restore of cookies and localStorage across browser restarts using --session-name flag, with optional AES-256-GCM encryption for saved state data. New state management commands allow listing, showing, renaming, clearing, and cleaning up old session files. Also added --new-tab option for click commands to open links in new tabs.

## 0.9.4

### Patch Changes

- 323b6cd: Fix all Clippy lint warnings in the Rust CLI: remove redundant import, use `.first()` instead of `.get(0)`, use `.copied()` instead of `.map(|s| *s)`, use `.contains()` instead of `.iter().any()`, use `then_some` instead of lazy `then`, and simplify redundant match guards.

## 0.9.3

### Patch Changes

- d03e238: Added support for custom executable path in CLI browser launch options. Documentation site received UI improvements including a new chat component with sheet-based interface and updated dependencies.

## 0.9.2

### Patch Changes

- 76d23db: Documentation site migrated to MDX for improved content authoring, added AI-powered docs chat feature, and updated README with Homebrew installation instructions for macOS users.

## 0.9.1

### Patch Changes

- ae34945: Added --allow-file-access flag to enable opening and interacting with local file:// URLs (PDFs, HTML files) by passing Chromium flags that allow JavaScript access to local files. Added -C/--cursor flag for snapshots to include cursor-interactive elements like divs with onclick handlers or cursor:pointer styles, which is useful for modern web apps using custom clickable elements.

## 0.9.0

### Minor Changes

- 9d021bd: Add iOS Simulator and real device support for mobile Safari testing via Appium. New CLI commands include `device list` to show available simulators, `tap` and `swipe` for touch interactions, and the `--device` flag to specify which iOS device to use. Configure with `-p ios` provider flag or `AGENT_BROWSER_PROVIDER=ios` environment variable.

## 0.8.10

### Patch Changes

- 17dba8f: Add --stdin flag for eval command to read JavaScript from stdin, enabling heredoc usage for multiline scripts
- daeede4: Add --stdin flag for the eval command to read JavaScript from stdin, enabling heredoc usage for multiline scripts. Also fix binary permission issues on macOS/Linux when postinstall scripts don't run (e.g., with bun).

## 0.8.9

### Patch Changes

- 0dc36f2: Add --stdin flag for eval command to read JavaScript from stdin, enabling heredoc usage for multiline scripts

## 0.8.8

### Patch Changes

- 2771588: Added base64 encoding support for the eval command with -b/--base64 flag to avoid shell escaping issues when executing JavaScript. Updated documentation with AI agent setup instructions and reorganized the docs structure by consolidating agent mode content into the installation page.

## 0.8.7

### Patch Changes

- d24f753: Fixed browser launch options not being passed correctly when using persistent profiles, ensuring args, userAgent, proxy, and ignoreHTTPSErrors settings now work properly. Added pre-flight checks for socket path length limits and directory write permissions to provide clearer error messages when daemon startup fails. Improved error handling to properly exit with failure status when browser launch fails.

## 0.8.6

### Patch Changes

- d75350a: Improved daemon connection reliability by adding automatic retry logic for transient errors like connection resets, broken pipes, and temporary resource unavailability. The CLI now cleans up stale socket and PID files before starting a new daemon, and includes better detection of daemon responsiveness to handle race conditions during shutdown.

## 0.8.5

### Patch Changes

- cb2f8c3: Fixed version synchronization to automatically update Cargo.lock alongside Cargo.toml during releases, and made the CLI binary executable. This ensures the Rust CLI version stays in sync with the npm package version.

## 0.8.4

### Patch Changes

- 759302e: Fixed "Daemon not found" error when running through AI agents (e.g., Claude Code) by resolving symlinks in the executable path. Previously, npm global bin symlinks weren't being resolved correctly, causing intermittent daemon discovery failures.

## 0.8.3

### Patch Changes

- 4116a8a: Replaced shell-based CLI wrappers with a cross-platform Node.js wrapper to enable npx support on Windows. Added postinstall logic to patch npm's bin entry on global installs, allowing the native binary to be invoked directly with zero overhead. Added CI tests to verify global installation works correctly across all platforms.

## 0.8.2

### Patch Changes

- 7e6336f: Fixed the Windows CMD wrapper to use the native binary directly instead of routing through Node.js, improving startup performance and reliability. Added retry logic to the CI install command to handle transient failures during browser installation.

## 0.8.1

### Patch Changes

- 8eec634: Improved release workflow to validate binary file sizes and ensure binaries are executable after npm install. Updated documentation site with a new mobile navigation system and added v0.8.0 changelog entries. Reformatted CHANGELOG.md for better readability.

## v0.8.0

### New Features

- **Kernel cloud browser provider** - Connect to Kernel (https://kernel.sh) for remote browser infrastructure via `-p kernel` flag or `AGENT_BROWSER_PROVIDER=kernel`. Supports stealth mode, persistent profiles, and automatic profile find-or-create.
- **Ignore HTTPS certificate errors** - New `--ignore-https-errors` flag for working with self-signed certificates and development environments
- **Enhanced cookie management** - Extended `cookies set` command with `--url`, `--domain`, `--path`, `--httpOnly`, `--secure`, `--sameSite`, and `--expires` flags for setting cookies before page load

### Bug Fixes

- Fixed tab list command not recognizing new pages opened via clicks or `target="_blank"` links (#275)
- Fixed `check` command hanging indefinitely (#272)
- Fixed `set device` not applying deviceScaleFactor - HiDPI screenshots now work correctly (#270)
- Fixed state load and profile persistence not working in v0.7.6 (#268)
- Screenshots now save to temp directory when no path is provided (#247)

### Security

- Daemon and stream server now reject cross-origin connections (#274)

## 0.7.6

### Patch Changes

- a4d0c26: Allow null values for the screenshot selector field. Previously, passing a null selector would fail validation, but now it is properly handled as an optional value.

## 0.7.5

### Patch Changes

- 8c2a6ec: Fix GitHub release workflow to handle existing releases. If a release already exists, binaries are uploaded to it instead of failing.

## 0.7.4

### Patch Changes

- 957b5e5: Fix binary permissions on install. npm doesn't preserve execute bits, so postinstall now ensures the native binary is executable.

## 0.7.3

### Patch Changes

- 161d8f5: Fix native binary distribution in npm package. Native binaries for all platforms (Linux x64/arm64, macOS x64/arm64, Windows x64) are now correctly included when publishing.

## 0.7.2

### Patch Changes

- 6afede2: Fix native binary distribution in npm package

  Native binaries for all platforms (Linux x64/arm64, macOS x64/arm64, Windows x64) are now included in the npm package. Previously, the release workflow published to npm before building binaries, causing "No binary found" errors on installation.

## 0.7.1

### Patch Changes

- Fix native binary distribution in npm package. Native binaries for all platforms (Linux x64/arm64, macOS x64/arm64, Windows x64) are now included in the npm package. Previously, the release workflow published to npm before building binaries, causing "No binary found" errors on installation.

## 0.7.0

### Minor Changes

- 316e649: ## New Features

  - **Cloud browser providers** - Connect to Browserbase or Browser Use for remote browser infrastructure via `-p` flag or `AGENT_BROWSER_PROVIDER` env var
  - **Persistent browser profiles** - Store cookies, localStorage, and login sessions across browser restarts with `--profile`
  - **Remote CDP WebSocket URLs** - Connect to remote browser services via WebSocket URL (e.g., `--cdp "wss://..."`)
  - **Download commands** - New `download` command and `wait --download` for file downloads with ref support
  - **Browser launch configuration** - New `--args`, `--user-agent`, and `--proxy-bypass` flags for fine-grained browser control
  - **Enhanced skills** - Hierarchical structure with references and templates for Claude Code

  ## Bug Fixes

  - Screenshot command now supports refs and has improved error messages
  - WebSocket URLs work in `connect` command
  - Fixed socket file location (uses `~/.agent-browser` instead of TMPDIR)
  - Windows binary path fix (.exe extension)
  - State load and path-based actions now show correct output messages

  ## Documentation

  - Added Claude Code marketplace plugin installation instructions
  - Updated skill documentation with references and templates
  - Improved error documentation
