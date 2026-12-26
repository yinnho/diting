# Diting Generative UI Examples

Zero-dependency, offline-first HTML/CSS/JS surfaces built to run inside Diting's isolated Generative UI Runtime:

- **[snake.html](./snake.html)** — Playable 20×20 HTML5 `<canvas>` 2D Snake game with `requestAnimationFrame` loop (pauses cleanly to 0% idle CPU when paused or game over), keyboard + D-pad controls, and live `:root` CSS theme updates.
- **[2048.html](./2048.html)** — Playable 4×4 CSS Grid 2048 game with keyboard, touch swipe (`> 24px`), and on-screen direction controls, live score/best/moves HUD, and win/game-over banners.

## 1. Headless Quality Gate (`diting ui-check`)

Verify layout, offline sandbox compliance, zero JS errors, non-blank rendering, and real touch-tap DOM mutations:

```sh
# Snake: tap Down (#btn-down) then Pause (#btn-pause)
diting ui-check examples/agent-ui/snake.html \
  --width 600 --height 820 --sandbox \
  --tap 155,734 --tap 380,655 \
  --out /tmp/snake.png

# 2048: tap Up (#btn-up), Right (#btn-right), then New Game (#btn-new)
diting ui-check examples/agent-ui/2048.html \
  --width 600 --height 820 --sandbox \
  --tap 150,640 --tap 208,688 --tap 390,680 \
  --out /tmp/2048.png
```

Both commands print a JSON report to `stdout` (`ok: true`, `js_errors: []`, `blank_frame: false`, and per-tap `hit_selector` / `dom_mutated` / `redraw_ms`).

## 2. Interactive Local Preview (`diting preview`)

Launch any local HTML file in an isolated sandbox and stream dirty-rect PNG frames interactively to your browser:

```sh
diting preview examples/agent-ui/snake.html --width 600 --height 820 --open
diting preview examples/agent-ui/2048.html  --width 600 --height 820 --open
```

Inside the browser player you can drive the surface with mouse, touch, wheel, and keyboard, toggle **Dirty rects** to visualize sub-rect patches, push live **Theme** updates, and inspect `window.__ditingHost` calls in the **Bridge** drawer.

## 3. On-Demand Sandboxed Sessions (`POST /ui/session`)

When the Diting HTTP server is running (default `DITING_BIND=127.0.0.1:8089`), agents can spawn interactive sandboxed surfaces programmatically and return a playable `/ui?session=...` URL:

```sh
curl -sS -X POST http://127.0.0.1:8089/ui/session \
  -H 'Content-Type: application/json' \
  -d "$(python3 -c 'import json; print(json.dumps({
    "title": "Snake",
    "width": 600,
    "height": 820,
    "html": open("examples/agent-ui/snake.html").read()
  }))')"
```

Response:

```json
{
  "session_id": "ui_...",
  "ws": "/ui/ws/ui_...",
  "url": "/ui?session=ui_..."
}
```

Open `http://127.0.0.1:8089/ui?session=<session_id>` (or open `http://127.0.0.1:8089/ui` directly to paste HTML in the built-in Sandbox Launcher).

## 4. Native / Embedded Compositor (`--ui-compositor`)

For native hosts (DRM/Wayland/desktop shells) that composite XRGB8888 frames directly from POSIX shared memory over a Unix Domain Socket:

```sh
diting --ui-compositor=/tmp/diting-ui.sock
```

Send NDJSON commands over `/tmp/diting-ui.sock` (one JSON object per line):

```json
{"op":"open","session":"demo","entry":"file:///abs/path/to/examples/agent-ui/snake.html","width":600,"height":820,"sandbox":true,"theme":{"bg":"#07130f","accent":"#34d399"},"preload_js":"window.__customInit = true;"}
{"op":"theme_update","session":"demo","theme":{"accent":"#a78bfa"}}
{"op":"touch","session":"demo","phase":"down","x":155,"y":734,"ts_ms":1700000000000}
{"op":"touch","session":"demo","phase":"up","x":155,"y":734,"ts_ms":1700000000040}
```

Diting replies with `opened` (including `shm_path`, `width`, `height`, `stride`, `format: "xrgb8888"`) followed by reactive `frame_ready` events carrying `{ seq, dirty: { x, y, w, h }, render_ms }` whenever the surface updates.

### Host Bridge (`window.__ditingHost`)

Every UI compositor surface receives a tamper-proof, nonce-authenticated `window.__ditingHost` before `preload_js` and page scripts run:

- `window.__ditingHost.call(method, params)` → `Promise<any>` (emits `host_call`, settled by host `host_reply`)
- `window.__ditingHost.onEvent((type, payload) => ...)` → unsubscribe function (receives `"theme_update"` and host-pushed `host_event` messages)
- `window.__ditingHost.theme()` → current `:root` theme object snapshot
- `window.__ditingHost.toast(message)` → emits `toast` event to host
- `window.__ditingHost.close()` → emits `close_request` event to host
