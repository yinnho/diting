#!/usr/bin/env python3
"""Launch official upstream wptserve on ephemeral localhost ports for diting-wpt-runner.

Injects /resources/testharnessreport.js and /resources/testdriver-vendor.js in memory
so the upstream web-platform-tests checkout stays 100% unmodified and requires no
/etc/hosts changes.
"""
from __future__ import annotations

import argparse
import json
import signal
import socket
import sys
import time
from pathlib import Path

TESTHARNESSREPORT_JS = b"""(function (global) {
  "use strict";

  if (typeof global.generate_tests !== "function" && typeof global.test === "function") {
    global.generate_tests = function generate_tests(func, args, properties) {
      const isArray = Array.isArray(properties);
      Array.prototype.forEach.call(args, function (x, i) {
        global.test(
          function () {
            func.apply(this, x.slice(1));
          },
          x[0],
          isArray ? properties[i] : properties
        );
      });
    };
  }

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


def load_testdriver_vendor_js() -> bytes:
    vendor_path = Path(__file__).resolve().parent / "testdriver-vendor.js"
    if vendor_path.is_file():
        return vendor_path.read_bytes()
    return b"(function(g){g.test_driver_internal=g.test_driver_internal||{};g.test_driver_internal.in_automation=true;})(typeof window!=='undefined'?window:globalThis);\n"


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


def check_h2_support(wpt_server) -> tuple[bool, str]:
    try:
        import h2  # type: ignore  # noqa: F401
        import hpack  # type: ignore  # noqa: F401
        import hyperframe  # type: ignore  # noqa: F401
    except Exception as exc:
        return False, f"python h2 stack unavailable: {exc}"

    if not hasattr(wpt_server, "Http2WebTestRequestHandler"):
        return False, "wptserve.server.Http2WebTestRequestHandler unavailable"

    try:
        from wptserve.utils import http2_compatible  # type: ignore

        if not http2_compatible():
            return False, "OpenSSL environment reports http2_compatible() == False"
    except Exception as exc:
        return False, f"http2_compatible check failed: {exc}"

    return True, "ok"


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

    sys.path.insert(0, str(wpt_root))
    sys.path.insert(0, str(tools_dir))
    try:
        import localpaths  # type: ignore  # noqa: F401
    except Exception:
        pass
    sys.path.insert(0, str(wptserve_dir))
    for tp in (
        "six",
        "h2",
        "hyperframe",
        "hpack",
        "pywebsocket3",
        "websockets",
        "html5lib",
        "webencodings",
        "atomicwrites",
    ):
        p = tools_dir / "third_party" / tp
        if p.is_dir():
            sys.path.insert(0, str(p))
            src_p = p / "src"
            if src_p.is_dir():
                sys.path.insert(0, str(src_p))

    import inspect
    import logging
    from wptserve import config as wpt_config  # type: ignore
    from wptserve import handlers as wpt_handlers  # type: ignore
    from wptserve import routes as wpt_routes  # type: ignore
    from wptserve import server as wpt_server  # type: ignore
    from wptserve import stash as wpt_stash  # type: ignore

    wpt_serve = None
    try:
        from serve import serve as wpt_serve  # type: ignore
    except Exception:
        wpt_serve = None

    logger = logging.getLogger("diting-wptserve")
    logger.setLevel(logging.ERROR)
    if not logger.handlers:
        logger.addHandler(logging.NullHandler())

    testdriver_vendor_js = load_testdriver_vendor_js()
    p_http1, p_http2, p_https1, p_https2, p_h2, p_ws, p_wss = alloc_free_ports(7)
    key_file, cert_file = ensure_tls_cert(wpt_root)

    h2_supported, h2_reason = check_h2_support(wpt_server)
    if not h2_supported:
        sys.stderr.write(
            f"warning: HTTP/2 (h2) server disabled ({h2_reason}); falling back to HTTPS/1.1\n"
        )
    configured_h2_port = p_h2 if h2_supported else p_https1

    raw_cfg = {
        "browser_host": "localhost",
        "alternate_hosts": {"alt": "127.0.0.1"},
        "doc_root": str(wpt_root),
        "server_host": "127.0.0.1",
        "ports": {
            "http": [p_http1, p_http2],
            "http-local": [p_http1],
            "http-public": [p_http1],
            "https": [p_https1, p_https2],
            "https-local": [p_https1],
            "https-public": [p_https1],
            "h2": [configured_h2_port],
            "ws": [p_ws],
            "wss": [p_wss],
            "websocket-h3-https": [p_https1],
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
        return testdriver_vendor_js

    if wpt_serve is not None:
        rb = wpt_serve.RoutesBuilder()
        base_routes = list(rb.get_routes())
        rewrites = list(getattr(wpt_serve, "rewrites", []))
    else:
        base_routes = list(wpt_routes.routes)
        rewrites = []

    custom_routes = [
        ("GET", "/resources/testharnessreport.js", serve_testharnessreport),
        ("GET", "/resources/testdriver-vendor.js", serve_testdriver_vendor),
    ] + base_routes

    def start_httpd(httpd) -> None:
        sig = inspect.signature(httpd.start)
        if "block" in sig.parameters:
            httpd.start(block=False)
        else:
            httpd.start()

    subdomains = getattr(wpt_serve, "_subdomains", {"www", "www1", "www2"})
    not_subdomains = getattr(wpt_serve, "_not_subdomains", {"nonexistent"})
    ws_handlers_root = wpt_root / "websockets" / "handlers"

    with wpt_stash.StashServer():
        with wpt_config.ConfigBuilder(
            logger,
            subdomains=subdomains,
            not_subdomains=not_subdomains,
            **raw_cfg,
        ) as cfg:
            started_servers = []
            for scheme, ports in (("http", [p_http1, p_http2]), ("https", [p_https1, p_https2])):
                for port in ports:
                    httpd = wpt_server.WebTestHttpd(
                        host="127.0.0.1",
                        port=port,
                        doc_root=str(wpt_root),
                        routes=custom_routes,
                        rewrites=rewrites,
                        config=cfg,
                        use_ssl=(scheme == "https"),
                        key_file=str(key_file) if scheme == "https" else None,
                        certificate=str(cert_file) if scheme == "https" else None,
                    )
                    start_httpd(httpd)
                    started_servers.append(httpd)

            active_h2_port: int | None = None
            if h2_supported:
                try:
                    h2_kwargs = {
                        "host": "127.0.0.1",
                        "port": p_h2,
                        "handler_cls": wpt_server.Http2WebTestRequestHandler,
                        "doc_root": str(wpt_root),
                        "routes": custom_routes,
                        "rewrites": rewrites,
                        "config": cfg,
                        "use_ssl": True,
                        "key_file": str(key_file),
                        "certificate": str(cert_file),
                        "http2": True,
                    }
                    init_params = inspect.signature(wpt_server.WebTestHttpd.__init__).parameters
                    if "ws_doc_root" in init_params and ws_handlers_root.is_dir():
                        h2_kwargs["ws_doc_root"] = str(ws_handlers_root)
                    h2_httpd = wpt_server.WebTestHttpd(**h2_kwargs)
                    start_httpd(h2_httpd)
                    started_servers.append(h2_httpd)
                    active_h2_port = p_h2
                except Exception as exc:
                    sys.stderr.write(
                        f"warning: HTTP/2 (h2) server failed to start ({exc}); continuing without h2\n"
                    )
                    active_h2_port = None

            if wpt_serve is not None and ws_handlers_root.is_dir():
                try:
                    ws_daemon = wpt_serve.WebSocketDaemon(
                        "127.0.0.1",
                        str(p_ws),
                        str(wpt_root),
                        str(ws_handlers_root),
                        True,
                        ssl_config=None,
                    )
                    ws_daemon.start()
                    started_servers.append(ws_daemon)
                    wss_daemon = wpt_serve.WebSocketDaemon(
                        "127.0.0.1",
                        str(p_wss),
                        str(wpt_root),
                        str(ws_handlers_root),
                        True,
                        ssl_config={
                            "key_path": str(key_file),
                            "cert_path": str(cert_file),
                        },
                    )
                    wss_daemon.start()
                    started_servers.append(wss_daemon)
                except Exception as exc:
                    sys.stderr.write(f"warning: websocket daemon disabled: {exc}\n")

            info = {
                "status": "ready",
                "backend": "wptserve",
                "http_port": p_http1,
                "http_alt_port": p_http2,
                "https_port": p_https1,
                "https_alt_port": p_https2,
                "h2_port": active_h2_port,
                "ws_port": p_ws,
                "wss_port": p_wss,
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
