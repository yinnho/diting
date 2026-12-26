use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::shm::{DirtyRect, FrameSink, ShmSurface};
use super::{DEFAULT_UI_SOCKET, parse_cli_flag, start};

struct TestClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

impl TestClient {
    async fn connect(sock: &Path) -> Self {
        let stream = UnixStream::connect(sock)
            .await
            .expect("connect to ui-compositor UDS");
        let (r, w) = stream.into_split();
        Self {
            reader: BufReader::new(r),
            writer: w,
        }
    }

    async fn send(&mut self, cmd: &Value) {
        let mut line = serde_json::to_string(cmd).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn next_event(&mut self, timeout: Duration) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(timeout, self.reader.read_line(&mut line))
            .await
            .expect("timed out waiting for compositor event")
            .expect("read error on compositor UDS");
        assert!(n > 0, "unexpected EOF on compositor UDS");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON event {line:?}: {e}"))
    }

    async fn expect_no_event(&mut self, window: Duration) {
        let mut line = String::new();
        match tokio::time::timeout(window, self.reader.read_line(&mut line)).await {
            Err(_) => {}
            Ok(Ok(0)) => panic!("unexpected EOF while expecting idle silence"),
            Ok(Ok(_)) => panic!("expected idle silence, but received unexpected event: {line}"),
            Ok(Err(e)) => panic!("read error while expecting idle silence: {e}"),
        }
    }

    async fn recv_until(&mut self, event_name: &str, timeout: Duration) -> (Value, Vec<Value>) {
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::new();
        loop {
            let rem = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| {
                    panic!("timed out waiting for event '{event_name}'; received so far: {seen:?}")
                });
            let ev = self.next_event(rem).await;
            if ev.get("event").and_then(Value::as_str) == Some(event_name) {
                return (ev, seen);
            }
            seen.push(ev);
        }
    }
}

/// Read pixel `(x, y)` from an XRGB8888 SHM file at `slot` using the exact
/// little-endian formula used by compositor hosts: `u32::from_le_bytes(...) & 0x00FF_FFFF`.
fn read_xrgb_pixel(
    shm_path: &Path,
    width: usize,
    height: usize,
    stride: usize,
    slot: usize,
    x: usize,
    y: usize,
) -> u32 {
    let mut f = File::open(shm_path).expect("open SHM file");
    let slot_off = (slot * stride * height) as u64;
    let off = slot_off + (y * stride + x * 4) as u64;
    f.seek(SeekFrom::Start(off)).unwrap();
    let mut raw = [0u8; 4];
    f.read_exact(&mut raw).unwrap();
    assert!(x < width && y < height);
    u32::from_le_bytes(raw) & 0x00FF_FFFF
}

async fn wait_for_unlink(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("expected SHM path {} to be unlinked", path.display());
}

#[test]
fn cli_flag_parsing_supports_bare_equals_and_space_forms() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(parse_cli_flag(&a(&["diting"])), None);
    assert_eq!(
        parse_cli_flag(&a(&["diting", "--ui-compositor=/tmp/custom.sock"])),
        Some(PathBuf::from("/tmp/custom.sock"))
    );
    assert_eq!(
        parse_cli_flag(&a(&["diting", "--ui-compositor", "/tmp/spaced.sock"])),
        Some(PathBuf::from("/tmp/spaced.sock"))
    );
    // When followed by another flag, `--ui-compositor` does not consume it.
    let expected_default = std::env::var("DITING_UI_SOCKET")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_UI_SOCKET));
    assert_eq!(
        parse_cli_flag(&a(&["diting", "--ui-compositor", "--hide-scrollbars"])),
        Some(expected_default)
    );
}

#[test]
fn shm_surface_subrect_and_scroll_shift_produce_exact_xrgb_pixels() {
    let mut surf = ShmSurface::create("unit-shift", 4, 4, false).expect("create SHM");
    let shm_path = surf.path().to_path_buf();
    let mut rgba = vec![0u8; 4 * 4 * 4];
    // Row 0 red (#ff0000), row 1 green (#00ff00), row 2 blue (#0000ff), row 3 white (#ffffff).
    let colors = [
        [0xff, 0x00, 0x00],
        [0x00, 0xff, 0x00],
        [0x00, 0x00, 0xff],
        [0xff, 0xff, 0xff],
    ];
    for (y, color) in colors.iter().enumerate() {
        for x in 0..4 {
            let off = (y * 4 + x) * 4;
            rgba[off] = color[0];
            rgba[off + 1] = color[1];
            rgba[off + 2] = color[2];
            rgba[off + 3] = 0xff;
        }
    }
    let fw = surf.write_full_rgba_force(&rgba).unwrap();
    assert_eq!(fw.slot, None);
    assert_eq!(
        fw.dirty,
        DirtyRect {
            x: 0,
            y: 0,
            w: 4,
            h: 4
        }
    );
    assert_eq!(read_xrgb_pixel(&shm_path, 4, 4, 16, 0, 1, 0), 0x00FF_0000);

    // Patch a single pixel (2, 1) to #123456.
    let sub = surf
        .write_subrect_rgba(2, 1, 1, 1, &[0x12, 0x34, 0x56, 0xff])
        .unwrap()
        .expect("dirty subrect");
    assert_eq!(
        sub.dirty,
        DirtyRect {
            x: 2,
            y: 1,
            w: 1,
            h: 1
        }
    );
    assert_eq!(read_xrgb_pixel(&shm_path, 4, 4, 16, 0, 2, 1), 0x0012_3456);

    // Scroll content up by 1 row (`shift_y = -1`) and paint new bottom strip row 3 with #abcdef.
    let bottom_strip = [0xab, 0xcd, 0xef, 0xff].repeat(4);
    let scrolled = surf
        .apply_scroll_shift_and_strips(0, -1, &[(0, 3, 4, 1, &bottom_strip)])
        .unwrap()
        .expect("scrolled frame");
    assert_eq!(
        scrolled.dirty,
        DirtyRect {
            x: 0,
            y: 0,
            w: 4,
            h: 4
        }
    );
    // Old row 1 pixel (2, 1) moved to (2, 0), and row 3 is now #abcdef.
    assert_eq!(read_xrgb_pixel(&shm_path, 4, 4, 16, 0, 2, 0), 0x0012_3456);
    assert_eq!(read_xrgb_pixel(&shm_path, 4, 4, 16, 0, 0, 3), 0x00AB_CDEF);

    drop(surf);
    assert!(!shm_path.exists(), "Drop must unlink SHM file");
}

#[tokio::test]
async fn ui_compositor_open_render_xrgb_shm_touch_tap_theme_update_and_close_unlinks_shm() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body {
    margin: 0;
    padding: 0;
    width: 320px;
    height: 240px;
    background: var(--bg, #010203);
    overflow: hidden;
  }
  #btn {
    position: fixed;
    left: 40px;
    top: 40px;
    width: 120px;
    height: 80px;
    background: #aa2211;
    border: 0;
  }
</style>
</head>
<body>
  <button id="btn"></button>
  <script>
    const btn = document.getElementById("btn");
    btn.addEventListener("click", () => {
      btn.style.background = "#11cc44";
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("ui.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    assert_eq!(handle.socket_path(), sock.as_path());
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "UDS socket must have 0o600 permissions");

    let mut client = TestClient::connect(&sock).await;
    client
        .send(&json!({
            "op": "open",
            "session": "surface-main",
            "entry": entry.to_string_lossy(),
            "width": 320,
            "height": 240,
            "sandbox": true,
            "app_root": app_dir.to_string_lossy(),
            "theme": {
                "mode": "dark",
                "bg": "#1a2b3c",
                "accent": "#336699"
            }
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    assert_eq!(opened["session"], "surface-main");
    assert_eq!(opened["width"], 320);
    assert_eq!(opened["height"], 240);
    assert_eq!(opened["stride"], 320 * 4);
    assert_eq!(opened["format"], "xrgb8888");
    assert!(
        opened.get("slots").is_none(),
        "single-buffered opened must omit slots: {opened}"
    );
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    assert!(shm_path.is_file());

    let frame1 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(frame1["event"], "frame_ready");
    assert_eq!(frame1["session"], "surface-main");
    assert_eq!(frame1["seq"], 1);
    assert_eq!(frame1["dirty"], json!({"x": 0, "y": 0, "w": 320, "h": 240}));
    assert!(
        frame1.get("slot").is_none(),
        "single-buffered frame_ready must omit slot: {frame1}"
    );
    assert!(frame1["render_ms"].is_u64());

    // Verify exact XRGB8888 pixels for both theme background and button.
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 10, 10),
        0x001A_2B3C
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 100, 80),
        0x00AA_2211
    );

    // Tap the button -> DOM click turns it #11cc44 with a tight dirty rect.
    client
        .send(&json!({
            "op": "touch",
            "session": "surface-main",
            "phase": "down",
            "x": 100,
            "y": 80,
            "ts_ms": 1000
        }))
        .await;
    client
        .send(&json!({
            "op": "touch",
            "session": "surface-main",
            "phase": "up",
            "x": 100,
            "y": 80,
            "ts_ms": 1020
        }))
        .await;

    let (frame2, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame2["seq"], 2);
    assert!(frame2.get("slot").is_none());
    let dw = frame2["dirty"]["w"].as_u64().unwrap();
    let dh = frame2["dirty"]["h"].as_u64().unwrap();
    assert!(
        dw < 320 && dh < 240 && dw > 0 && dh > 0,
        "button tap must emit a tight dirty rect, got {}",
        frame2["dirty"]
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 100, 80),
        0x0011_CC44
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 10, 10),
        0x001A_2B3C
    );

    // Theme update flips :root --bg immediately.
    client
        .send(&json!({
            "op": "theme_update",
            "session": "surface-main",
            "theme": {
                "mode": "light",
                "bg": "#e0e8f0"
            }
        }))
        .await;
    let (frame3, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame3["seq"], 3);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 10, 10),
        0x00E0_E8F0
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 100, 80),
        0x0011_CC44
    );

    // Reload resets DOM state while preserving latest theme.
    client
        .send(&json!({"op": "reload", "session": "surface-main"}))
        .await;
    let (frame4, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame4["seq"], 4);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 10, 10),
        0x00E0_E8F0
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 100, 80),
        0x00AA_2211
    );

    // Close unlinks SHM file cleanly.
    client
        .send(&json!({"op": "close", "session": "surface-main"}))
        .await;
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;

    drop(client);
    handle.shutdown().await;
    assert!(!sock.exists(), "shutdown must unlink UDS socket");
}

#[tokio::test]
async fn ui_compositor_sandbox_blocks_network_and_path_escape_and_cuts_infinite_loop_in_50ms() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let secret = tmp.path().join("secret.html");
    std::fs::write(&secret, "<html><body>top-secret</body></html>").unwrap();

    let bad_entry = app_dir.join("index.html");
    std::fs::write(
        &bad_entry,
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; width: 240px; height: 240px; background: #202020; }
  #spin { position: fixed; left: 20px; top: 20px; width: 180px; height: 120px; background: #cc3322; border: 0; }
</style>
</head>
<body>
  <button id="spin"></button>
  <script>
    fetch('../secret.html').then(
      () => window.__ditingHost.toast('escape:ALLOWED'),
      () => window.__ditingHost.toast('escape:BLOCKED')
    );
    fetch('https://example.com/').then(
      () => window.__ditingHost.toast('net:ALLOWED'),
      () => window.__ditingHost.toast('net:BLOCKED')
    );
    document.getElementById('spin').addEventListener('click', () => {
      while (true) {}
    });
  </script>
</body>
</html>"#,
    )
    .unwrap();

    let good_entry = app_dir.join("recovery.html");
    std::fs::write(
        &good_entry,
        "<!doctype html><html><body style='margin:0;width:240px;height:240px;background:#123456;'></body></html>",
    )
    .unwrap();

    let sock = tmp.path().join("sandbox.sock");
    let handle = start(sock.clone()).await.unwrap();
    let mut client = TestClient::connect(&sock).await;

    // 1. Entry path escaping app_root must fail immediately with `code: "sandbox"`.
    client
        .send(&json!({
            "op": "open",
            "session": "escape-attempt",
            "entry": secret.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 240,
            "height": 240,
            "sandbox": true
        }))
        .await;
    let esc_err = client.next_event(Duration::from_secs(5)).await;
    assert_eq!(esc_err["event"], "error");
    assert_eq!(esc_err["code"], "sandbox");

    // 2. In-root sandboxed app blocks relative escape + network egress, and cuts onclick loop in ~50ms.
    client
        .send(&json!({
            "op": "open",
            "session": "spin-app",
            "entry": bad_entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 240,
            "height": 240,
            "sandbox": true,
            "interact_timeout_ms": 50
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _frame = client.next_event(Duration::from_secs(10)).await;

    // Collect the two sandbox-denial toasts emitted by the rejected fetches.
    let mut toasts = Vec::new();
    let toast_deadline = Instant::now() + Duration::from_secs(5);
    while toasts.len() < 2 {
        let rem = toast_deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for sandbox block toasts");
        let ev = client.next_event(rem).await;
        if ev["event"] == "toast" {
            toasts.push(ev["message"].as_str().unwrap().to_string());
        }
    }
    assert!(
        toasts.iter().any(|t| t == "escape:BLOCKED"),
        "toasts={toasts:?}"
    );
    assert!(
        toasts.iter().any(|t| t == "net:BLOCKED"),
        "toasts={toasts:?}"
    );

    // Trigger infinite loop inside onclick -> js_timeout in < 500ms.
    let t0 = Instant::now();
    client
        .send(&json!({"op": "touch", "session": "spin-app", "phase": "down", "x": 100, "y": 80}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "spin-app", "phase": "up", "x": 100, "y": 80}))
        .await;
    let (err_ev, _) = client.recv_until("error", Duration::from_secs(2)).await;
    let elapsed = t0.elapsed();
    assert_eq!(err_ev["code"], "js_timeout", "got {err_ev}");
    assert!(
        elapsed < Duration::from_millis(500),
        "50ms watchdog must cut spinning click handler well under 500ms, took {elapsed:?}"
    );
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;

    // 3. Server immediately recovers and opens a fresh clean session.
    client
        .send(&json!({
            "op": "open",
            "session": "clean-after-timeout",
            "entry": good_entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 240,
            "height": 240,
            "sandbox": true
        }))
        .await;
    let opened2 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened2["event"], "opened");
    assert_eq!(opened2["session"], "clean-after-timeout");
    let shm2 = PathBuf::from(opened2["shm_path"].as_str().unwrap());
    let frame2 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(frame2["event"], "frame_ready");
    assert_eq!(
        read_xrgb_pixel(&shm2, 240, 240, 960, 0, 10, 10),
        0x0012_3456
    );

    drop(client);
    wait_for_unlink(&shm2, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[tokio::test]
async fn ui_compositor_oom_emits_error_and_recovers() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let oom_entry = app_dir.join("oom.html");
    std::fs::write(
        &oom_entry,
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; width: 200px; height: 200px; background: #101010; }
  #blow { position: fixed; left: 10px; top: 10px; width: 180px; height: 180px; background: #552222; border: 0; }
</style>
</head>
<body>
  <button id="blow"></button>
  <script>
    document.getElementById('blow').addEventListener('click', () => {
      const buf = new Uint8Array(64 * 1024 * 1024);
      buf[0] = 1;
      buf[buf.length - 1] = 2;
      window.__retained = buf;
    });
  </script>
</body>
</html>"#,
    )
    .unwrap();
    let good_entry = app_dir.join("ok.html");
    std::fs::write(
        &good_entry,
        "<!doctype html><html><body style='margin:0;width:200px;height:200px;background:#224466;'></body></html>",
    )
    .unwrap();

    let sock = tmp.path().join("oom.sock");
    let handle = start(sock.clone()).await.unwrap();
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "oom-app",
            "entry": oom_entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 200,
            "height": 200,
            "sandbox": true,
            "heap_cap_mb": 48,
            "interact_timeout_ms": 500
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm1 = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _frame1 = client.next_event(Duration::from_secs(10)).await;

    client
        .send(&json!({"op": "touch", "session": "oom-app", "phase": "down", "x": 100, "y": 100}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "oom-app", "phase": "up", "x": 100, "y": 100}))
        .await;

    let (err_ev, _) = client.recv_until("error", Duration::from_secs(5)).await;
    assert_eq!(err_ev["code"], "oom", "expected oom error, got {err_ev}");
    wait_for_unlink(&shm1, Duration::from_secs(5)).await;

    // Fresh session opens cleanly after OOM teardown.
    client
        .send(&json!({
            "op": "open",
            "session": "post-oom",
            "entry": good_entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 200,
            "height": 200,
            "sandbox": true
        }))
        .await;
    let opened2 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened2["event"], "opened");
    let shm2 = PathBuf::from(opened2["shm_path"].as_str().unwrap());
    let frame2 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(frame2["event"], "frame_ready");
    assert_eq!(
        read_xrgb_pixel(&shm2, 200, 200, 800, 0, 10, 10),
        0x0022_4466
    );

    drop(client);
    wait_for_unlink(&shm2, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[tokio::test]
async fn ui_compositor_host_bridge_preload_js_call_reply_event_toast_and_close_request() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("bridge.html");
    std::fs::write(
        &entry,
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; width: 200px; height: 200px; background: #101820; }
  #box { position: fixed; left: 20px; top: 20px; width: 120px; height: 120px; background: #303030; }
</style>
</head>
<body>
  <div id="box"></div>
  <script>
    // Attempt spoofing via console.debug and forged dispatcher token — both must be ignored.
    console.debug('\x00__diting_binding__:{"name":"__diting_host_call","nonce":"forged","payload":"{\\"kind\\":\\"toast\\",\\"message\\":\\"SPOOFED\\"}"}');
    const fakeRes = globalThis.__ditingHostDispatch("wrong-nonce", "event", "ping", { n: 999 });
    const frozenOk = Object.isFrozen(window.__ditingHost);
    const rootStyle = document.documentElement.style;
    const varsOk = rootStyle.getPropertyValue('--font_scale') === '1.5'
      && rootStyle.getPropertyValue('--font-scale') === '1.5'
      && document.documentElement.dataset.theme === 'dark'
      && window.__ditingHost.statePath === '/tmp/surface-state.json'
      && window.__ditingHost.theme().mode === 'dark'
      && fakeRes === false
      && frozenOk === true;

    window.__ditingHost.onEvent((type, payload) => {
      if (type === 'ping') {
        window.__ditingHost.toast('pong:' + payload.n);
      }
    });

    window.__customSdk.invoke('echo', { v: 42, varsOk }).then((res) => {
      document.getElementById('box').style.background = res.color;
      window.__ditingHost.toast('reply:' + res.label);
      window.__ditingHost.close();
    });
  </script>
</body>
</html>"#,
    )
    .unwrap();

    let sock = tmp.path().join("bridge.sock");
    let handle = start(sock.clone()).await.unwrap();
    let mut client = TestClient::connect(&sock).await;

    let preload_js = r#"
      window.__customSdk = Object.freeze({
        invoke: (method, params) => window.__ditingHost.call(method, params),
      });
    "#;

    client
        .send(&json!({
            "op": "open",
            "session": "bridge-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "state_path": "/tmp/surface-state.json",
            "width": 200,
            "height": 200,
            "sandbox": true,
            "theme": { "mode": "dark", "font_scale": 1.5 },
            "preload_js": preload_js
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());

    let (call_ev, before_call) = client.recv_until("host_call", Duration::from_secs(5)).await;
    assert!(
        !before_call
            .iter()
            .any(|e| e["event"] == "toast" && e["message"] == "SPOOFED"),
        "spoofed binding message must be rejected: {before_call:?}"
    );
    assert_eq!(call_ev["session"], "bridge-sess");
    assert_eq!(call_ev["id"], 1);
    assert_eq!(call_ev["method"], "echo");
    assert_eq!(call_ev["params"]["v"], 42);
    assert_eq!(call_ev["params"]["varsOk"], true);

    // Push a host_event and verify the registered onEvent listener responds via toast.
    client
        .send(&json!({
            "op": "host_event",
            "session": "bridge-sess",
            "type": "ping",
            "payload": { "n": 7 }
        }))
        .await;
    let (pong_toast, _) = client.recv_until("toast", Duration::from_secs(5)).await;
    assert_eq!(pong_toast["message"], "pong:7");

    // Settle the pending Promise via host_reply -> updates DOM color, emits toast + close_request + frame_ready.
    client
        .send(&json!({
            "op": "host_reply",
            "session": "bridge-sess",
            "id": 1,
            "ok": true,
            "result": { "color": "#22dd88", "label": "resolved-42" }
        }))
        .await;

    let mut got_reply_toast = false;
    let mut got_close_req = false;
    let mut got_frame = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(got_reply_toast && got_close_req && got_frame) {
        let rem = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for host_reply effects");
        let ev = client.next_event(rem).await;
        match ev["event"].as_str().unwrap_or("") {
            "toast" => {
                assert_ne!(ev["message"], "SPOOFED");
                if ev["message"] == "reply:resolved-42" {
                    got_reply_toast = true;
                }
            }
            "close_request" => {
                assert_eq!(ev["session"], "bridge-sess");
                got_close_req = true;
            }
            "frame_ready"
                if read_xrgb_pixel(&shm_path, 200, 200, 800, 0, 60, 60) == 0x0022_DD88 =>
            {
                got_frame = true;
            }
            _ => {}
        }
    }

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[tokio::test]
async fn ui_compositor_ime_focus_text_input_and_ime_blur() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("ime.html");
    std::fs::write(
        &entry,
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; width: 320px; height: 240px; background: #ffffff; }
  #q { position: fixed; left: 20px; top: 30px; width: 200px; height: 40px; border: 1px solid #333; }
  #outside { position: fixed; left: 20px; top: 130px; width: 200px; height: 60px; background: #eeeeee; }
</style>
</head>
<body>
  <form id="f"><input id="q" type="search" value=""></form>
  <div id="outside">tap outside</div>
  <script>
    const q = document.getElementById('q');
    document.getElementById('f').addEventListener('submit', (e) => {
      e.preventDefault();
      window.__ditingHost.toast('submitted:' + q.value);
    });
  </script>
</body>
</html>"#,
    )
    .unwrap();

    let sock = tmp.path().join("ime.sock");
    let handle = start(sock.clone()).await.unwrap();
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "ime-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 320,
            "height": 240,
            "sandbox": true
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _frame = client.next_event(Duration::from_secs(10)).await;

    // Tap inside <input id="q" type="search"> -> emits ime_focus with rect + input_type.
    client
        .send(&json!({"op": "touch", "session": "ime-sess", "phase": "down", "x": 100, "y": 50}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "ime-sess", "phase": "up", "x": 100, "y": 50}))
        .await;
    let (focus_ev, _) = client.recv_until("ime_focus", Duration::from_secs(5)).await;
    assert_eq!(focus_ev["session"], "ime-sess");
    assert_eq!(focus_ev["input_type"], "search");
    assert_eq!(focus_ev["value"], "");
    assert!(focus_ev["rect"]["w"].as_u64().unwrap() > 0);
    assert!(focus_ev["rect"]["h"].as_u64().unwrap() > 0);

    // Send text_input with submit=true -> updates value + submits form.
    client
        .send(&json!({
            "op": "text_input",
            "session": "ime-sess",
            "text": "hello",
            "submit": true
        }))
        .await;
    let mut saw_value_update = false;
    let mut saw_submit = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(saw_value_update && saw_submit) {
        let rem = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for text_input IME update + submit");
        let ev = client.next_event(rem).await;
        match ev["event"].as_str().unwrap_or("") {
            "ime_focus" if ev["value"] == "hello" => saw_value_update = true,
            "toast" if ev["message"] == "submitted:hello" => saw_submit = true,
            _ => {}
        }
    }

    // Tap outside on non-focusable div -> emits ime_blur.
    client
        .send(&json!({"op": "touch", "session": "ime-sess", "phase": "down", "x": 100, "y": 160}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "ime-sess", "phase": "up", "x": 100, "y": 160}))
        .await;
    let (blur_ev, _) = client.recv_until("ime_blur", Duration::from_secs(5)).await;
    assert_eq!(blur_ev["session"], "ime-sess");

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[tokio::test]
async fn ui_compositor_double_buffer_toggles_slot_and_static_page_stays_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("dbuf.html");
    std::fs::write(
        &entry,
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; width: 200px; height: 200px; background: #102030; }
  #box { position: fixed; left: 40px; top: 40px; width: 100px; height: 100px; background: #cc1122; border: 0; }
</style>
</head>
<body>
  <button id="box"></button>
  <script>
    let flipped = false;
    const box = document.getElementById('box');
    box.addEventListener('click', () => {
      flipped = !flipped;
      box.style.background = flipped ? '#11cc22' : '#2244dd';
    });
  </script>
</body>
</html>"#,
    )
    .unwrap();

    let sock = tmp.path().join("dbuf.sock");
    let handle = start(sock.clone()).await.unwrap();
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "dbuf-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 200,
            "height": 200,
            "sandbox": true,
            "double_buffer": true
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    assert_eq!(opened["slots"], 2);
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let expected_len = (200 * 200 * 4 * 2) as u64;
    assert_eq!(std::fs::metadata(&shm_path).unwrap().len(), expected_len);

    let frame1 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(frame1["event"], "frame_ready");
    assert_eq!(frame1["seq"], 1);
    assert_eq!(frame1["slot"], 0);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 200, 200, 800, 0, 80, 80),
        0x00CC_1122
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 200, 200, 800, 0, 5, 5),
        0x0010_2030
    );

    // Static page has no timers/animations/async ops: must emit zero spurious frames for 200ms.
    client.expect_no_event(Duration::from_millis(200)).await;

    // First tap publishes to slot 1 with both updated box and intact background.
    client
        .send(&json!({"op": "touch", "session": "dbuf-sess", "phase": "down", "x": 80, "y": 80}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "dbuf-sess", "phase": "up", "x": 80, "y": 80}))
        .await;
    let (frame2, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame2["seq"], 2);
    assert_eq!(frame2["slot"], 1);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 200, 200, 800, 1, 80, 80),
        0x0011_CC22
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 200, 200, 800, 1, 5, 5),
        0x0010_2030
    );

    // Second tap toggles back to slot 0.
    client
        .send(&json!({"op": "touch", "session": "dbuf-sess", "phase": "down", "x": 80, "y": 80}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "dbuf-sess", "phase": "up", "x": 80, "y": 80}))
        .await;
    let (frame3, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame3["seq"], 3);
    assert_eq!(frame3["slot"], 0);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 200, 200, 800, 0, 80, 80),
        0x0022_44DD
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 200, 200, 800, 0, 5, 5),
        0x0010_2030
    );

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}
