#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;

use super::input_map::{
    KeyPhase, build_key_event, build_mouse_event, map_ui_modifiers_to_v8, parse_key_phase,
};
use super::preview::{PreviewParseOutcome, parse_preview_cli_args};
#[cfg(unix)]
use super::shm::ShmSurface;
use super::shm::{ChannelFrameSink, DirtyRect, FrameSink};
#[cfg(unix)]
use super::start;
use super::{DEFAULT_UI_SOCKET, parse_cli_flag, preview_routes};

#[cfg(unix)]
struct TestClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

#[cfg(unix)]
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

    async fn try_next_event(&mut self, timeout: Duration) -> Option<Value> {
        let mut line = String::new();
        let n = tokio::time::timeout(timeout, self.reader.read_line(&mut line))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            return None;
        }
        serde_json::from_str(&line).ok()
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
#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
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
            "interact_timeout_ms": 50,
            "watchdog_max_consecutive": 1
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_canvas_2d_raf_and_keyboard_game_loop() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("game");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("game.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; padding: 0; width: 240px; height: 240px; background: #080810; overflow: hidden; }
  #game { position: fixed; left: 20px; top: 20px; width: 200px; height: 200px; display: block; }
</style>
</head>
<body>
  <canvas id="game" width="200" height="200"></canvas>
  <script>
    const ctx = document.getElementById('game').getContext('2d');
    let px = 20;
    let py = 20;
    let running = true;
    let dirty = true;

    function draw() {
      ctx.fillStyle = '#101018';
      ctx.fillRect(0, 0, 200, 200);
      ctx.fillStyle = '#ff3366';
      ctx.fillRect(px, py, 24, 24);
      dirty = false;
    }

    draw();

    window.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowRight') {
        px += 40;
        dirty = true;
      } else if (e.key === 'ArrowDown') {
        py += 40;
        dirty = true;
      } else if (e.key === 'Escape') {
        running = false;
      }
    });

    function loop() {
      if (dirty) draw();
      if (running) requestAnimationFrame(loop);
    }
    requestAnimationFrame(loop);
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("game.sock");
    let handle = start(sock.clone()).await.unwrap();
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "canvas-game",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 240,
            "height": 240,
            "sandbox": true
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let frame1 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(frame1["event"], "frame_ready");
    assert_eq!(frame1["seq"], 1);

    // Canvas is placed at (20, 20), player square starts at canvas (20..44, 20..44) => surface (40..64, 40..64).
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 240, 960, 0, 52, 52),
        0x00FF_3366
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 240, 960, 0, 92, 52),
        0x0010_1018
    );

    // Press ArrowRight -> player moves to canvas (60..84, 20..44) => surface (80..104, 40..64).
    client
        .send(&json!({
            "op": "key",
            "session": "canvas-game",
            "phase": "press",
            "key": "ArrowRight"
        }))
        .await;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut right_dirty = None;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let ev = client.next_event(rem).await;
        if ev["event"] == "frame_ready"
            && read_xrgb_pixel(&shm_path, 240, 240, 960, 0, 92, 52) == 0x00FF_3366
        {
            right_dirty = Some(ev["dirty"].clone());
            break;
        }
    }
    let dirty = right_dirty.expect("ArrowRight must update canvas player square via rAF");
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 240, 960, 0, 52, 52),
        0x0010_1018
    );
    let dw = dirty["w"].as_u64().unwrap();
    let dh = dirty["h"].as_u64().unwrap();
    assert!(
        dw > 0 && dh > 0 && dw < 240 && dh < 240,
        "canvas move must emit tight dirty rect, got {dirty}"
    );

    // Send ArrowDown as separate down + up phases -> surface (80..104, 80..104).
    client
        .send(&json!({
            "op": "key",
            "session": "canvas-game",
            "phase": "down",
            "key": "ArrowDown"
        }))
        .await;
    client
        .send(&json!({
            "op": "key",
            "session": "canvas-game",
            "phase": "up",
            "key": "ArrowDown"
        }))
        .await;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut moved_down = false;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let ev = client.next_event(rem).await;
        if ev["event"] == "frame_ready"
            && read_xrgb_pixel(&shm_path, 240, 240, 960, 0, 92, 92) == 0x00FF_3366
        {
            moved_down = true;
            break;
        }
    }
    assert!(moved_down, "ArrowDown must move player square downward");
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 240, 960, 0, 92, 52),
        0x0010_1018
    );

    // Pause the rAF loop via Escape and prove idle silence (0 spurious frames).
    client
        .send(&json!({
            "op": "key",
            "session": "canvas-game",
            "phase": "press",
            "key": "Escape"
        }))
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    client.expect_no_event(Duration::from_millis(200)).await;

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_mouse_click_and_wheel_scroll_container() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("desktop");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("desktop.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; padding: 0; width: 320px; height: 240px; background: #141414; overflow: hidden; }
  #btn { position: fixed; left: 20px; top: 10px; width: 120px; height: 40px; background: #cc2222; border: 0; }
  #scroller { position: fixed; left: 20px; top: 60px; width: 280px; height: 160px; overflow-y: auto; background: #000000; }
  .a { width: 280px; height: 160px; background: #ddaa11; }
  .b { width: 280px; height: 240px; background: #3366ff; }
  .c { width: 280px; height: 240px; background: #9933cc; }
</style>
</head>
<body>
  <button id="btn"></button>
  <div id="scroller">
    <div class="a"></div>
    <div class="b"></div>
    <div class="c"></div>
  </div>
  <script>
    const btn = document.getElementById('btn');
    btn.addEventListener('click', () => {
      btn.style.background = '#22cc44';
    });
    btn.addEventListener('mousedown', (e) => {
      if (e.button === 2) {
        btn.style.background = '#2244ee';
      }
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("desktop.sock");
    let handle = start(sock.clone()).await.unwrap();
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "desktop-sess",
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
    let _frame1 = client.next_event(Duration::from_secs(10)).await;

    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 60, 30),
        0x00CC_2222
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 100, 120),
        0x00DD_AA11
    );

    // Mouse left-click on #btn -> turns #22cc44.
    client
        .send(&json!({"op": "mouse", "session": "desktop-sess", "phase": "move", "x": 60, "y": 30}))
        .await;
    client
        .send(&json!({
            "op": "mouse",
            "session": "desktop-sess",
            "phase": "down",
            "x": 60,
            "y": 30,
            "button": "left",
            "click_count": 1
        }))
        .await;
    client
        .send(&json!({
            "op": "mouse",
            "session": "desktop-sess",
            "phase": "up",
            "x": 60,
            "y": 30,
            "button": "left",
            "click_count": 1
        }))
        .await;
    let (_f2, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 60, 30),
        0x0022_CC44
    );

    // Mouse right-click on #btn -> mousedown button==2 turns #2244ee.
    client
        .send(&json!({
            "op": "mouse",
            "session": "desktop-sess",
            "phase": "down",
            "x": 60,
            "y": 30,
            "button": "right"
        }))
        .await;
    client
        .send(&json!({
            "op": "mouse",
            "session": "desktop-sess",
            "phase": "up",
            "x": 60,
            "y": 30,
            "button": "right"
        }))
        .await;
    let (_f3, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 60, 30),
        0x0022_44EE
    );

    // Wheel scroll inside #scroller -> scrolls down to second block (#3366ff).
    client
        .send(&json!({
            "op": "wheel",
            "session": "desktop-sess",
            "x": 100,
            "y": 120,
            "dx": 0,
            "dy": 200,
            "modifiers": 0
        }))
        .await;
    let (_f4, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 240, 1280, 0, 100, 120),
        0x0033_66FF
    );

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[test]
fn input_map_derives_codes_vks_and_mouse_button_masks() {
    use diting::diting_js::{NativeKeyKind, NativeMouseKind};

    assert_eq!(parse_key_phase(""), Some(KeyPhase::Press));
    assert_eq!(parse_key_phase("press"), Some(KeyPhase::Press));
    assert_eq!(parse_key_phase("down"), Some(KeyPhase::Down));
    assert_eq!(parse_key_phase("up"), Some(KeyPhase::Up));
    assert_eq!(parse_key_phase("bogus"), None);

    let up = build_key_event(NativeKeyKind::KeyDown, "ArrowUp", None, None, 0, false);
    assert_eq!(up.code, "ArrowUp");
    assert_eq!(up.vk, 38);
    assert_eq!(up.text, "");
    assert!(!up.repeat);

    let repeat_w = build_key_event(NativeKeyKind::KeyDown, "KeyW", Some("KeyW"), None, 0, true);
    assert!(repeat_w.repeat);
    let repeat_up = build_key_event(NativeKeyKind::KeyUp, "KeyW", Some("KeyW"), None, 0, true);
    assert!(!repeat_up.repeat, "keyup.repeat must always be false");

    // Wire modifiers: 1=Shift, 2=Ctrl, 4=Alt, 8=Meta -> V8: 8=Shift, 2=Ctrl, 1=Alt, 4=Meta.
    assert_eq!(map_ui_modifiers_to_v8(1), 8);
    assert_eq!(map_ui_modifiers_to_v8(2), 2);
    assert_eq!(map_ui_modifiers_to_v8(4), 1);
    assert_eq!(map_ui_modifiers_to_v8(8), 4);
    assert_eq!(map_ui_modifiers_to_v8(1 | 2 | 4 | 8), 1 | 2 | 4 | 8);

    let shift_a = build_key_event(NativeKeyKind::KeyDown, "A", None, None, 1, false);
    assert_eq!(shift_a.modifiers, 8);
    assert_eq!(shift_a.text, "A", "Shift alone must keep printable text");

    let enter = build_key_event(NativeKeyKind::KeyDown, "Enter", None, None, 0, false);
    assert_eq!(enter.code, "Enter");
    assert_eq!(enter.vk, 13);
    assert_eq!(enter.text, "\r");

    let space = build_key_event(NativeKeyKind::KeyDown, "Space", None, None, 0, false);
    assert_eq!(space.key, " ");
    assert_eq!(space.code, "Space");
    assert_eq!(space.vk, 32);
    assert_eq!(space.text, " ");

    let letter = build_key_event(NativeKeyKind::KeyDown, "a", None, None, 0, false);
    assert_eq!(letter.code, "KeyA");
    assert_eq!(letter.vk, 65);
    assert_eq!(letter.text, "a");

    let ctrl_a = build_key_event(NativeKeyKind::KeyDown, "a", None, None, 2, false);
    assert_eq!(ctrl_a.code, "KeyA");
    assert_eq!(ctrl_a.vk, 65);
    assert_eq!(ctrl_a.modifiers, 2);
    assert_eq!(ctrl_a.text, "");

    let digit = build_key_event(NativeKeyKind::KeyDown, "7", None, None, 0, false);
    assert_eq!(digit.code, "Digit7");
    assert_eq!(digit.vk, 55);
    assert_eq!(digit.text, "7");

    let mut held = 0u64;
    // Hover move before mouse down must keep buttons=0 even if wire sends button:"left".
    let hover =
        build_mouse_event("move", 5.0, 6.0, Some("left"), None, None, 0, &mut held).expect("hover");
    assert_eq!(hover.kind, NativeMouseKind::Move);
    assert_eq!(hover.buttons, 0);
    assert_eq!(held, 0);

    let down = build_mouse_event("down", 10.0, 20.0, Some("left"), None, None, 0, &mut held)
        .expect("down");
    assert_eq!(down.kind, NativeMouseKind::Down);
    assert_eq!(down.button_code, 0);
    assert_eq!(down.buttons, 1);
    assert_eq!(held, 1);

    let mv = build_mouse_event("move", 30.0, 40.0, None, None, None, 0, &mut held).expect("move");
    assert_eq!(mv.kind, NativeMouseKind::Move);
    assert_eq!(mv.buttons, 1);

    let up_ev =
        build_mouse_event("up", 30.0, 40.0, Some("left"), None, None, 0, &mut held).expect("up");
    assert_eq!(up_ev.kind, NativeMouseKind::Up);
    assert_eq!(up_ev.buttons, 0);
    assert_eq!(held, 0);
}

#[test]
fn channel_frame_sink_emits_tight_rgba_patches_and_scroll_shifts() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let mut sink = ChannelFrameSink::new(4, 4, tx).unwrap();

    let mut rgba = vec![0u8; 4 * 4 * 4];
    for y in 0..4 {
        for x in 0..4 {
            let off = (y * 4 + x) * 4;
            rgba[off] = (y as u8) * 40;
            rgba[off + 1] = 0x10;
            rgba[off + 2] = 0x20;
            rgba[off + 3] = 0xff;
        }
    }
    let fw = sink.write_full_rgba_force(&rgba).unwrap();
    assert_eq!(
        fw.dirty,
        DirtyRect {
            x: 0,
            y: 0,
            w: 4,
            h: 4
        }
    );
    let p1 = rx.try_recv().unwrap();
    assert_eq!(p1.dirty, fw.dirty);
    assert_eq!(p1.rgba.len(), 4 * 4 * 4);

    // Unchanged full write produces None and no patch.
    assert!(sink.write_full_rgba(&rgba).unwrap().is_none());
    assert!(rx.try_recv().is_err());

    // Single pixel patch emits tight 1x1 patch.
    let sub = sink
        .write_subrect_rgba(2, 1, 1, 1, &[0xaa, 0xbb, 0xcc, 0xff])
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
    let p2 = rx.try_recv().unwrap();
    assert_eq!(p2.dirty, sub.dirty);
    assert_eq!(p2.rgba, vec![0xaa, 0xbb, 0xcc, 0xff]);

    // Scroll up 1 row + paint bottom strip -> sends full pixel-exact RGBA patch.
    let strip = [0xde, 0xad, 0xbe, 0xff].repeat(4);
    let scrolled = sink
        .apply_scroll_shift_and_strips(0, -1, &[(0, 3, 4, 1, &strip)])
        .unwrap()
        .expect("scroll patch");
    assert_eq!(
        scrolled.dirty,
        DirtyRect {
            x: 0,
            y: 0,
            w: 4,
            h: 4
        }
    );
    let p3 = rx.try_recv().unwrap();
    // Old (2, 1) moved to (2, 0), and (0, 3) is strip color.
    assert_eq!(&p3.rgba[8..12], &[0xaa, 0xbb, 0xcc, 0xff]);
    let row3 = 3 * 16;
    assert_eq!(&p3.rgba[row3..row3 + 4], &[0xde, 0xad, 0xbe, 0xff]);
}

#[tokio::test]
async fn ui_preview_post_session_and_ws_binary_dirty_rect_frames_and_key_input() {
    use futures_util::{SinkExt as _, StreamExt as _};
    use http_body_util::BodyExt as _;
    use tokio_tungstenite::tungstenite::Message as WsMsg;
    use tower::ServiceExt as _;

    // 1. Validate HTTP routes (`GET /ui`, `GET /ui/meta`, `POST /ui/session` error checks).
    let router = preview_routes();

    let resp = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/ui")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);

    let meta_resp = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/ui/meta")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(meta_resp.status(), axum::http::StatusCode::OK);
    let meta_bytes = meta_resp.into_body().collect().await.unwrap().to_bytes();
    let meta_json: Value = serde_json::from_slice(&meta_bytes).unwrap();
    assert_eq!(meta_json["mode"], "server");
    assert_eq!(meta_json["screenshot"], true);

    let empty_resp = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/ui/session")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"html":"   "}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_resp.status(), axum::http::StatusCode::BAD_REQUEST);

    let missing_ws = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/ui/ws/does-not-exist")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_ws.status(), axum::http::StatusCode::NOT_FOUND);

    // 2. Boot an ephemeral loopback server serving `preview_routes()` for full HTTP + WS test.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, preview_routes()).await;
    });

    let html = r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; padding: 0; width: 240px; height: 180px; background: #122334; overflow: hidden; }
  #box { position: fixed; left: 40px; top: 40px; width: 80px; height: 60px; background: #cc2211; border: 0; }
</style>
</head>
<body>
  <button id="box"></button>
  <script>
    const box = document.getElementById('box');
    window.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowRight') {
        box.style.background = '#22cc66';
      }
    });
    box.addEventListener('click', () => {
      box.style.background = '#3366ff';
    });
  </script>
</body>
</html>"##;

    let create_req = json!({
        "html": html,
        "width": 240,
        "height": 180,
        "title": "preview-smoke"
    });
    let create_resp = preview_routes()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/ui/session")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(create_req.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), axum::http::StatusCode::OK);
    let create_bytes = create_resp.into_body().collect().await.unwrap().to_bytes();
    let created: Value = serde_json::from_slice(&create_bytes).unwrap();
    let session_id = created["session_id"].as_str().unwrap();
    let ws_path = created["ws"].as_str().unwrap();
    assert_eq!(created["url"], format!("/ui?session={session_id}"));
    assert_eq!(ws_path, format!("/ui/ws/{session_id}"));
    assert_eq!(created["width"], 240);
    assert_eq!(created["height"], 180);

    let ws_url = format!("ws://{addr}{ws_path}");
    let (mut ws, _resp) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect to /ui/ws/:id");

    // Helper to decode PNG bytes via `diting_png` into (w, h, rgba).
    let decode_png = |png: &[u8]| -> (u32, u32, Vec<u8>) {
        let decoder = diting_png::Decoder::new(std::io::Cursor::new(png));
        let mut reader = decoder.read_info().expect("valid PNG header");
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).expect("decode PNG frame");
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    };

    // First message: `opened` JSON event.
    let first_msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .expect("timed out waiting for opened")
        .expect("stream open")
        .expect("ws ok");
    let WsMsg::Text(opened_txt) = first_msg else {
        panic!("expected text opened event, got {first_msg:?}");
    };
    let opened: Value = serde_json::from_str(&opened_txt).unwrap();
    assert_eq!(opened["event"], "opened");
    assert_eq!(opened["session"], session_id);
    assert_eq!(opened["width"], 240);
    assert_eq!(opened["height"], 180);
    assert_eq!(opened["format"], "png");

    // Second message: initial full binary PNG frame with 24-byte LE header.
    let frame1_msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .expect("timed out waiting for initial binary PNG frame")
        .expect("stream open")
        .expect("ws ok");
    let WsMsg::Binary(bin1) = frame1_msg else {
        panic!("expected binary frame 1, got {frame1_msg:?}");
    };
    assert!(bin1.len() > 24);
    let seq1 = u32::from_le_bytes(bin1[0..4].try_into().unwrap());
    let x1 = u32::from_le_bytes(bin1[4..8].try_into().unwrap());
    let y1 = u32::from_le_bytes(bin1[8..12].try_into().unwrap());
    let w1 = u32::from_le_bytes(bin1[12..16].try_into().unwrap());
    let h1 = u32::from_le_bytes(bin1[16..20].try_into().unwrap());
    assert_eq!((seq1, x1, y1, w1, h1), (1, 0, 0, 240, 180));
    let (pw1, ph1, rgba1) = decode_png(&bin1[24..]);
    assert_eq!((pw1, ph1), (240, 180));
    let bg_off = (10 * 240 + 10) * 4;
    assert_eq!(&rgba1[bg_off..bg_off + 3], &[0x12, 0x23, 0x34]);
    let box_off = (60 * 240 + 60) * 4;
    assert_eq!(&rgba1[box_off..box_off + 3], &[0xcc, 0x22, 0x11]);

    // Send `op: "key"` omitting `"session"` -> turns #box #22cc66 with a tight dirty-rect PNG!
    ws.send(WsMsg::Text(
        json!({"op": "key", "phase": "press", "key": "ArrowRight"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    let frame2_msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("timed out waiting for key-triggered binary PNG frame")
        .expect("stream open")
        .expect("ws ok");
    let WsMsg::Binary(bin2) = frame2_msg else {
        panic!("expected binary frame 2, got {frame2_msg:?}");
    };
    let seq2 = u32::from_le_bytes(bin2[0..4].try_into().unwrap());
    let w2 = u32::from_le_bytes(bin2[12..16].try_into().unwrap());
    let h2 = u32::from_le_bytes(bin2[16..20].try_into().unwrap());
    assert_eq!(seq2, 2);
    assert!(
        w2 > 0 && h2 > 0 && w2 < 240 && h2 < 180,
        "key update must emit tight dirty-rect binary frame, got {w2}x{h2}"
    );
    let (pw2, ph2, rgba2) = decode_png(&bin2[24..]);
    assert_eq!((pw2, ph2), (w2, h2));
    let center2 = (((ph2 / 2) * pw2 + (pw2 / 2)) as usize) * 4;
    assert_eq!(&rgba2[center2..center2 + 3], &[0x22, 0xcc, 0x66]);

    // Send `op: "mouse"` click on #box -> turns #3366ff.
    ws.send(WsMsg::Text(
        json!({"op": "mouse", "phase": "down", "x": 60, "y": 60, "button": "left"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    ws.send(WsMsg::Text(
        json!({"op": "mouse", "phase": "up", "x": 60, "y": 60, "button": "left"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    let frame3_msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("timed out waiting for mouse-triggered binary PNG frame")
        .expect("stream open")
        .expect("ws ok");
    let WsMsg::Binary(bin3) = frame3_msg else {
        panic!("expected binary frame 3, got {frame3_msg:?}");
    };
    let seq3 = u32::from_le_bytes(bin3[0..4].try_into().unwrap());
    assert_eq!(seq3, 3);
    let (pw3, ph3, rgba3) = decode_png(&bin3[24..]);
    let center3 = (((ph3 / 2) * pw3 + (pw3 / 2)) as usize) * 4;
    assert_eq!(&rgba3[center3..center3 + 3], &[0x33, 0x66, 0xff]);

    let _ = ws.close(None).await;
    server_task.abort();
}

#[test]
fn preview_cli_parse_args_handles_flags_and_rejects_bad_input() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();

    assert_eq!(
        parse_preview_cli_args(&a(&["--help"])).unwrap(),
        PreviewParseOutcome::Help
    );
    assert_eq!(
        parse_preview_cli_args(&a(&["index.html", "-h"])).unwrap(),
        PreviewParseOutcome::Help
    );

    let PreviewParseOutcome::Run(defaults) =
        parse_preview_cli_args(&a(&["app/index.html"])).unwrap()
    else {
        panic!("expected Run");
    };
    assert_eq!(defaults.entry, PathBuf::from("app/index.html"));
    assert_eq!(defaults.width, 900);
    assert_eq!(defaults.height, 700);
    assert_eq!(defaults.port, 0);
    assert!(!defaults.open);
    assert!(defaults.sandbox);
    assert_eq!(defaults.app_root, None);
    assert_eq!(defaults.theme, None);
    assert_eq!(defaults.font_dir, None);
    assert_eq!(defaults.load_timeout_ms, 500);
    assert_eq!(defaults.interact_timeout_ms, 50);
    assert_eq!(defaults.heap_cap_mb, 48);

    let PreviewParseOutcome::Run(full) = parse_preview_cli_args(&a(&[
        "game.html",
        "--width",
        "1280",
        "--height=720",
        "--port",
        "8091",
        "--open",
        "--no-sandbox",
        "--app-root=/tmp/app",
        "--theme",
        r##"{"mode":"dark","bg":"#111"}"##,
        "--font-dir",
        "/usr/share/fonts",
        "--load-timeout-ms=1200",
        "--interact-timeout-ms",
        "80",
        "--heap-cap-mb=96",
    ]))
    .unwrap() else {
        panic!("expected Run");
    };
    assert_eq!(full.entry, PathBuf::from("game.html"));
    assert_eq!(full.width, 1280);
    assert_eq!(full.height, 720);
    assert_eq!(full.port, 8091);
    assert!(full.open);
    assert!(!full.sandbox);
    assert_eq!(full.app_root, Some(PathBuf::from("/tmp/app")));
    assert_eq!(full.font_dir.as_deref(), Some("/usr/share/fonts"));
    assert_eq!(full.load_timeout_ms, 1200);
    assert_eq!(full.interact_timeout_ms, 80);
    assert_eq!(full.heap_cap_mb, 96);
    assert_eq!(
        full.theme
            .as_ref()
            .unwrap()
            .get("mode")
            .and_then(Value::as_str),
        Some("dark")
    );

    // Rejections.
    assert!(parse_preview_cli_args(&a(&[])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "b.html"])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "--unknown"])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "--width", "0"])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "--width", "99999"])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "--port", "99999"])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "--theme", "[1,2]"])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "--open=true"])).is_err());
    assert!(parse_preview_cli_args(&a(&["a.html", "--heap-cap-mb", "1"])).is_err());
}

#[cfg(unix)]
#[test]
fn shm_surface_write_subrects_publishes_exact_disjoint_dirty_rects() {
    use super::shm::{DirtyRect, FrameSink, ShmSurface};

    let mut surf = ShmSurface::create("multi-rect", 32, 64, true).unwrap();
    let base = vec![0x10u8; 32 * 64 * 4];
    let fw0 = surf.write_full_rgba_force(&base).unwrap();
    assert_eq!(fw0.dirty_rects.len(), 1);

    // Patch two distant 4x4 regions (top y=2..6 and bottom y=54..58).
    let top_rgba = [0xff, 0x00, 0x00, 0xff].repeat(4 * 4);
    let bot_rgba = [0x00, 0x00, 0xff, 0xff].repeat(4 * 4);
    let fw1 = surf
        .write_subrects_rgba(&[(2, 2, 4, 4, &top_rgba), (20, 54, 4, 4, &bot_rgba)])
        .unwrap()
        .expect("multi-rect write");
    assert_eq!(
        fw1.dirty_rects,
        vec![
            DirtyRect {
                x: 2,
                y: 2,
                w: 4,
                h: 4
            },
            DirtyRect {
                x: 20,
                y: 54,
                w: 4,
                h: 4
            },
        ]
    );
    // Backward-compatible union rect still spans both patches.
    assert_eq!(
        fw1.dirty,
        DirtyRect {
            x: 2,
            y: 2,
            w: 22,
            h: 56
        }
    );

    // Verify the active SHM slot contains exact XRGB8888 pixels at both patches
    // and untouched background in between.
    let bytes = std::fs::read(surf.path()).unwrap();
    let slot = usize::from(fw1.slot.expect("double-buffered slot"));
    let slot_bytes = (32 * 64 * 4) as usize;
    let slot_slice = &bytes[slot * slot_bytes..(slot + 1) * slot_bytes];
    let px_at = |x: usize, y: usize| -> u32 {
        let off = (y * 32 + x) * 4;
        u32::from_le_bytes([
            slot_slice[off],
            slot_slice[off + 1],
            slot_slice[off + 2],
            slot_slice[off + 3],
        ])
    };
    assert_eq!(px_at(3, 3), 0x00ff_0000);
    assert_eq!(px_at(21, 55), 0x0000_00ff);
    assert_eq!(px_at(10, 30), 0x0010_1010);
}

#[cfg(unix)]
#[tokio::test]
async fn uds_frame_ready_emits_disjoint_dirty_rects_for_top_hud_and_bottom_sprite() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("racing-app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head><style>
  * { margin: 0; padding: 0; box-sizing: border-box; }
  body { width: 320px; height: 600px; background: #0b1020; position: relative; }
  #score { position: absolute; left: 180px; top: 16px; width: 100px; height: 32px; background: #1e293b; color: #fff; font-size: 20px; }
  #car { position: absolute; left: 160px; top: 460px; width: 48px; height: 80px; background: #38bdf8; }
  #btn { position: absolute; left: 20px; top: 550px; width: 100px; height: 40px; background: #22c55e; }
</style></head>
<body>
  <div id="score">000</div>
  <div id="car"></div>
  <button id="btn">Go</button>
  <script>
    document.getElementById("btn").addEventListener("click", () => {
      document.getElementById("score").textContent = "120";
      document.getElementById("car").style.left = "190px";
      document.getElementById("car").style.top = "440px";
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("ui-multi.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;
    client
        .send(&json!({
            "op": "open",
            "session": "multi",
            "entry": entry.to_string_lossy(),
            "width": 320,
            "height": 600,
            "sandbox": true,
            "app_root": app_dir.to_string_lossy()
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let frame1 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(frame1["event"], "frame_ready");
    assert_eq!(frame1["seq"], 1);

    // Tap #btn to update both top #score and bottom #car in the same frame.
    client
        .send(&json!({"op":"touch","session":"multi","phase":"down","x":60,"y":570,"ts_ms":100}))
        .await;
    client
        .send(&json!({"op":"touch","session":"multi","phase":"up","x":60,"y":570,"ts_ms":120}))
        .await;

    let (frame2, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame2["seq"], 2);
    let rects = frame2["dirty_rects"]
        .as_array()
        .expect("frame_ready must include dirty_rects");
    assert!(
        rects.len() >= 2,
        "expected >=2 disjoint dirty_rects for top HUD + bottom car, got {frame2}"
    );
    let rects_area: u64 = rects
        .iter()
        .map(|r| r["w"].as_u64().unwrap() * r["h"].as_u64().unwrap())
        .sum();
    let union_area =
        frame2["dirty"]["w"].as_u64().unwrap() * frame2["dirty"]["h"].as_u64().unwrap();
    assert!(
        rects_area * 2 < union_area,
        "disjoint dirty_rects area ({rects_area}) should be less than half of union area ({union_area}): {frame2}"
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 320, 600, 320 * 4, 0, 210, 480),
        0x0038_BDF8
    );

    client
        .send(&json!({"op": "close", "session": "multi"}))
        .await;
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    drop(client);
    handle.shutdown().await;
}

#[test]
fn media_loader_lru_cache_evicts_lru_and_enforces_sandbox_and_resize() {
    use super::media_loader::{
        MAX_MEDIA_FILE_BYTES, MediaCacheKey, MediaFit, MediaLruCache, canonicalize_media_roots,
        parse_local_media_url, resize_and_crop_rgba, resolve_sandboxed_media_path,
    };
    use diting::diting_layout::DecodedImage;

    // 1. Bounded LRU cache: 3 entries fit in 120 bytes (40 bytes each), touching k1 promotes it
    //    so inserting k4 evicts k2 (true LRU, not FIFO).
    let mut cache = MediaLruCache::new(120);
    assert!(cache.is_empty());
    let mk_key = |tag: u8| MediaCacheKey::DataUrl { sha256: [tag; 32] };
    let mk_img = |v: u8| DecodedImage::new(5, 2, vec![v; 40]);

    assert!(cache.get(&mk_key(1)).is_none());
    assert_eq!(cache.misses(), 1);
    cache.insert(mk_key(1), mk_img(10));
    cache.insert(mk_key(2), mk_img(20));
    cache.insert(mk_key(3), mk_img(30));
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.total_bytes(), 120);
    assert!(!cache.is_empty());

    // Promote k1 -> k2 is now least recently used.
    let hit = cache.get(&mk_key(1)).expect("k1 cache hit");
    assert_eq!(hit.rgba[0], 10);
    assert_eq!(cache.hits(), 1);

    cache.insert(mk_key(4), mk_img(40));
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.total_bytes(), 120);
    assert!(
        cache.get(&mk_key(2)).is_none(),
        "k2 should have been evicted"
    );
    assert!(cache.get(&mk_key(1)).is_some(), "promoted k1 must remain");
    assert!(cache.get(&mk_key(3)).is_some());
    assert!(cache.get(&mk_key(4)).is_some());

    // 2. Resize & center-crop (`cover`, `contain`, `scale-down`).
    let mut wide_rgba = vec![0u8; 200 * 100 * 4];
    for y in 0..100usize {
        for x in 0..200usize {
            let off = (y * 200 + x) * 4;
            if (50..150).contains(&x) {
                wide_rgba[off] = 240;
                wide_rgba[off + 1] = 20;
                wide_rgba[off + 2] = 30;
                wide_rgba[off + 3] = 255;
            } else {
                wide_rgba[off] = 10;
                wide_rgba[off + 1] = 30;
                wide_rgba[off + 2] = 220;
                wide_rgba[off + 3] = 255;
            }
        }
    }
    let src_img = DecodedImage::new(200, 100, wide_rgba);
    let cover_sq = resize_and_crop_rgba(src_img.clone(), Some(60), None, MediaFit::Cover);
    assert_eq!((cover_sq.width, cover_sq.height), (60, 60));
    let corner_off = (5 * 60 + 5) * 4;
    assert!(
        cover_sq.rgba[corner_off] > 200 && cover_sq.rgba[corner_off + 2] < 60,
        "cover square crop should sample central red band, got {:?}",
        &cover_sq.rgba[corner_off..corner_off + 4]
    );

    let contain_img =
        resize_and_crop_rgba(src_img.clone(), Some(100), Some(100), MediaFit::Contain);
    assert_eq!((contain_img.width, contain_img.height), (100, 50));

    let scale_down_img = resize_and_crop_rgba(src_img, Some(400), Some(400), MediaFit::ScaleDown);
    assert_eq!((scale_down_img.width, scale_down_img.height), (200, 100));

    // 3. Path sandbox checks: allow inside media_roots, reject traversal, sibling prefix,
    //    directories, oversized files (>32 MiB), remote hosts, and symlink escapes.
    let tmp = tempfile::tempdir().unwrap();
    let media_dir = tmp.path().join("media");
    let sibling_dir = tmp.path().join("media_evil");
    std::fs::create_dir_all(&media_dir).unwrap();
    std::fs::create_dir_all(&sibling_dir).unwrap();

    let ok_file = media_dir.join("ok.png");
    let evil_file = sibling_dir.join("secret.png");
    let huge_file = media_dir.join("huge.bin");
    std::fs::write(&ok_file, b"png-stub").unwrap();
    std::fs::write(&evil_file, b"secret").unwrap();
    {
        let f = std::fs::File::create(&huge_file).unwrap();
        f.set_len(MAX_MEDIA_FILE_BYTES + 1).unwrap();
    }
    let roots = canonicalize_media_roots(&[media_dir.to_string_lossy().into_owned()], None);
    assert_eq!(roots.len(), 1);

    let ok_url = format!("baize-media://{}?w=120&fit=cover", ok_file.display());
    let ok_spec = parse_local_media_url(&ok_url).expect("valid baize-media URL");
    assert_eq!(ok_spec.width, Some(120));
    assert_eq!(ok_spec.height, None);
    assert_eq!(ok_spec.fit, MediaFit::Cover);
    assert!(resolve_sandboxed_media_path(&ok_spec, &roots).is_ok());

    let alias_url = format!("diting-media://{}?w=80&h=60&fit=contain", ok_file.display());
    let alias_spec = parse_local_media_url(&alias_url).expect("valid diting-media alias");
    assert_eq!(alias_spec.width, Some(80));
    assert_eq!(alias_spec.height, Some(60));
    assert_eq!(alias_spec.fit, MediaFit::Contain);
    assert!(resolve_sandboxed_media_path(&alias_spec, &roots).is_ok());

    // Traversal (`..` and percent-encoded `%2e%2e`) and remote host rejected at parse.
    assert!(
        parse_local_media_url(&format!(
            "baize-media://{}/../media_evil/secret.png",
            media_dir.display()
        ))
        .is_none()
    );
    assert!(
        parse_local_media_url(&format!(
            "baize-media://{}/%2e%2e/media_evil/secret.png",
            media_dir.display()
        ))
        .is_none()
    );
    assert!(parse_local_media_url("baize-media://evil.example/etc/passwd").is_none());

    // Sibling prefix dir, directory target, and >32 MiB file rejected by sandbox resolver.
    let evil_spec =
        parse_local_media_url(&format!("baize-media://{}", evil_file.display())).unwrap();
    assert!(resolve_sandboxed_media_path(&evil_spec, &roots).is_err());

    let dir_spec =
        parse_local_media_url(&format!("baize-media://{}", media_dir.display())).unwrap();
    assert!(resolve_sandboxed_media_path(&dir_spec, &roots).is_err());

    let huge_spec =
        parse_local_media_url(&format!("baize-media://{}", huge_file.display())).unwrap();
    assert!(resolve_sandboxed_media_path(&huge_spec, &roots).is_err());

    #[cfg(unix)]
    {
        let sym_escape = media_dir.join("escape.png");
        std::os::unix::fs::symlink(&evil_file, &sym_escape).unwrap();
        let sym_spec =
            parse_local_media_url(&format!("baize-media://{}", sym_escape.display())).unwrap();
        assert!(
            resolve_sandboxed_media_path(&sym_spec, &roots).is_err(),
            "symlink escaping media_roots must be rejected"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_media_roots_renders_baize_media_and_blocks_escapes() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    let media_dir = tmp.path().join("photos");
    let outside_dir = tmp.path().join("outside");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::create_dir_all(&media_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    // Real 240x180 JPEG photo: deep blue border (#102030) and bright red center (#ee3344).
    let mut rgb = vec![0u8; 240 * 180 * 3];
    for y in 0..180usize {
        for x in 0..240usize {
            let off = (y * 240 + x) * 3;
            if (30..210).contains(&x) && (15..165).contains(&y) {
                rgb[off] = 0xee;
                rgb[off + 1] = 0x33;
                rgb[off + 2] = 0x44;
            } else {
                rgb[off] = 0x10;
                rgb[off + 1] = 0x20;
                rgb[off + 2] = 0x30;
            }
        }
    }
    let mut jpeg_bytes = Vec::new();
    diting::diting_layout::image::encode_jpeg_rgb(&mut jpeg_bytes, &rgb, 240, 180, 92)
        .expect("encode test JPEG");
    let photo_path = media_dir.join("cam_1.jpg");
    std::fs::write(&photo_path, &jpeg_bytes).unwrap();

    // Secret bright green PNG outside media_roots + symlink inside media_roots pointing to it.
    let secret_rgba = [0x00, 0xff, 0x00, 0xff].repeat(64 * 64);
    let secret_png =
        diting::diting_layout::image::encode_png_rgba(64, 64, &secret_rgba).expect("encode PNG");
    let secret_path = outside_dir.join("secret.png");
    std::fs::write(&secret_path, &secret_png).unwrap();
    let symlink_path = media_dir.join("symlink_secret.png");
    std::os::unix::fs::symlink(&secret_path, &symlink_path).unwrap();

    let entry = app_dir.join("index.html");
    let html = format!(
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body {{ margin: 0; padding: 0; width: 320px; height: 260px; background: #080808; overflow: hidden; }}
  img {{ position: fixed; display: block; }}
  #ok {{ left: 10px; top: 10px; width: 120px; height: 120px; }}
  #alias {{ left: 150px; top: 10px; width: 80px; height: 80px; }}
  #sym {{ left: 10px; top: 150px; width: 80px; height: 80px; background: #141414; }}
  #trav {{ left: 110px; top: 150px; width: 80px; height: 80px; background: #141414; }}
</style>
</head>
<body>
  <img id="ok" src="baize-media://{}?w=120&fit=cover">
  <img id="alias" src="diting-media://{}?w=80&h=80&fit=contain">
  <img id="sym" src="baize-media://{}">
  <img id="trav" src="baize-media://{}/../outside/secret.png">
</body>
</html>"##,
        photo_path.display(),
        photo_path.display(),
        symlink_path.display(),
        media_dir.display(),
    );
    std::fs::write(&entry, html).unwrap();

    let sock = tmp.path().join("media-roots.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;
    client
        .send(&json!({
            "op": "open",
            "session": "media-roots-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "media_roots": [media_dir.to_string_lossy()],
            "width": 320,
            "height": 260,
            "sandbox": true
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());

    let is_reddish = |px: u32| {
        let r = (px >> 16) & 0xff;
        let g = (px >> 8) & 0xff;
        let b = px & 0xff;
        r > 180 && g < 95 && b < 110
    };

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut rendered_valid = false;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let ev = client.next_event(rem).await;
        assert_ne!(
            ev["event"], "error",
            "unexpected fatal error during media load: {ev}"
        );
        assert_ne!(
            ev["event"], "js_warning",
            "unexpected js_warning during media load: {ev}"
        );
        if ev["event"] == "frame_ready" {
            let ok_px = read_xrgb_pixel(&shm_path, 320, 260, 320 * 4, 0, 70, 70);
            let alias_px = read_xrgb_pixel(&shm_path, 320, 260, 320 * 4, 0, 190, 50);
            if is_reddish(ok_px) && is_reddish(alias_px) {
                rendered_valid = true;
                break;
            }
        }
    }
    assert!(
        rendered_valid,
        "valid baize-media:// and diting-media:// images must decode and emit frame_ready with photo pixels"
    );

    // Symlink escape and `..` traversal must never render the secret bright-green PNG.
    let sym_px = read_xrgb_pixel(&shm_path, 320, 260, 320 * 4, 0, 50, 190);
    let trav_px = read_xrgb_pixel(&shm_path, 320, 260, 320 * 4, 0, 150, 190);
    assert_ne!(
        sym_px, 0x0000_ff00,
        "symlink escaping media_roots must never render"
    );
    assert_ne!(
        trav_px, 0x0000_ff00,
        "path traversal escaping media_roots must never render"
    );

    client
        .send(&json!({"op": "close", "session": "media-roots-sess"}))
        .await;
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    drop(client);
    handle.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_ten_large_data_urls_in_touch_handler_zero_watchdog_and_lru_hits() {
    use base64::Engine as _;

    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("gallery");
    std::fs::create_dir_all(&app_dir).unwrap();

    // 10 distinct large 128x128 noisy PNG data URLs (~50-65 KB encoded each).
    let palette: [(u8, u8, u8); 10] = [
        (220, 40, 40),
        (40, 200, 60),
        (40, 90, 220),
        (220, 190, 40),
        (190, 50, 210),
        (40, 200, 200),
        (220, 120, 40),
        (140, 200, 50),
        (110, 70, 210),
        (210, 80, 140),
    ];
    let mut data_urls: Vec<String> = Vec::with_capacity(10);
    for (idx, &(br, bg, bb)) in palette.iter().enumerate() {
        let mut rgba = vec![0u8; 128 * 128 * 4];
        for y in 0..128usize {
            for x in 0..128usize {
                let hash = ((x as u32)
                    .wrapping_mul(1_103_515_245)
                    .wrapping_add((y as u32).wrapping_mul(12_345))
                    .wrapping_add((idx as u32).wrapping_mul(2_654_435_761))
                    >> 16)
                    % 13;
                let delta = hash as i32 - 6;
                let off = (y * 128 + x) * 4;
                rgba[off] = (i32::from(br) + delta).clamp(0, 255) as u8;
                rgba[off + 1] = (i32::from(bg) + delta).clamp(0, 255) as u8;
                rgba[off + 2] = (i32::from(bb) + delta).clamp(0, 255) as u8;
                rgba[off + 3] = 255;
            }
        }
        let png = diting::diting_layout::image::encode_png_rgba(128, 128, &rgba)
            .expect("encode large PNG");
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        data_urls.push(format!("data:image/png;base64,{b64}"));
    }

    let urls_json = serde_json::to_string(&data_urls).unwrap();
    let mut img_tags = String::new();
    for i in 0..10usize {
        let col = i % 5;
        let row = i / 5;
        let left = 10 + col * 60;
        let top = 60 + row * 60;
        img_tags.push_str(&format!(
            r#"<img id="im{i}" style="position:fixed;left:{left}px;top:{top}px;width:50px;height:50px;">"#
        ));
    }
    let entry = app_dir.join("index.html");
    let html = format!(
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body {{ margin: 0; padding: 0; width: 320px; height: 220px; background: #101010; overflow: hidden; }}
  #load {{ position: fixed; left: 10px; top: 10px; width: 120px; height: 36px; background: #2255aa; border: 0; }}
  #clear {{ position: fixed; left: 150px; top: 10px; width: 120px; height: 36px; background: #aa5522; border: 0; }}
</style>
</head>
<body>
  <button id="load"></button>
  <button id="clear"></button>
  {img_tags}
  <script>
    const URLS = {urls_json};
    document.getElementById('load').addEventListener('click', () => {{
      for (let i = 0; i < URLS.length; i++) {{
        document.getElementById('im' + i).src = URLS[i];
      }}
    }});
    document.getElementById('clear').addEventListener('click', () => {{
      for (let i = 0; i < URLS.length; i++) {{
        document.getElementById('im' + i).removeAttribute('src');
      }}
    }});
  </script>
</body>
</html>"##
    );
    std::fs::write(&entry, html).unwrap();

    let sock = tmp.path().join("data-url-10.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    let sid = "data-url-batch-10";
    client
        .send(&json!({
            "op": "open",
            "session": sid,
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 320,
            "height": 220,
            "sandbox": true,
            "watchdog_interact_ms": 100,
            "watchdog_max_consecutive": 3
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _frame1 = client.next_event(Duration::from_secs(10)).await;

    let all_tiles_match = |shm: &Path| -> bool {
        for (i, &(er, eg, eb)) in palette.iter().enumerate() {
            let col = i % 5;
            let row = i / 5;
            let px = read_xrgb_pixel(shm, 320, 220, 320 * 4, 0, 35 + col * 60, 85 + row * 60);
            let r = ((px >> 16) & 0xff) as i32;
            let g = ((px >> 8) & 0xff) as i32;
            let b = (px & 0xff) as i32;
            if (r - i32::from(er)).abs() > 16
                || (g - i32::from(eg)).abs() > 16
                || (b - i32::from(eb)).abs() > 16
            {
                return false;
            }
        }
        true
    };

    // 1. Tap #load: assign all 10 large PNG data URLs inside one touch handler.
    client
        .send(&json!({"op": "touch", "session": sid, "phase": "down", "x": 60, "y": 25}))
        .await;
    client
        .send(&json!({"op": "touch", "session": sid, "phase": "up", "x": 60, "y": 25}))
        .await;

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut painted = false;
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        let ev = client.next_event(rem).await;
        assert_ne!(ev["event"], "js_warning", "watchdog must not fire: {ev}");
        assert_ne!(ev["event"], "error", "unexpected error: {ev}");
        if ev["event"] == "frame_ready" && all_tiles_match(&shm_path) {
            painted = true;
            break;
        }
    }
    assert!(painted, "all 10 large data:image/png tiles must paint");

    // Wait for all 10 background worker decodes to finish populating the LRU cache.
    let cache_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < cache_deadline {
        if let Some(st) = super::media_loader::read_test_session_stats(sid)
            && st.cached_entries >= 10
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 2. Clear and re-assign the exact same 10 data URLs -> must hit LRU cache 10/10 times.
    client
        .send(&json!({"op": "touch", "session": sid, "phase": "down", "x": 200, "y": 25}))
        .await;
    client
        .send(&json!({"op": "touch", "session": sid, "phase": "up", "x": 200, "y": 25}))
        .await;
    let clear_deadline = Instant::now() + Duration::from_secs(5);
    let mut cleared = false;
    while Instant::now() < clear_deadline {
        let rem = clear_deadline.saturating_duration_since(Instant::now());
        let ev = client.next_event(rem).await;
        assert_ne!(
            ev["event"], "js_warning",
            "unexpected warning during clear: {ev}"
        );
        assert_ne!(ev["event"], "error", "unexpected error during clear: {ev}");
        if ev["event"] == "frame_ready" && !all_tiles_match(&shm_path) {
            cleared = true;
            break;
        }
    }
    assert!(cleared, "clearing img src attributes must clear tiles");

    client
        .send(&json!({"op": "touch", "session": sid, "phase": "down", "x": 60, "y": 25}))
        .await;
    client
        .send(&json!({"op": "touch", "session": sid, "phase": "up", "x": 60, "y": 25}))
        .await;

    let repeat_deadline = Instant::now() + Duration::from_secs(10);
    let mut repainted = false;
    while Instant::now() < repeat_deadline {
        let rem = repeat_deadline.saturating_duration_since(Instant::now());
        let ev = client.next_event(rem).await;
        assert_ne!(
            ev["event"], "js_warning",
            "watchdog must not fire on repeat: {ev}"
        );
        assert_ne!(ev["event"], "error", "unexpected error on repeat: {ev}");
        if ev["event"] == "frame_ready" && all_tiles_match(&shm_path) {
            repainted = true;
            break;
        }
    }
    assert!(repainted, "repeat load must repaint all 10 tiles from LRU");

    client.send(&json!({"op": "close", "session": sid})).await;
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;

    let stats = super::media_loader::read_test_session_stats(sid)
        .expect("media loader test stats must be recorded");
    assert_eq!(
        stats.watchdog_fired_total, 0,
        "V8 watchdog must fire 0 times across 10 large data URLs + repeat: {stats:?}"
    );
    assert_eq!(
        stats.cache_misses, 10,
        "initial 10 distinct data URLs should incur 10 background misses: {stats:?}"
    );
    assert_eq!(
        stats.cache_hits, 10,
        "repeat assignment of the same 10 data URLs must hit LRU cache 10/10 times: {stats:?}"
    );
    assert_eq!(stats.cached_entries, 10);
    assert!(
        stats.cached_bytes > 0
            && stats.cached_bytes <= super::media_loader::DEFAULT_MEDIA_LRU_BYTES
    );

    drop(client);
    handle.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_watchdog_soft_isolation_recovers_after_single_overrun() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("soft-wd");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; padding: 0; width: 240px; height: 240px; background: #141414; }
  #spin { position: fixed; left: 10px; top: 10px; width: 100px; height: 80px; background: #cc2222; border: 0; }
  #ok { position: fixed; left: 130px; top: 10px; width: 100px; height: 80px; background: #2255cc; border: 0; }
  #box { position: fixed; left: 10px; top: 120px; width: 220px; height: 100px; background: #aa2211; }
</style>
</head>
<body>
  <button id="spin"></button>
  <button id="ok"></button>
  <div id="box"></div>
  <script>
    document.getElementById('spin').addEventListener('click', () => {
      while (true) {}
    });
    document.getElementById('ok').addEventListener('click', () => {
      document.getElementById('box').style.background = '#22cc55';
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("soft-wd.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "soft-iso",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 240,
            "height": 240,
            "sandbox": true,
            "watchdog_load_ms": 200,
            "watchdog_interact_ms": 50,
            "watchdog_max_consecutive": 3
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _frame1 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 240, 240 * 4, 0, 60, 170),
        0x00aa_2211
    );

    // 1. Single overrun -> non-fatal js_warning, session & SHM remain alive.
    client
        .send(&json!({"op": "touch", "session": "soft-iso", "phase": "down", "x": 50, "y": 50}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "soft-iso", "phase": "up", "x": 50, "y": 50}))
        .await;
    let (warn1, before1) = client
        .recv_until("js_warning", Duration::from_secs(2))
        .await;
    assert!(
        !before1.iter().any(|e| e["event"] == "error"),
        "single overrun must not emit fatal error: {before1:?}"
    );
    assert_eq!(warn1["session"], "soft-iso");
    assert_eq!(warn1["code"], "js_timeout");
    assert_eq!(warn1["task"], "touch");
    assert_eq!(warn1["consecutive"], 1);
    assert_eq!(warn1["max_consecutive"], 3);
    assert!(shm_path.is_file(), "SHM must stay alive after js_warning");

    // 2. Subsequent tap on #ok works normally and resets consecutive timeout count to 0.
    client
        .send(&json!({"op": "touch", "session": "soft-iso", "phase": "down", "x": 180, "y": 50}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "soft-iso", "phase": "up", "x": 180, "y": 50}))
        .await;
    let (_ok_frame, before_ok) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert!(
        !before_ok
            .iter()
            .any(|e| e["event"] == "error" || e["event"] == "js_warning"),
        "healthy tap after recovery must not emit errors/warnings: {before_ok:?}"
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 240, 240 * 4, 0, 60, 170),
        0x0022_cc55
    );

    // 3. Three consecutive overruns -> two js_warnings (1/3, 2/3) followed by fatal error + unlink.
    for expected in 1..=2u64 {
        client
            .send(&json!({"op": "touch", "session": "soft-iso", "phase": "down", "x": 50, "y": 50}))
            .await;
        client
            .send(&json!({"op": "touch", "session": "soft-iso", "phase": "up", "x": 50, "y": 50}))
            .await;
        let (w, seen) = client
            .recv_until("js_warning", Duration::from_secs(2))
            .await;
        assert!(!seen.iter().any(|e| e["event"] == "error"));
        assert_eq!(w["code"], "js_timeout");
        assert_eq!(w["consecutive"], expected);
        assert_eq!(w["max_consecutive"], 3);
    }

    client
        .send(&json!({"op": "touch", "session": "soft-iso", "phase": "down", "x": 50, "y": 50}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "soft-iso", "phase": "up", "x": 50, "y": 50}))
        .await;
    let (fatal, _) = client.recv_until("error", Duration::from_secs(2)).await;
    assert_eq!(fatal["session"], "soft-iso");
    assert_eq!(fatal["code"], "js_timeout");
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;

    drop(client);
    handle.shutdown().await;
}

#[test]
fn slot_sync_state_legacy_mode_and_frame_released_gating() {
    use super::shm::SlotSyncState;

    let timeout = Duration::from_millis(100);
    let mut sync = SlotSyncState::new(timeout);
    let t0 = Instant::now();

    // Legacy host (never sends frame_released): never blocks slot reuse.
    assert!(!sync.sync_enabled());
    sync.mark_published(0, t0);
    sync.mark_published(1, t0);
    assert!(sync.is_in_flight(0));
    assert!(sync.is_in_flight(1));
    assert_eq!(sync.blocked_until(0, t0), None);
    assert_eq!(sync.blocked_until(1, t0), None);

    // Out-of-range slot is ignored cleanly.
    assert!(!sync.mark_released(2));
    assert!(!sync.sync_enabled());

    // First valid frame_released auto-activates tear-free sync and frees slot 0.
    assert!(sync.mark_released(0));
    assert!(sync.sync_enabled());
    assert!(!sync.is_in_flight(0));
    assert!(sync.is_in_flight(1));
    assert_eq!(sync.blocked_until(0, t0), None);
    assert!(sync.blocked_until(1, t0).is_some());

    // Re-publishing slot 0 puts both slots in flight; slot 1 stays blocked until
    // released or safety timeout expires.
    let t1 = t0 + Duration::from_millis(10);
    sync.mark_published(0, t1);
    assert!(sync.is_in_flight(0));
    assert!(sync.is_in_flight(1));
    assert!(sync.blocked_until(1, t1).is_some());
    assert_eq!(sync.blocked_until(1, t0 + timeout), None);

    // Explicit release unblocks slot 1 immediately.
    assert!(sync.mark_released(1));
    assert!(!sync.is_in_flight(1));
    assert_eq!(sync.blocked_until(1, t1), None);
}

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_double_buffer_frame_released_gates_slot_reuse_and_timeout_recovers() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("sync-app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; width: 160px; height: 160px; background: #101010; }
  #btn { position: fixed; left: 20px; top: 20px; width: 120px; height: 120px; background: #cc1122; border: 0; }
</style>
</head>
<body>
  <button id="btn"></button>
  <script>
    const colors = ['#11cc22', '#2244dd', '#ddaa11', '#cc33cc', '#11cccc'];
    let idx = 0;
    const btn = document.getElementById('btn');
    btn.addEventListener('click', () => {
      btn.style.background = colors[idx % colors.length];
      idx++;
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("sync.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "sync-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 160,
            "height": 160,
            "sandbox": true,
            "double_buffer": true
        }))
        .await;

    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    assert_eq!(opened["slots"], 2);
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());

    // Frame 1 -> slot 0.
    let frame1 = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(frame1["event"], "frame_ready");
    assert_eq!(frame1["seq"], 1);
    assert_eq!(frame1["slot"], 0);

    // Frame 2 -> slot 1 (both slots are now in-flight).
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "down", "x": 80, "y": 80}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "up", "x": 80, "y": 80}))
        .await;
    let (frame2, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame2["seq"], 2);
    assert_eq!(frame2["slot"], 1);

    // Host sends first frame_released(0) -> auto-activates sync & frees slot 0.
    client
        .send(&json!({"op": "frame_released", "session": "sync-sess", "slot": 0}))
        .await;

    // Frame 3 -> lands on freed slot 0 (now both slot 0 and slot 1 are in-flight).
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "down", "x": 80, "y": 80}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "up", "x": 80, "y": 80}))
        .await;
    let (frame3, _) = client
        .recv_until("frame_ready", Duration::from_secs(5))
        .await;
    assert_eq!(frame3["seq"], 3);
    assert_eq!(frame3["slot"], 0);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 160, 160, 640, 0, 80, 80),
        0x0022_44DD
    );

    // Next tap wants slot 1, which is STILL in-flight -> must defer while unreleased.
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "down", "x": 80, "y": 80}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "up", "x": 80, "y": 80}))
        .await;
    client.expect_no_event(Duration::from_millis(60)).await;

    // Release slot 1 -> Frame 4 publishes immediately onto slot 1 with updated pixels.
    client
        .send(&json!({"op": "frame_released", "session": "sync-sess", "slot": 1}))
        .await;
    let (frame4, _) = client
        .recv_until("frame_ready", Duration::from_secs(2))
        .await;
    assert_eq!(frame4["seq"], 4);
    assert_eq!(frame4["slot"], 1);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 160, 160, 640, 1, 80, 80),
        0x00DD_AA11
    );

    // Both slots 0 and 1 are in-flight again; without sending frame_released, the
    // safety timeout (~150ms) must still allow Frame 5 to publish instead of hanging.
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "down", "x": 80, "y": 80}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "sync-sess", "phase": "up", "x": 80, "y": 80}))
        .await;
    let (frame5, _) = client
        .recv_until("frame_ready", Duration::from_secs(2))
        .await;
    assert_eq!(frame5["seq"], 5);
    assert_eq!(frame5["slot"], 0);
    assert_eq!(
        read_xrgb_pixel(&shm_path, 160, 160, 640, 0, 80, 80),
        0x00CC_33CC
    );

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[tokio::test]
async fn incremental_sink_failure_recovers_via_full_repaint_instead_of_killing_session() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::session::{CompositorEvent, OpenParams, SessionCmd, SurfaceHandle};
    use super::shm::{DirtyRect, FrameSink, FrameWrite};

    struct FailingIncrementalSink {
        width: u32,
        height: u32,
        fail_full: Arc<AtomicBool>,
        subrect_attempts: Arc<AtomicUsize>,
        full_writes: Arc<AtomicUsize>,
        last_full_rgba: Arc<Mutex<Vec<u8>>>,
    }

    impl FrameSink for FailingIncrementalSink {
        fn path(&self) -> &std::path::Path {
            std::path::Path::new("")
        }
        fn width(&self) -> u32 {
            self.width
        }
        fn height(&self) -> u32 {
            self.height
        }
        fn stride(&self) -> u32 {
            self.width * 4
        }
        fn double_buffered(&self) -> bool {
            false
        }
        fn write_full_rgba(&mut self, rgba: &[u8]) -> std::io::Result<Option<FrameWrite>> {
            self.write_full_rgba_force(rgba).map(Some)
        }
        fn write_full_rgba_force(&mut self, rgba: &[u8]) -> std::io::Result<FrameWrite> {
            if self.fail_full.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("simulated fatal full-frame failure"));
            }
            self.full_writes.fetch_add(1, Ordering::SeqCst);
            *self.last_full_rgba.lock().unwrap() = rgba.to_vec();
            let dirty = DirtyRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            };
            Ok(FrameWrite {
                dirty,
                dirty_rects: vec![dirty],
                slot: None,
            })
        }
        fn write_subrect_rgba(
            &mut self,
            _x: u32,
            _y: u32,
            _w: u32,
            _h: u32,
            _rgba: &[u8],
        ) -> std::io::Result<Option<FrameWrite>> {
            self.subrect_attempts.fetch_add(1, Ordering::SeqCst);
            Err(std::io::Error::other(
                "simulated Vulkan DMA-BUF surface evicted",
            ))
        }
        fn write_subrects_rgba(
            &mut self,
            _rects: &[(u32, u32, u32, u32, &[u8])],
        ) -> std::io::Result<Option<FrameWrite>> {
            self.subrect_attempts.fetch_add(1, Ordering::SeqCst);
            Err(std::io::Error::other(
                "simulated Vulkan DMA-BUF surface evicted",
            ))
        }
        fn apply_scroll_shift_and_strips(
            &mut self,
            _shift_x: i32,
            _shift_y: i32,
            _strips: &[(u32, u32, u32, u32, &[u8])],
        ) -> std::io::Result<Option<FrameWrite>> {
            self.subrect_attempts.fetch_add(1, Ordering::SeqCst);
            Err(std::io::Error::other(
                "simulated Vulkan DMA-BUF scroll surface evicted",
            ))
        }
    }

    use base64::Engine as _;
    let html = r##"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; width: 160px; height: 160px; background: #102030; }
  #btn { position: fixed; left: 40px; top: 40px; width: 60px; height: 60px; background: #aa2211; border: 0; }
</style>
</head>
<body>
  <button id="btn"></button>
  <script>
    let n = 0;
    const btn = document.getElementById('btn');
    btn.addEventListener('click', () => {
      n++;
      btn.style.background = n === 1 ? '#11dd44' : '#3355ff';
    });
  </script>
</body>
</html>"##;
    let data_url = format!(
        "data:text/html;charset=utf-8;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(html.as_bytes())
    );

    let fail_full = Arc::new(AtomicBool::new(false));
    let subrect_attempts = Arc::new(AtomicUsize::new(0));
    let full_writes = Arc::new(AtomicUsize::new(0));
    let last_full_rgba = Arc::new(Mutex::new(Vec::new()));

    let sink = FailingIncrementalSink {
        width: 160,
        height: 160,
        fail_full: Arc::clone(&fail_full),
        subrect_attempts: Arc::clone(&subrect_attempts),
        full_writes: Arc::clone(&full_writes),
        last_full_rgba: Arc::clone(&last_full_rgba),
    };

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::channel(super::EVENT_CHANNEL_CAP);
    let params = OpenParams {
        session: "p1-19-fallback".to_string(),
        entry: data_url,
        width: 160,
        height: 160,
        sandbox: true,
        app_root: None,
        media_roots: Vec::new(),
        state_path: None,
        theme: None,
        preload_js: None,
        double_buffer: false,
        dmabuf: false,
        load_timeout_ms: None,
        interact_timeout_ms: None,
        watchdog_load_ms: None,
        watchdog_interact_ms: None,
        watchdog_max_consecutive: None,
        heap_cap_mb: 48,
    };

    let handle =
        SurfaceHandle::spawn_with_sink(params, ev_tx, Box::new(sink)).expect("spawn with sink");

    let ev1 = tokio::time::timeout(Duration::from_secs(10), ev_rx.recv())
        .await
        .expect("opened timeout")
        .expect("opened event");
    assert!(matches!(ev1, CompositorEvent::Opened { .. }));
    let ev2 = tokio::time::timeout(Duration::from_secs(10), ev_rx.recv())
        .await
        .expect("frame1 timeout")
        .expect("frame1 event");
    assert!(matches!(ev2, CompositorEvent::FrameReady { seq: 1, .. }));
    assert_eq!(full_writes.load(Ordering::SeqCst), 1);

    // Trigger incremental subrect update -> subrect sink fails, must recover via full repaint!
    assert!(handle.send(SessionCmd::Touch {
        phase: "down".to_string(),
        id: 0,
        x: 70.0,
        y: 70.0,
    }));
    assert!(handle.send(SessionCmd::Touch {
        phase: "up".to_string(),
        id: 0,
        x: 70.0,
        y: 70.0,
    }));

    let ev3 = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .expect("frame2 timeout")
        .expect("frame2 event");
    match ev3 {
        CompositorEvent::FrameReady { seq, dirty, .. } => {
            assert_eq!(seq, 2);
            assert_eq!(
                dirty,
                DirtyRect {
                    x: 0,
                    y: 0,
                    w: 160,
                    h: 160
                }
            );
        }
        other => panic!("expected graceful fallback FrameReady seq 2, got {other:?}"),
    }
    assert!(
        subrect_attempts.load(Ordering::SeqCst) >= 1,
        "incremental path must have been attempted before fallback"
    );
    assert_eq!(full_writes.load(Ordering::SeqCst), 2);
    {
        let rgba = last_full_rgba.lock().unwrap();
        let off = (70 * 160 + 70) * 4;
        assert_eq!(&rgba[off..off + 3], &[0x11, 0xdd, 0x44]);
    }

    // Now make full-frame presentation itself fail -> must emit fatal load_error.
    fail_full.store(true, Ordering::SeqCst);
    assert!(handle.send(SessionCmd::Touch {
        phase: "down".to_string(),
        id: 0,
        x: 70.0,
        y: 70.0,
    }));
    assert!(handle.send(SessionCmd::Touch {
        phase: "up".to_string(),
        id: 0,
        x: 70.0,
        y: 70.0,
    }));
    let ev4 = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .expect("fatal error timeout")
        .expect("fatal error event");
    assert!(
        matches!(
            ev4,
            CompositorEvent::Error {
                code: "load_error",
                ..
            }
        ),
        "expected fatal load_error when full repaint fails, got {ev4:?}"
    );

    handle.shutdown().await;
}

#[test]
fn channel_frame_sink_backpressure_coalesces_into_full_frame() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let mut sink = ChannelFrameSink::new(4, 4, tx).unwrap();

    // Fill capacity (2 slots).
    let base = vec![0x10u8; 4 * 4 * 4];
    assert!(sink.write_full_rgba_force(&base).is_ok());
    assert!(
        sink.write_subrect_rgba(0, 0, 1, 1, &[0x20, 0x30, 0x40, 0xff])
            .unwrap()
            .is_some()
    );
    assert!(!sink.has_pending_backpressure_frame());

    // Channel is now full: 10 subrect writes drop cleanly and mark needs_full_frame.
    for i in 0..10u8 {
        let px = [i.wrapping_mul(20), 0xaa, 0xbb, 0xff];
        let res = sink.write_subrect_rgba(2, 2, 1, 1, &px).unwrap();
        assert!(res.is_none(), "write under full channel must coalesce");
        assert!(sink.has_pending_backpressure_frame());
    }

    // Drain the 2 queued frames; channel has never exceeded its bounded cap of 2.
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err());

    // Flushing backpressure emits a single coalesced FULL frame with the latest pixel.
    let fw = sink
        .flush_pending_backpressure_frame()
        .unwrap()
        .expect("coalesced full catchup");
    assert_eq!(
        fw.dirty,
        DirtyRect {
            x: 0,
            y: 0,
            w: 4,
            h: 4
        }
    );
    assert!(!sink.has_pending_backpressure_frame());
    let patch = rx.try_recv().unwrap();
    assert_eq!(patch.dirty, fw.dirty);
    let off = (2 * 4 + 2) * 4;
    assert_eq!(&patch.rgba[off..off + 4], &[9 * 20, 0xaa, 0xbb, 0xff]);
}

#[tokio::test]
async fn preview_ws_enforces_per_session_concurrency_cap_429_and_releases_on_drop() {
    use futures_util::StreamExt as _;
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, preview_routes()).await;
    });

    let create_req = json!({
        "html": "<!doctype html><html><body style='margin:0;width:120px;height:120px;background:#223344;'></body></html>",
        "width": 120,
        "height": 120
    });
    let create_resp = preview_routes()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/ui/session")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(create_req.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_resp.status(), axum::http::StatusCode::OK);
    let created: Value =
        serde_json::from_slice(&create_resp.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    let ws_path = created["ws"].as_str().unwrap().to_string();
    let ws_url = format!("ws://{addr}{ws_path}");

    // Open MAX_WS_PER_SESSION (2) concurrent WebSockets.
    let (mut ws1, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("ws1 connect");
    let (mut ws2, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("ws2 connect");
    let _ = tokio::time::timeout(Duration::from_secs(10), ws1.next()).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), ws2.next()).await;

    // 3rd concurrent request for the same session must be rejected with 429 Too Many Requests.
    let third = preview_routes()
        .oneshot(
            axum::http::Request::builder()
                .uri(&ws_path)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(third.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);

    // Close ws1 -> RAII guard drops and allows a new WebSocket connection.
    let _ = ws1.close(None).await;
    drop(ws1);

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut reconnected = false;
    while Instant::now() < deadline {
        if let Ok((mut ws3, _)) = tokio_tungstenite::connect_async(&ws_url).await {
            let _ = ws3.close(None).await;
            reconnected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        reconnected,
        "closing a WS must decrement concurrency guard and permit new connections"
    );

    let _ = ws2.close(None).await;
    server_task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn uds_rejects_oversized_line_and_bind_leaves_no_staging_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("bounded.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");

    // P2-8: Verify 0o600 permissions and zero leftover `.d*` staging directories.
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let entries: Vec<String> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        vec!["bounded.sock".to_string()],
        "staging dir must be cleaned up after atomic socket publish: {entries:?}"
    );

    // P1-24: Send >4 MiB without '\n' -> server rejects line & closes connection cleanly.
    let stream = UnixStream::connect(&sock).await.expect("connect");
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let chunk = vec![b'a'; 64 * 1024];
    let target_bytes = 4 * 1024 * 1024 + 128 * 1024;
    let mut written = 0usize;
    while written < target_bytes {
        if w.write_all(&chunk).await.is_err() {
            break;
        }
        written += chunk.len();
    }
    let _ = w.flush().await;

    let mut resp = String::new();
    let read_out = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut resp))
        .await
        .expect("server must respond or close on oversized UDS line");
    match read_out {
        Ok(0) => {}
        Ok(_) => {
            let ev: Value = serde_json::from_str(&resp).expect("valid error JSON");
            assert_eq!(ev["event"], "error");
            assert!(
                ev["message"].as_str().unwrap_or("").contains("exceeds"),
                "expected size limit error message, got {ev}"
            );
            // Subsequent read must hit EOF or ConnectionReset (Linux delivers
            // ECONNRESET when the peer closes a Unix stream socket with unread
            // bytes still queued in its kernel receive buffer).
            resp.clear();
            let eof = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut resp))
                .await
                .expect("EOF timeout");
            match eof {
                Ok(0) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                    ) => {}
                other => {
                    panic!("server must close UDS connection after oversized line, got {other:?}")
                }
            }
        }
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
            ) => {}
        Err(e) => panic!("unexpected read error on oversized UDS line: {e}"),
    }

    // Server remains healthy for normal clients after rejecting the oversized peer.
    let mut client2 = TestClient::connect(&sock).await;
    client2.send(&json!({"op": "close"})).await;
    drop(client2);
    handle.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn media_loader_bounds_huge_data_urls_and_check_oom_counts_canvas_images() {
    use std::collections::{HashMap, VecDeque};

    use base64::Engine as _;
    use diting::diting_dom::NodeId;
    use diting::diting_layout::DecodedImage;

    use super::media_loader::{
        MAX_SESSION_CANVAS_IMAGE_BYTES, decode_data_url_within_budget,
        insert_canvas_images_bounded, map_resident_bytes,
    };

    // 1. A 4096x4096 solid-color PNG compresses to a few KB in base64, yet expands
    //    to 64 MiB RGBA (> 48 MiB budget) -> must be rejected BEFORE decoding.
    let mut solid_4k_png = Vec::new();
    {
        let mut enc = diting_png::Encoder::new(std::io::Cursor::new(&mut solid_4k_png), 4096, 4096);
        enc.set_color(diting_png::ColorType::Grayscale);
        enc.set_depth(diting_png::BitDepth::One);
        enc.set_compression(diting_png::Compression::Fastest);
        let mut writer = enc.write_header().expect("4k png header");
        let row_bytes = 4096 / 8;
        let data = vec![0u8; row_bytes * 4096];
        writer.write_image_data(&data).expect("4k png data");
        writer.finish().expect("4k png finish");
    }
    assert!(
        solid_4k_png.len() < 128 * 1024,
        "solid 4096x4096 PNG should be tiny compressed, got {} bytes",
        solid_4k_png.len()
    );
    let huge_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&solid_4k_png)
    );
    assert!(
        decode_data_url_within_budget(&huge_url, MAX_SESSION_CANVAS_IMAGE_BYTES).is_none(),
        "64 MiB decoded data:image/png must be rejected before decoding"
    );

    // 2. Per-session canvas_images injection enforces aggregate byte budget & entry cap
    //    via oldest-entry eviction (20 x 4 MiB = 80 MiB stays <= 16 MiB cap).
    let mut map: HashMap<NodeId, DecodedImage> = HashMap::new();
    let mut order: VecDeque<NodeId> = VecDeque::new();
    let cap_bytes = 16 * 1024 * 1024;
    let four_mib = 1024 * 1024 * 4;
    for i in 1..=20u32 {
        let img = DecodedImage::new(1024, 1024, vec![i as u8; four_mib]);
        let (changed, _evicted, refused) = insert_canvas_images_bounded(
            &mut map,
            &mut order,
            vec![(NodeId::new(i), img)],
            cap_bytes,
            64,
        );
        assert!(changed);
        assert!(refused.is_empty());
        assert!(
            map_resident_bytes(&map) <= cap_bytes,
            "canvas_images resident bytes {} exceeded cap {cap_bytes}",
            map_resident_bytes(&map)
        );
    }
    assert_eq!(map.len(), 4);
    assert_eq!(map_resident_bytes(&map), cap_bytes);
    assert!(
        !map.contains_key(&NodeId::new(1)),
        "oldest entries must be evicted"
    );
    assert!(
        map.contains_key(&NodeId::new(20)),
        "newest entry must be retained"
    );

    // 3. SurfaceSession::check_oom() accounts for st.canvas_images resident bytes:
    //    allocating huge <canvas> bitmaps (stored in st.canvas_images) past heap_cap_mb
    //    must trigger fatal `error { code: "oom" }`.
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("canvas-oom");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; width: 200px; height: 200px; background: #101010; }
  #trigger { position: fixed; left: 10px; top: 10px; width: 180px; height: 180px; background: #334455; border: 0; }
</style>
</head>
<body>
  <button id="trigger"></button>
  <script>
    document.getElementById('trigger').addEventListener('click', () => {
      for (let i = 0; i < 4; i++) {
        const c = document.createElement('canvas');
        c.width = 1600;
        c.height = 1600;
        const ctx = c.getContext('2d');
        ctx.fillStyle = '#ff0000';
        ctx.fillRect(0, 0, 10, 10);
        document.body.appendChild(c);
      }
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("canvas-oom.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "canvas-oom-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 200,
            "height": 200,
            "sandbox": true,
            "heap_cap_mb": 16,
            "interact_timeout_ms": 1000
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _frame1 = client.next_event(Duration::from_secs(10)).await;

    client
        .send(&json!({"op": "touch", "session": "canvas-oom-sess", "phase": "down", "x": 100, "y": 100}))
        .await;
    client
        .send(&json!({"op": "touch", "session": "canvas-oom-sess", "phase": "up", "x": 100, "y": 100}))
        .await;
    let (err_ev, _) = client.recv_until("error", Duration::from_secs(5)).await;
    assert_eq!(
        err_ev["code"], "oom",
        "st.canvas_images exceeding heap_cap_mb must trigger oom, got {err_ev}"
    );
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;

    drop(client);
    handle.shutdown().await;
}

#[tokio::test]
async fn ui_compositor_key_repeat_and_modifier_bitmask_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head><meta charset="utf-8"><style>html,body{margin:0;width:160px;height:120px;background:#111;}</style></head>
<body>
<script>
window.addEventListener('keydown', (e) => {
  window.__ditingHost.toast(JSON.stringify({
    key: e.key,
    code: e.code,
    repeat: e.repeat,
    shift: e.shiftKey,
    ctrl: e.ctrlKey,
    alt: e.altKey,
    meta: e.metaKey,
  }));
});
</script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("key-mod-repeat.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "kmr-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 160,
            "height": 120,
            "sandbox": true
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _f1 = client.next_event(Duration::from_secs(10)).await;

    // 1. Key repeat=true must surface on KeyboardEvent.repeat.
    client
        .send(&json!({
            "op": "key",
            "session": "kmr-sess",
            "phase": "down",
            "key": "KeyW",
            "code": "KeyW",
            "repeat": true
        }))
        .await;
    let (t1, _) = client.recv_until("toast", Duration::from_secs(5)).await;
    let r1: serde_json::Value = serde_json::from_str(t1["message"].as_str().unwrap()).unwrap();
    assert_eq!(r1["repeat"], true, "expected repeat=true, got {r1}");
    assert_eq!(r1["shift"], false);

    // 2. Wire modifiers=1 must map to shiftKey=true (not altKey).
    client
        .send(&json!({
            "op": "key",
            "session": "kmr-sess",
            "phase": "down",
            "key": "ArrowRight",
            "modifiers": 1
        }))
        .await;
    let (t2, _) = client.recv_until("toast", Duration::from_secs(5)).await;
    let r2: serde_json::Value = serde_json::from_str(t2["message"].as_str().unwrap()).unwrap();
    assert_eq!(r2["shift"], true, "modifiers=1 must set shiftKey, got {r2}");
    assert_eq!(r2["ctrl"], false);
    assert_eq!(r2["alt"], false);
    assert_eq!(r2["meta"], false);
    assert_eq!(r2["repeat"], false);

    // 3. Wire modifiers=2|4|8 must map to ctrlKey + altKey + metaKey.
    client
        .send(&json!({
            "op": "key",
            "session": "kmr-sess",
            "phase": "down",
            "key": "ArrowLeft",
            "modifiers": 14
        }))
        .await;
    let (t3, _) = client.recv_until("toast", Duration::from_secs(5)).await;
    let r3: serde_json::Value = serde_json::from_str(t3["message"].as_str().unwrap()).unwrap();
    assert_eq!(r3["shift"], false);
    assert_eq!(r3["ctrl"], true);
    assert_eq!(r3["alt"], true);
    assert_eq!(r3["meta"], true);

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[tokio::test]
async fn ui_compositor_css_transform_transition_emits_intermediate_frames() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head><meta charset="utf-8"><style>
  html, body { margin: 0; width: 240px; height: 100px; background: #101010; overflow: hidden; }
  .tile {
    position: absolute;
    left: 0;
    top: 20px;
    width: 40px;
    height: 40px;
    background: #ff4422;
    transform: translate(0px, 0px);
    transition: transform 140ms linear;
  }
</style></head>
<body>
  <div id="t" class="tile"></div>
  <script>
    window.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowRight') {
        document.getElementById('t').style.transform = 'translate(160px, 0px)';
      }
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("css-trans.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "trans-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 240,
            "height": 100,
            "sandbox": true
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let stride = opened["stride"].as_u64().unwrap() as usize;
    let _f1 = client.next_event(Duration::from_secs(10)).await;
    // Initial tile occupies x=[0..40), y=[20..60).
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 100, stride, 0, 20, 40),
        0x00FF_4422
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 100, stride, 0, 180, 40),
        0x0010_1010
    );

    // Trigger transition via keydown without any prior getComputedStyle call.
    client
        .send(&json!({
            "op": "key",
            "session": "trans-sess",
            "phase": "down",
            "key": "ArrowRight"
        }))
        .await;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let mut frame_count = 0usize;
    let mut saw_mid_position = false;
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match client
            .try_next_event(rem.min(Duration::from_millis(220)))
            .await
        {
            Some(ev) if ev["event"] == "frame_ready" => {
                frame_count += 1;
                // Check whether the red tile is currently painted in the middle band (x in 50..150).
                for probe_x in [60usize, 85, 110, 135] {
                    if read_xrgb_pixel(&shm_path, 240, 100, stride, 0, probe_x, 40) == 0x00FF_4422 {
                        saw_mid_position = true;
                    }
                }
                if read_xrgb_pixel(&shm_path, 240, 100, stride, 0, 180, 40) == 0x00FF_4422
                    && frame_count >= 3
                {
                    break;
                }
            }
            Some(_) => {}
            None => break,
        }
    }

    assert!(
        frame_count >= 3,
        "expected >=3 interpolated frame_ready events during 140ms transform transition, got {frame_count}"
    );
    assert!(
        saw_mid_position,
        "expected at least one intermediate frame painting tile between x=0 and x=160 (frames={frame_count})"
    );
    assert_eq!(
        read_xrgb_pixel(&shm_path, 240, 100, stride, 0, 180, 40),
        0x00FF_4422,
        "tile must reach final translate(160px, 0px) position"
    );

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[tokio::test]
async fn ui_compositor_raf_cadence_stays_near_60fps() {
    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r##"<!doctype html>
<html>
<head><meta charset="utf-8"><style>html,body{margin:0;width:160px;height:120px;background:#111;}</style></head>
<body>
<canvas id="c" width="160" height="120"></canvas>
<script>
const ctx = document.getElementById('c').getContext('2d');
let n = 0;
function tick() {
  n++;
  ctx.fillStyle = (n & 1) ? '#223344' : '#443322';
  ctx.fillRect(0, 0, 16, 16);
  requestAnimationFrame(tick);
}
requestAnimationFrame(tick);
</script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("raf-cadence.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "raf-sess",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 160,
            "height": 120,
            "sandbox": true
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());

    // Warm up 3 frames, then sample 12 consecutive frame intervals.
    for _ in 0..3 {
        let _ = client
            .recv_until("frame_ready", Duration::from_secs(5))
            .await;
    }
    let mut deltas_ms = Vec::with_capacity(12);
    let mut prev = std::time::Instant::now();
    for _ in 0..12 {
        let _ = client
            .recv_until("frame_ready", Duration::from_secs(5))
            .await;
        let now = std::time::Instant::now();
        deltas_ms.push(now.duration_since(prev).as_secs_f64() * 1000.0);
        prev = now;
    }
    deltas_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = deltas_ms[deltas_ms.len() / 2];
    assert!(
        (13.0..=17.5).contains(&p50),
        "expected empty-load rAF P50 near 16.67ms (60fps), got {p50:.2}ms (samples={deltas_ms:?})"
    );

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[test]
fn client_command_touch_deserializes_explicit_id_and_defaults_to_zero() {
    use super::ClientCommand;

    let with_id: ClientCommand = serde_json::from_str(
        r#"{"op":"touch","session":"app-moba-3d","phase":"down","id":1,"x":1820,"y":920,"ts_ms":1798773600000}"#,
    )
    .expect("deserialize touch with explicit id");
    match with_id {
        ClientCommand::Touch {
            session,
            phase,
            id,
            x,
            y,
            ..
        } => {
            assert_eq!(session, "app-moba-3d");
            assert_eq!(phase, "down");
            assert_eq!(id, 1);
            assert_eq!(x, 1820.0);
            assert_eq!(y, 920.0);
        }
        other => panic!("expected ClientCommand::Touch, got {other:?}"),
    }

    let max_slot: ClientCommand = serde_json::from_str(
        r#"{"op":"touch","session":"app-moba-3d","phase":"move","id":9,"x":500,"y":400}"#,
    )
    .expect("deserialize touch with id=9");
    assert!(matches!(max_slot, ClientCommand::Touch { id: 9, .. }));

    let omitted_id: ClientCommand =
        serde_json::from_str(r#"{"op":"touch","session":"legacy","phase":"up","x":100,"y":200}"#)
            .expect("deserialize legacy touch without id");
    match omitted_id {
        ClientCommand::Touch {
            session,
            phase,
            id,
            x,
            y,
            ..
        } => {
            assert_eq!(session, "legacy");
            assert_eq!(phase, "up");
            assert_eq!(id, 0, "omitted id must default to 0");
            assert_eq!(x, 100.0);
            assert_eq!(y, 200.0);
        }
        other => panic!("expected ClientCommand::Touch, got {other:?}"),
    }
}

#[test]
fn active_touch_tracker_and_per_id_move_coalescing() {
    use std::collections::VecDeque;

    use super::SessionCmd;
    use super::input_map::{ActiveTouchTracker, build_touch_op, coalesce_touch_move_burst};
    use diting::diting_js::{NativeInputOp, NativeTouchKind};

    let mut tracker = ActiveTouchTracker::new();
    assert!(tracker.is_empty());

    // Stray move/up before down are ignored cleanly.
    assert!(build_touch_op("move", 0, 10.0, 20.0, &mut tracker).is_none());
    assert!(build_touch_op("up", 0, 10.0, 20.0, &mut tracker).is_none());

    // Finger 0 down -> Finger 1 down -> Finger 0 move -> Finger 1 up leaves Finger 0 intact.
    let (op0_down, mv0_d) = build_touch_op("down", 0, 100.0, 200.0, &mut tracker).unwrap();
    assert!(!mv0_d);
    assert!(matches!(
        op0_down,
        NativeInputOp::Touch {
            kind: NativeTouchKind::Start,
            ref points
        } if points.len() == 1 && points[0].id == 0 && points[0].force == 1.0
    ));
    assert_eq!(tracker.coords(0), Some((100.0, 200.0)));

    let (op1_down, _) = build_touch_op("down", 1, 800.0, 400.0, &mut tracker).unwrap();
    assert!(matches!(
        op1_down,
        NativeInputOp::Touch {
            kind: NativeTouchKind::Start,
            ref points
        } if points.len() == 1 && points[0].id == 1
    ));
    assert_eq!(tracker.len(), 2);

    let (op0_move, mv0) = build_touch_op("move", 0, 130.0, 210.0, &mut tracker).unwrap();
    assert!(mv0);
    assert!(matches!(
        op0_move,
        NativeInputOp::Touch {
            kind: NativeTouchKind::Move,
            ref points
        } if points.len() == 1 && points[0].id == 0 && points[0].x == 130.0
    ));
    assert_eq!(tracker.coords(1), Some((800.0, 400.0)));

    let (op1_up, mv1_u) = build_touch_op("up", 1, 820.0, 410.0, &mut tracker).unwrap();
    assert!(!mv1_u);
    assert!(matches!(
        op1_up,
        NativeInputOp::Touch {
            kind: NativeTouchKind::End,
            ref points
        } if points.len() == 1 && points[0].id == 1 && points[0].force == 0.0
    ));
    assert!(tracker.contains(0));
    assert!(!tracker.contains(1));

    // Duplicate up for finger 1 must not affect finger 0.
    assert!(build_touch_op("up", 1, 820.0, 410.0, &mut tracker).is_none());
    assert!(tracker.contains(0));

    tracker.clear();
    assert!(tracker.is_empty());

    // Per-ID move coalescing: interleaved finger 0 + finger 1 moves coalesce independently
    // and never cross a non-move barrier (`up`).
    let mk_touch = |phase: &str, id: u8, x: f64, y: f64| SessionCmd::Touch {
        phase: phase.to_string(),
        id,
        x,
        y,
    };
    let mut q = VecDeque::from(vec![
        mk_touch("move", 1, 100.0, 200.0),
        mk_touch("move", 0, 20.0, 30.0),
        mk_touch("move", 1, 115.0, 205.0),
        mk_touch("move", 0, 35.0, 45.0),
        mk_touch("up", 1, 115.0, 205.0),
        mk_touch("move", 0, 50.0, 60.0),
    ]);
    let (batch, trailing) =
        coalesce_touch_move_burst(mk_touch("move", 0, 10.0, 15.0), || q.pop_front());

    // Both finger 0 and finger 1 latest moves are preserved in first-seen order.
    assert_eq!(batch.len(), 2, "expected 2 coalesced moves, got {batch:?}");
    assert!(matches!(
        &batch[0],
        SessionCmd::Touch { phase, id: 0, x, y } if phase == "move" && *x == 35.0 && *y == 45.0
    ));
    assert!(matches!(
        &batch[1],
        SessionCmd::Touch { phase, id: 1, x, y } if phase == "move" && *x == 115.0 && *y == 205.0
    ));
    // Barrier `up(id=1)` stopped draining, leaving post-up `move(id=0, 50, 60)` still queued.
    assert!(matches!(
        trailing,
        Some(SessionCmd::Touch { ref phase, id: 1, .. }) if phase == "up"
    ));
    assert_eq!(q.len(), 1);
    assert!(matches!(
        q.front(),
        Some(SessionCmd::Touch { phase, id: 0, x, y }) if phase == "move" && *x == 50.0 && *y == 60.0
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_multitouch_moba_isolation_pointer_and_touch_events() {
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
  html, body { margin: 0; padding: 0; width: 400px; height: 300px; background: #101820; overflow: hidden; }
  #joy { position: fixed; left: 0; top: 0; width: 180px; height: 300px; background: #1b2838; }
  #skill { position: fixed; left: 200px; top: 0; width: 200px; height: 140px; background: #2a1b38; }
  #atk { position: fixed; left: 200px; top: 150px; width: 200px; height: 150px; background: #381b1b; }
</style>
</head>
<body>
  <div id="joy"></div>
  <div id="skill"></div>
  <div id="atk"></div>
  <script>
    const peLog = [];
    const teLog = [];
    const ids = (list) => Array.from(list, (t) => t.identifier);
    for (const id of ['joy', 'skill', 'atk']) {
      const el = document.getElementById(id);
      for (const ty of ['pointerdown', 'pointermove', 'pointerup', 'pointercancel']) {
        el.addEventListener(ty, (e) => {
          if (ty === 'pointerdown' && el.setPointerCapture) {
            try { el.setPointerCapture(e.pointerId); } catch (_) {}
          }
          peLog.push({
            el: id,
            type: ty,
            pid: e.pointerId,
            pt: e.pointerType,
            primary: e.isPrimary,
            x: Math.round(e.clientX),
            y: Math.round(e.clientY),
          });
        });
      }
      for (const ty of ['touchstart', 'touchmove', 'touchend', 'touchcancel']) {
        el.addEventListener(ty, (e) => {
          teLog.push({
            el: id,
            type: ty,
            touches: ids(e.touches),
            targetTouches: ids(e.targetTouches),
            changed: ids(e.changedTouches),
          });
        });
      }
    }
    window.__ditingHost.onEvent((type) => {
      if (type === 'dump') {
        window.__ditingHost.call('report', { pe: peLog, te: teLog });
      }
    });
  </script>
</body>
</html>"##,
    )
    .unwrap();

    let sock = tmp.path().join("moba-mt.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;

    client
        .send(&json!({
            "op": "open",
            "session": "app-moba-3d",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 400,
            "height": 300,
            "sandbox": true
        }))
        .await;
    let opened = client.next_event(Duration::from_secs(10)).await;
    assert_eq!(opened["event"], "opened");
    let shm_path = PathBuf::from(opened["shm_path"].as_str().unwrap());
    let _frame1 = client
        .recv_until("frame_ready", Duration::from_secs(10))
        .await;

    // 1. Left joystick finger (id=0): down -> move
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"down","id":0,"x":80,"y":150,"ts_ms":1000}))
        .await;
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"move","id":0,"x":110,"y":150,"ts_ms":1016}))
        .await;

    // 2. Concurrent right skill aim (id=1): down -> move -> up (MUST NOT disturb id=0!)
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"down","id":1,"x":260,"y":60,"ts_ms":1020}))
        .await;
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"move","id":1,"x":290,"y":80,"ts_ms":1036}))
        .await;
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"up","id":1,"x":300,"y":90,"ts_ms":1052}))
        .await;

    // 3. Concurrent attack tap (id=2): down -> up (id=0 STILL held!)
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"down","id":2,"x":260,"y":220,"ts_ms":1060}))
        .await;
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"up","id":2,"x":260,"y":220,"ts_ms":1080}))
        .await;

    // 4. Left joystick continues moving and finally lifts.
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"move","id":0,"x":140,"y":180,"ts_ms":1096}))
        .await;
    client
        .send(&json!({"op":"touch","session":"app-moba-3d","phase":"up","id":0,"x":140,"y":180,"ts_ms":1120}))
        .await;

    // Request event log dump from the page via HostBridge.
    client
        .send(&json!({"op":"host_event","session":"app-moba-3d","type":"dump","payload":{}}))
        .await;
    let (report, _) = client.recv_until("host_call", Duration::from_secs(5)).await;
    assert_eq!(report["method"], "report");
    let pe = report["params"]["pe"].as_array().unwrap();
    let te = report["params"]["te"].as_array().unwrap();

    // Every PointerEvent must have pointerType === "touch".
    assert_eq!(pe.len(), 9, "expected 9 pointer events: {pe:?}");
    for ev in pe {
        assert_eq!(ev["pt"], "touch", "pointerType must be touch: {ev}");
    }

    // Verify distinct, stable pointerIds and primary flags across the 3 fingers.
    let pid0 = pe[0]["pid"].as_i64().unwrap();
    let pid1 = pe[2]["pid"].as_i64().unwrap();
    let pid2 = pe[5]["pid"].as_i64().unwrap();
    assert!(
        pid0 >= 2 && pid1 > pid0 && pid2 > pid1,
        "pids={pid0},{pid1},{pid2}"
    );

    let expected_pe = vec![
        ("joy", "pointerdown", pid0, true, 80, 150),
        ("joy", "pointermove", pid0, true, 110, 150),
        ("skill", "pointerdown", pid1, false, 260, 60),
        ("skill", "pointermove", pid1, false, 290, 80),
        ("skill", "pointerup", pid1, false, 300, 90),
        ("atk", "pointerdown", pid2, false, 260, 220),
        ("atk", "pointerup", pid2, false, 260, 220),
        ("joy", "pointermove", pid0, true, 140, 180),
        ("joy", "pointerup", pid0, true, 140, 180),
    ];
    for (idx, (el, ty, pid, primary, x, y)) in expected_pe.into_iter().enumerate() {
        assert_eq!(
            (
                pe[idx]["el"].as_str().unwrap(),
                pe[idx]["type"].as_str().unwrap(),
                pe[idx]["pid"].as_i64().unwrap(),
                pe[idx]["primary"].as_bool().unwrap(),
                pe[idx]["x"].as_i64().unwrap(),
                pe[idx]["y"].as_i64().unwrap(),
            ),
            (el, ty, pid, primary, x, y),
            "pe[{idx}] mismatch in {pe:?}"
        );
    }

    // Verify TouchEvent touches / targetTouches / changedTouches isolation at every step.
    assert_eq!(
        te,
        &vec![
            json!({"el":"joy","type":"touchstart","touches":[0],"targetTouches":[0],"changed":[0]}),
            json!({"el":"joy","type":"touchmove","touches":[0],"targetTouches":[0],"changed":[0]}),
            json!({"el":"skill","type":"touchstart","touches":[0,1],"targetTouches":[1],"changed":[1]}),
            json!({"el":"skill","type":"touchmove","touches":[0,1],"targetTouches":[1],"changed":[1]}),
            json!({"el":"skill","type":"touchend","touches":[0],"targetTouches":[],"changed":[1]}),
            json!({"el":"atk","type":"touchstart","touches":[0,2],"targetTouches":[2],"changed":[2]}),
            json!({"el":"atk","type":"touchend","touches":[0],"targetTouches":[],"changed":[2]}),
            json!({"el":"joy","type":"touchmove","touches":[0],"targetTouches":[0],"changed":[0]}),
            json!({"el":"joy","type":"touchend","touches":[],"targetTouches":[],"changed":[0]}),
        ],
        "TouchEvent trace mismatch"
    );

    drop(client);
    wait_for_unlink(&shm_path, Duration::from_secs(5)).await;
    handle.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ui_compositor_web_audio_streams_open_blocks_and_close_over_uds() {
    use base64::Engine as _;

    let tmp = tempfile::tempdir().unwrap();
    let app_dir = tmp.path().join("audio-app");
    std::fs::create_dir_all(&app_dir).unwrap();
    let entry = app_dir.join("index.html");
    std::fs::write(
        &entry,
        r#"<!doctype html><html><body>
<script>
const ctx = new AudioContext();
ctx.resume();
const osc = ctx.createOscillator();
const gain = ctx.createGain();
osc.type = 'sine';
osc.frequency.value = 440;
gain.gain.value = 0.25;
osc.connect(gain);
gain.connect(ctx.destination);
osc.start();
</script>
</body></html>"#,
    )
    .unwrap();

    let sock = tmp.path().join("audio.sock");
    let handle = start(sock.clone()).await.expect("start ui-compositor");
    let mut client = TestClient::connect(&sock).await;
    client
        .send(&json!({
            "op": "open",
            "session": "audio-e2e",
            "entry": entry.to_string_lossy(),
            "app_root": app_dir.to_string_lossy(),
            "width": 320,
            "height": 200,
        }))
        .await;

    let mut saw_open = false;
    let mut saw_non_silent_block = false;
    let mut is_memfd = false;
    let mut shm_path = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !(saw_open && (saw_non_silent_block || is_memfd)) {
        let ev = client.next_event(Duration::from_secs(2)).await;
        match ev["event"].as_str() {
            Some("opened") => {
                shm_path = ev["shm_path"].as_str().unwrap_or("").to_string();
            }
            Some("audio_open") => {
                assert_eq!(ev["session"], "audio-e2e");
                assert_eq!(ev["sample_rate"], 48_000);
                assert_eq!(ev["channels"], 2);
                assert_eq!(ev["format"], "f32le");
                assert_eq!(ev["block_frames"], 960);
                is_memfd = ev["transport"] == "memfd_spsc";
                saw_open = true;
            }
            Some("audio_block") => {
                assert_eq!(ev["session"], "audio-e2e");
                let b64 = ev["pcm_b64"].as_str().unwrap();
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .unwrap();
                assert_eq!(bytes.len(), 7_680);
                let energy: f32 = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c).abs())
                    .sum();
                if energy > 1.0 {
                    saw_non_silent_block = true;
                }
            }
            _ => {}
        }
    }
    assert!(saw_open, "expected audio_open event over UDS");
    assert!(
        saw_non_silent_block || is_memfd,
        "expected non-silent audio_block PCM or memfd_spsc transport"
    );

    client
        .send(&json!({"op": "close", "session": "audio-e2e"}))
        .await;
    let mut saw_close = false;
    let close_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < close_deadline {
        let Some(ev) = client.try_next_event(Duration::from_millis(500)).await else {
            break;
        };
        if ev["event"] == "audio_close" && ev["session"] == "audio-e2e" {
            saw_close = true;
            break;
        }
    }
    assert!(saw_close, "expected audio_close event on session close");

    drop(client);
    if !shm_path.is_empty() {
        wait_for_unlink(Path::new(&shm_path), Duration::from_secs(5)).await;
    }
    handle.shutdown().await;
}
