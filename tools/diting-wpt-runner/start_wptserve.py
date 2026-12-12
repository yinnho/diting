#!/usr/bin/env python3
"""Launch official upstream wptserve on ephemeral localhost ports for diting-wpt-runner.

Injects /resources/testharnessreport.js and /resources/testdriver-vendor.js in memory
so the upstream web-platform-tests checkout stays 100% unmodified and requires no
/etc/hosts changes.
"""
from __future__ import annotations

import argparse
import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

TESTHARNESSREPORT_JS = b"""(function (global) {
  "use strict";

  const SUBTEST_STATUS = {
    0: "PASS",
    1: "FAIL",
    2: "TIMEOUT",
    3: "NOTRUN",
    4: "PRECONDITION_FAILED",
  };
  const HARNESS_STATUS = {
    0: "OK",
    1: "ERROR",
    2: "TIMEOUT",
    3: "PRECONDITION_FAILED",
  };

  global.__moliWptReport = {
    complete: false,
    status: { status: "PENDING", message: "" },
    tests: [],
  };

  function cleanStr(value) {
    const s = String(value == null ? "" : value);
    return typeof s.toWellFormed === "function" ? s.toWellFormed() : s;
  }

  function normSubtestStatus(raw) {
    if (typeof raw === "number" && Object.prototype.hasOwnProperty.call(SUBTEST_STATUS, raw)) {
      return SUBTEST_STATUS[raw];
    }
    return cleanStr(raw || "NOTRUN");
  }

  function normHarnessStatus(raw) {
    if (typeof raw === "number" && Object.prototype.hasOwnProperty.call(HARNESS_STATUS, raw)) {
      return HARNESS_STATUS[raw];
    }
    return cleanStr(raw || "ERROR");
  }

  function mapTest(t) {
    return {
      name: cleanStr(t && t.name),
      status: normSubtestStatus(t && t.status),
      message: cleanStr(t && t.message),
    };
  }

  if (typeof global.add_result_callback === "function") {
    global.add_result_callback(function (t) {
      global.__moliWptReport.tests.push(mapTest(t));
    });
  }

  if (typeof global.add_completion_callback === "function") {
    global.add_completion_callback(function (tests, status) {
      global.__moliWptReport.tests = Array.from(tests || [], mapTest);
      global.__moliWptReport.status = {
        status: normHarnessStatus(status && status.status),
        message: cleanStr(status && status.message),
      };
      global.__moliWptReport.complete = true;
      if (global.document && global.document.documentElement) {
        global.document.documentElement.dataset.moliWptDone = "true";
      }
    });
  }
})(typeof window !== "undefined" ? window : globalThis);
"""

TESTDRIVER_VENDOR_JS = b"""(function (global) {
  "use strict";
  if (!global.test_driver_internal) {
    global.test_driver_internal = {};
  }
  const internal = global.test_driver_internal;
  internal.in_automation = true;

  internal.click = async function (element) {
    if (!element) {
      throw new Error("test_driver.click: missing element");
    }
    if (typeof element.scrollIntoView === "function") {
      element.scrollIntoView({ block: "center", inline: "center" });
    }
    const rect = typeof element.getBoundingClientRect === "function"
      ? element.getBoundingClientRect()
      : { left: 0, top: 0, width: 10, height: 10 };
    const cx = rect.left + rect.width / 2;
    const cy = rect.top + rect.height / 2;
    const init = { bubbles: true, cancelable: true, composed: true, clientX: cx, clientY: cy, button: 0, buttons: 1 };
    if (typeof PointerEvent === "function") {
      element.dispatchEvent(new PointerEvent("pointerdown", init));
    }
    element.dispatchEvent(new MouseEvent("mousedown", init));
    if (typeof element.focus === "function") {
      element.focus();
    }
    if (typeof PointerEvent === "function") {
      element.dispatchEvent(new PointerEvent("pointerup", Object.assign({}, init, { buttons: 0 })));
    }
    element.dispatchEvent(new MouseEvent("mouseup", Object.assign({}, init, { buttons: 0 })));
    if (typeof element.click === "function") {
      element.click();
    } else {
      element.dispatchEvent(new MouseEvent("click", Object.assign({}, init, { buttons: 0, detail: 1 })));
    }
  };

  internal.send_keys = async function (element, keys) {
    if (!element) {
      throw new Error("test_driver.send_keys: missing element");
    }
    if (typeof element.focus === "function") {
      element.focus();
    }
    const text = String(keys == null ? "" : keys);
    for (const ch of text) {
      const evInit = { key: ch, bubbles: true, cancelable: true, composed: true };
      const kd = element.dispatchEvent(new KeyboardEvent("keydown", evInit));
      element.dispatchEvent(new KeyboardEvent("keypress", evInit));
      if (kd && "value" in element) {
        element.value = String(element.value || "") + ch;
        if (typeof InputEvent === "function") {
          element.dispatchEvent(new InputEvent("input", { data: ch, inputType: "insertText", bubbles: true, composed: true }));
        } else {
          element.dispatchEvent(new Event("input", { bubbles: true }));
        }
      }
      element.dispatchEvent(new KeyboardEvent("keyup", evInit));
    }
    if ("value" in element) {
      element.dispatchEvent(new Event("change", { bubbles: true }));
    }
  };

  internal.bless = async function (_intent, action) {
    if (global.document && global.document.body) {
      global.document.body.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    }
    if (typeof action === "function") {
      return await action();
    }
    return undefined;
  };

  internal.set_permission = async function () {
    return undefined;
  };
})(typeof window !== "undefined" ? window : globalThis);
"""


def alloc_free_ports(count: int) -> list[int]:
    socks = []
    ports = []
    for _ in range(count):
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("127.0.0.1", 0))
        ports.append(s.getsockname()[1])
        socks.append(s)
    for s in socks:
        s.close()
    return ports


def ensure_tls_cert(wpt_root: Path) -> tuple[Path, Path]:
    key_file = wpt_root / "tools" / "certs" / "web-platform.test.key"
    cert_file = wpt_root / "tools" / "certs" / "web-platform.test.pem"
    if not (key_file.is_file() and cert_file.is_file()):
        raise FileNotFoundError(
            f"missing upstream WPT certs under {wpt_root / 'tools' / 'certs'}"
        )
    return key_file, cert_file


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--wpt-root", required=True)
    args = parser.parse_args()

    wpt_root = Path(args.wpt_root).resolve()
    tools_dir = wpt_root / "tools"
    wptserve_dir = tools_dir / "wptserve"
    if not wptserve_dir.is_dir():
        sys.stderr.write(f"wptserve not found under {wptserve_dir}\n")
        return 2

    sys.path.insert(0, str(tools_dir))
    sys.path.insert(0, str(wptserve_dir))
    for tp in ("six", "h2", "hyperframe", "hpack", "pywebsocket3", "websockets"):
        p = tools_dir / "third_party" / tp
        if p.is_dir():
            sys.path.insert(0, str(p))
            src_p = p / "src"
            if src_p.is_dir():
                sys.path.insert(0, str(src_p))

    import logging
    from wptserve import config as wpt_config  # type: ignore
    from wptserve import handlers as wpt_handlers  # type: ignore
    from wptserve import routes as wpt_routes  # type: ignore
    from wptserve import server as wpt_server  # type: ignore

    logger = logging.getLogger("diting-wptserve")
    logger.setLevel(logging.ERROR)
    if not logger.handlers:
        logger.addHandler(logging.NullHandler())

    p_http1, p_http2, p_https1, p_https2 = alloc_free_ports(4)
    key_file, cert_file = ensure_tls_cert(wpt_root)

    raw_cfg = {
        "browser_host": "localhost",
        "alternate_hosts": {"alt": "127.0.0.1"},
        "doc_root": str(wpt_root),
        "server_host": "127.0.0.1",
        "ports": {
            "http": [p_http1, p_http2],
            "https": [p_https1, p_https2],
        },
        "check_subdomains": False,
        "ssl": {
            "type": "pregenerated",
            "pregenerated": {
                "host_key_path": str(key_file),
                "host_cert_path": str(cert_file),
            },
        },
    }

    @wpt_handlers.handler
    def serve_testharnessreport(request, response):
        response.headers.set(b"Content-Type", b"application/javascript; charset=utf-8")
        response.headers.set(b"Cache-Control", b"no-store")
        return TESTHARNESSREPORT_JS

    @wpt_handlers.handler
    def serve_testdriver_vendor(request, response):
        response.headers.set(b"Content-Type", b"application/javascript; charset=utf-8")
        response.headers.set(b"Cache-Control", b"no-store")
        return TESTDRIVER_VENDOR_JS

    custom_routes = [
        ("GET", "/resources/testharnessreport.js", serve_testharnessreport),
        ("GET", "/resources/testdriver-vendor.js", serve_testdriver_vendor),
    ] + list(wpt_routes.routes)

    with wpt_config.ConfigBuilder(logger, **raw_cfg) as cfg:
        started_servers = []
        for scheme, ports in (("http", [p_http1, p_http2]), ("https", [p_https1, p_https2])):
            for port in ports:
                httpd = wpt_server.WebTestHttpd(
                    host="127.0.0.1",
                    port=port,
                    doc_root=str(wpt_root),
                    routes=custom_routes,
                    config=cfg,
                    use_ssl=(scheme == "https"),
                    key_file=str(key_file) if scheme == "https" else None,
                    certificate=str(cert_file) if scheme == "https" else None,
                )
                httpd.start(block=False)
                started_servers.append(httpd)

        info = {
            "status": "ready",
            "backend": "wptserve",
            "http_port": p_http1,
            "http_alt_port": p_http2,
            "https_port": p_https1,
            "https_alt_port": p_https2,
            "wpt_root": str(wpt_root),
        }
        sys.stdout.write(json.dumps(info) + "\n")
        sys.stdout.flush()

        stop = False

        def handle_sig(_signum, _frame):
            nonlocal stop
            stop = True

        signal.signal(signal.SIGTERM, handle_sig)
        signal.signal(signal.SIGINT, handle_sig)

        try:
            while not stop:
                time.sleep(0.2)
        finally:
            for httpd in started_servers:
                try:
                    httpd.stop()
                except Exception:
                    pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
