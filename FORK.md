# Fork notes: light-agent-browser

This fork of [vercel-labs/agent-browser](https://github.com/vercel-labs/agent-browser) makes [Lightpanda](https://github.com/lightpanda-io/browser) the default engine while staying backward compatible and easy to rebase on upstream.

## What differs from upstream

- **Default engine.** Without an explicit `--engine`, local launches use Lightpanda and fall back to Chrome (with a warning) on Windows, when Lightpanda is not installed, with a non-Lightpanda `--executable-path`, or with Chrome-only options. Explicit engines, `--cdp`, `--auto-connect`, and providers behave exactly as upstream.
- **Install.** `agent-browser install` downloads Lightpanda. `--with-chrome` and `--with-deps` add Chrome; `--engine chrome install` is the upstream behavior.
- **Screenshots and PDFs.** Lightpanda pages are rendered by Chrome from a serialized DOM, either in-process or through `agent-browser renderer serve` (`--screenshot-renderer`).
- **Local files.** Lightpanda only speaks http(s), so `file://` pages are served to it from disk through a reserved host (`http://file.agent-browser.invalid/...`), limited to the folders the session opened unless `--allow-file-access` is set. A local `.pdf` still relaunches the session with Chrome.
- **Packaging.** Upstream publishes each native binary as an `@agent-browser/cli-*` npm package (#2150). That scope is upstream's, so `light-agent-browser` keeps bundling all seven binaries in its own `bin/`, where the upstream launcher looks first. The `packages/@agent-browser/cli-*` folders stay in the tree, unpublished, so upstream release commits merge cleanly; `version:sync` keeps their versions aligned.

## Where the code lives

New behavior is isolated in fork-only files so upstream merges rarely conflict:

- `cli/src/native/engine.rs`: default engine resolution and fallback rules
- `cli/src/native/render/`: DOM serialization, local Chrome renderer, remote client, and the `renderer serve` HTTP service; `callers.rs` verifies per-caller HMAC tokens and admits renders under per-caller limits; `metrics.rs` serves `/metrics`; `live.rs` decides and runs live captures in a short-lived local Chrome; `guard.rs` holds the untrusted-input policy the service enforces (scripts off, public http(s) subresources only)
- `cli/src/native/file_url.rs`: `file://` pages on Lightpanda (URL mapping, allowed folders, serving files through `Fetch`)
- `cli/src/native/cdp/coherent.rs`: Chrome without the headless markers (User-Agent, automation flag, screen), and the per-target override that restores the client hints the User-Agent flag drops
- `cli/src/native/human.rs`: human mode (`--human-mode`, `AGENT_BROWSER_HUMAN_MODE`): engine check, click aim and pauses, key presses with a typist's pace, wheel scrolling
- `cli/src/native/brightdata.rs`: the Bright Data Browser API as the `brightdata` provider: endpoint and credentials from the environment (moved from the URL to an `Authorization` header), exit country, the CLI's longer wait for its commands, hints for its documented refusals, and the `captcha solve` command (`Captcha.solve`): its parser, handler, and result line
- `cli/src/native/sealed.rs`: sealed fields: `fill <sel> --sealed --origin <origin>` (value from stdin), `get origin <sel>` (frame origin, visibility through the browser's hit test, or a label-tolerant one on Lightpanda), the per-tab registry of sealed nodes and values, the gate that refuses reads of a sealed field (code `sealed`) and page script (code `sealed_page`) until the main frame navigates, and the redaction of every response, HAR and flow value. `sealed_e2e_tests.rs` runs it in Chrome and Lightpanda
- `cli/src/native/cdp/error_compat.rs`: decodes CDP errors with a string `code` (Bright Data's refusals) instead of failing the response
- `cli/src/native/lightpanda_tabs.rs`: several tabs on Lightpanda (1.0.4 and newer): adopts the session Lightpanda auto-attaches to a new tab, and explains the refusals of older builds, `window new`, and `tab keep frozen`
- `cli/src/native/page_hit_test.rs`: names the element a ref click would reach through `document.elementFromPoint` in an isolated world, for browsers without `DOM.getNodeForLocation` (Lightpanda)
- `cli/src/lightpanda_install.rs`: Lightpanda download for `install`
- `docker/renderer/`: renderer container image and Kubernetes example
- `FORK.md`: this file

Upstream files carry small, self-contained hooks:

- `cli/src/native/actions.rs`: engine resolution in `auto_launch_inner` (the only local launch path since upstream routed `launch` through the session settings, #2387 and #2396), `engine_is_default`/`force_chrome` state and the local `.pdf` relaunch in `handle_navigate` (its `auto_launch` is boxed, or a confirmed navigate overflows the test stack), `file_urls` state (recorded `--allow-file-access` at launch, cleared on `close`, reserved URL in `handle_navigate` and `handle_tab_new`, reserved-host requests served first in the `Fetch` handler, its pattern in `build_fetch_patterns`, `session_setup_pending`, and `apply_session_setup`, and `file://` shown in every response through `execute_command`), `rendererReason` in screenshot and pdf responses, `pending_launch_warning` and `screenshot_renderer` state, screenshot and diff screenshot routed through `render::capture_screenshot`, `pdf` routed through `render::capture_pdf` (the save path comes from upstream's `pdf_save_path`), renderer shutdown on `close`, and `handle_launch_with_deadline_prepared` boxing the launch future (with the fork's hooks it overflows a 2 MB stack in debug builds)
- `cli/src/native/mod.rs`: module registration
- Human mode hooks (`human.rs`): `daemon.rs` reads the variable in `run_daemon`; `actions.rs` sets the default `input_mode`, turns on the coherent fingerprint, keeps smooth scrolling, and checks the engine in `launch_browser_from_settings`, routes `handle_scroll` to `human::scroll`, and makes `move_mouse_interpolated` `pub(super)`; `engine.rs` resolves an unset engine to Chrome in `chrome_only_option`; `click_point.rs` aims in `largest_quad_center`; `interaction.rs` presses keys and paces them in `type_text_into_active_context` and pauses between click phases in `dispatch_click`; `forms.rs` types instead of inserting in `fill_steps`; `flags.rs` parses `--human-mode`; `connection.rs` passes it to the daemon's environment and restarts a daemon started with the other value (`daemon_config_compatible`); `main.rs` and `doctor/{launch,webgpu}.rs` set the daemon option; `mcp.rs` allows it in `extraArgs`
- `captcha solve` hooks (`brightdata.rs`): `commands.rs` routes `captcha` in `parse_command` and lists it in `is_top_level_command` (so `captcha --help` works); `actions.rs` dispatches `captcha_solve`; `output.rs` prints its result line (`captcha_solve_summary`) and has its help and a global help section; `mcp.rs` adds `agent_browser_captcha_solve` (`call_captcha_solve`, `captcha_solve_args`) with a parity test, in a `brightdata` tools profile of its own (a `ToolProfile::Brightdata` variant in the enum, its `parse`, `name`, `description` and `tools` arms, `BRIGHTDATA_PROFILE_TOOLS`, and the variant in the profile lists of `tool_profile_names`, `tool_profile_summaries` and the test `tool_catalog`), so it stays out of the default `core` profile; `native/stream/chat.rs` lets the dashboard chat run it (`ALLOWED_COMMANDS`)
- Bright Data provider hooks (`brightdata.rs`): `providers.rs` routes `brightdata` in `connect_provider_with_plugins_options_and_trust`; `actions.rs` passes its handshake headers next to AgentCore's; `cdp/types.rs` decodes `CdpError` through `error_compat::RawCdpError` (`cdp/mod.rs` registers it); `connection.rs` stores the daemon's provider in its config and raises `read_timeout_for` and `send_command_once`'s read timeout for Bright Data sessions; `cdp/client.rs` keeps the command timeout per client (`command_timeout`, `set_command_timeout`, default `CDP_COMMAND_TIMEOUT`), which `actions.rs` raises after attaching a Bright Data session
- Sealed field hooks (`sealed.rs`): `actions.rs` calls `sealed::gate` in `execute_command_inner` before the stream broadcast and the flow step, redacts the response at the end of `execute_command`, redacts the HAR in `handle_har_stop` and the flow's field value in `flow_active_field_value`, and forgets the values in `close_session`; `snapshot.rs` prints `[sealed]` for a sealed node; `render/mod.rs` masks a field with `data-agent-browser-sealed`, and every password field with a fixed `********`, in `SERIALIZE_DOCUMENT_JS`; `element.rs` returns `********` for a password field in `ELEMENT_INPUT_VALUE_JS` (Chrome and Firefox `get value`); `commands.rs` parses `get origin` and `fill --sealed` (`sealed::parse_fill`); `main.rs` reads the value from stdin (`sealed::take_stdin_value`), the only caller that does; `output.rs` prints its lines (`sealed::summary`) and has the help; `mcp.rs` adds `agent_browser_get_origin` and has no sealed fill, with tests
- `cli/src/native/click_point.rs`: `hit_test` falls back to `page_hit_test::element_at_point` when the browser does not implement `DOM.getNodeForLocation`. Upstream confirms every ref click with that method (#2611), and without the fallback `click`, `dblclick`, `hover`, and `check` on a ref fail on Lightpanda
- `cli/src/native/browser.rs`: `validate_lightpanda_options` accepts `--allow-file-access`
- `cli/src/native/cdp/client.rs`: `subscribe_session_with_buffer`, so the renderer's request gate gets a buffer that does not drop `Fetch.requestPaused` (`subscribe_session` keeps the upstream 16-event, drop-newest behavior). Upstream's `subscribe_methods` (#2110) does not replace it: its lossless taps only see broadcast events, and a private session's events never reach the broadcast
- `cli/src/native/cdp/lightpanda.rs`: `find_lightpanda` also checks the install directory
- `cli/src/native/cdp/chrome.rs`: the "Chrome cache directory" warning ignores Lightpanda entries
- `cli/src/native/cdp/chrome.rs`: `coherent_fingerprint` option and its hooks in `build_chrome_args` and `launch_chrome`, and `ChromeProcess::user_agent_override`; `browser.rs` applies that override to the first tab in `launch` and exposes it as `coherent_user_agent_override`; `actions.rs` applies it in `apply_session_setup_reporting` when no User-Agent was set, counts it in `session_setup_pending` (so `tab new <url>` waits for it), and reads `AGENT_BROWSER_COHERENT_CHROME` in `auto_launch_inner`; `session_settings/running.rs` sets the field to `false` in `launch_options`; `doctor/chrome.rs` exposes `query_chrome_version` and bounds its stdout read by the same deadline
- `cli/src/install.rs`: `run_install` installs Lightpanda first; Chrome install moved to `install_chrome`, which keeps upstream's `check_install_platform` guard
- `cli/src/native/actions.rs`: `warn_if_browser_outdated` skips Lightpanda (`engine::skips_chrome_version_check`), whose `Browser.getVersion` reports a fixed Chrome product
- `cli/src/native/browser.rs`: on Lightpanda, `tab_new` taps `Target.attachedToTarget` around `Target.createTarget` and adopts the auto-attached session instead of attaching a second one (Lightpanda sends a page's `Page.*` events only to the first session, so a load wait on the second never ends under `--allowed-domains`), and maps `TargetAlreadyLoaded`; `set_tab_keep` refuses `frozen`; `resolve_tab_ref` also matches label-shaped Lightpanda target ids (`FID-<n>`); `is_lightpanda` reads the launched process
- `cli/src/native/actions.rs`: `handle_window_new` maps Lightpanda's single-browser-context error (`lightpanda_tabs::explain_create_context_error`)
- `cli/src/connection.rs`: `send_command` waits for the daemon to exit after a successful `close`, so the next command starts a fresh daemon (upstream #2134; drop this hook once upstream fixes it)
- `cli/src/main.rs`: `renderer` command, install flags, launch warning printed on stderr
- `cli/src/output.rs`: response warnings printed for every action, help text
- `cli/src/flags.rs`, `cli/src/commands.rs`, `cli/src/mcp.rs`, `agent-browser.schema.json`: `--screenshot-renderer` plumbing, per-command `rendererToken` forwarding, and MCP parity; the MCP tools' `renderer` argument rejects renderer URLs (`mcp_renderer`), which, like the network flags upstream rejects in `extraArgs` (#2181), only the server's environment or config may set. `--screenshot-renderer` is in `MCP_TOOL_GLOBALS`, so the screenshot, pdf, and diff screenshot tools may pass it while `extraArgs` still may not
- `packages/@agent-browser/sandbox/mcp-tools.json`: the MCP tool catalog snapshot includes the fork's tool arguments. On a conflict, regenerate it with `pnpm mcp-tools:sync`
- `cli/src/native/actions.rs` also lists `rendererToken` in `ENVELOPE_KEYS`, so dashboard broadcasts and recorded flows drop it
- `cli/tests/tls_cli.rs`: the Chrome manifest trust test runs `--engine chrome install`
- `cli/tests/pin_tab_cli.rs`: `Sessions::command` sets `AGENT_BROWSER_ENGINE=chrome`, because these tests attach a second CDP client to the first session's browser and Lightpanda shows each CDP connection only its own pages. CI's `install --with-deps` installs Lightpanda, so without it the binary would default to Lightpanda there
- `scripts/postinstall.js`: install reminder mentions Lightpanda, and the download fallback uses the fork's GitHub releases
- `package.json`: `files` ships all of `bin/`, and there are no `optionalDependencies` on the `@agent-browser/cli-*` packages
- `scripts/link-native.js`: accepts `light-agent-browser` as the package directory for pnpm shims and Windows shims
- `scripts/check-version-sync.js`: skips the check that `package.json` lists every `@agent-browser/cli-*` package
- `.github/workflows/release.yml`: moves the binaries into `bin/` and verifies them instead of staging and publishing the platform packages; publishes as `light-agent-browser` and never publishes the `@agent-browser` scope
- `.github/workflows/ci.yml`: the global install job packs `light-agent-browser` with the binary in `bin/`
- `test/launcher.test.mjs`: a pnpm shim test under the `light-agent-browser` package directory
- Documentation: `README.md` (upstream's short README with the fork's sections), `skill-data/core/`, `docs/content/docs/`

The upstream e2e suite assumes Chrome without naming an engine, so test builds resolve an unset engine to Chrome (see `resolve_launch_engine`). Fork behavior is covered by unit tests in `engine.rs`, `file_url.rs`, `lightpanda_tabs.rs`, and `render/` and by `e2e_lightpanda_screenshot_renderers`, `e2e_lightpanda_opens_file_urls`, `e2e_lightpanda_click_ref`, `e2e_lightpanda_tabs`, and `e2e_lightpanda_tab_new_with_allowed_domains`.

## Syncing with upstream

```bash
git remote add upstream https://github.com/vercel-labs/agent-browser.git   # once
git fetch upstream
git merge upstream/main          # or: git rebase upstream/main
cd cli && cargo test && cargo clippy --all-targets
LIGHTPANDA_BIN=~/.agent-browser/browsers/lightpanda-1.0.6/lightpanda \
  cargo test e2e_lightpanda -- --ignored --test-threads=1
```

When resolving conflicts, keep upstream's version of a hunk and re-apply the fork hook listed above. Pay attention to upstream changes that:

- add a new launch path in `actions.rs` (it needs the same `engine::resolve_launch_engine` call as `auto_launch_inner`)
- add a Chrome-only launch option (add it to `engine::chrome_only_option`)
- add a new screenshot or PDF entry point (route it through `render::capture_screenshot` or `render::capture_pdf`)
- change `install.rs` or the Lightpanda launcher
- call a CDP method Lightpanda does not implement on a common path such as clicking, typing, or snapshots. `cargo test` and CI run Chrome only, so run the Lightpanda e2e tests above before merging a sync
- change the npm packaging (`bin/agent-browser.js`, `scripts/native.js`, `scripts/link-native.js`, `scripts/postinstall.js`, `release.yml`), which must keep finding the binary in this package's `bin/`

Upstream release commits conflict in the version files (`package.json`, `cli/Cargo.toml`, `cli/Cargo.lock`, `packages/*`) and in both changelogs. Never resolve them by taking upstream's whole file (`git checkout --theirs`): `package.json` and `cli/Cargo.toml` carry the fork's identity (npm name `light-agent-browser`, repository, homepage, description, keywords), and a release with upstream's name would try to publish `agent-browser`. Take only the version lines, then check that `git diff origin/main -- package.json cli/Cargo.toml` changes nothing but the version. In `CHANGELOG.md`, keep exactly one `release:start`/`release:end` pair, around the fork's entry for the release.

Bump `LIGHTPANDA_VERSION` in `cli/src/lightpanda_install.rs` when adopting a new Lightpanda release.
