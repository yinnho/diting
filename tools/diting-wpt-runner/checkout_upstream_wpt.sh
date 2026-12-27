#!/usr/bin/env bash
# Sparse-checkout official upstream web-platform-tests (WPT) core suites + wptserve
# for Diting's standalone CDP WPT runner (`tools/diting-wpt-runner`).
set -euo pipefail

TARGET_DIR="${1:-/tmp/web-platform-tests}"
WPT_REPO_URL="${WPT_REPO_URL:-https://github.com/web-platform-tests/wpt.git}"

echo "[diting-wpt] Target directory: ${TARGET_DIR}"
if [ ! -d "${TARGET_DIR}/.git" ]; then
  git clone --depth 1 --filter=blob:none --sparse "${WPT_REPO_URL}" "${TARGET_DIR}"
fi

cd "${TARGET_DIR}"
# Git sparse-checkout defaults to --cone mode, which automatically materializes
# root files (`wpt`) and immediate files inside parent dirs (`tools/__init__.py`,
# `tools/localpaths.py`) when subdirectories are listed; pass directories only.
git sparse-checkout set \
  resources \
  common \
  interfaces \
  images \
  fonts \
  media \
  fetch/connection-pool/resources \
  worklets/resources \
  security/resources \
  css/support \
  css/css-fonts/support \
  html/resources \
  html/semantics/resources \
  html/semantics/popovers/resources \
  html/browsers/browsing-the-web/remote-context-helper/resources \
  html/browsers/browsing-the-web/back-forward-cache/resources \
  html/anonymous-iframe/resources \
  html/cross-origin-embedder-policy/credentialless/resources \
  close-watcher/resources \
  editing/include \
  reporting/resources \
  storage/buckets/resources \
  service-workers/service-worker/resources \
  pointerevents \
  tools/wptserve \
  tools/wptrunner \
  tools/serve \
  tools/manifest \
  tools/gitignore \
  tools/metadata \
  tools/wpt \
  tools/certs \
  tools/third_party/pdf_js \
  tools/third_party/six \
  tools/third_party/h2 \
  tools/third_party/hyperframe \
  tools/third_party/hpack \
  tools/third_party/pywebsocket3 \
  tools/third_party/websockets \
  tools/third_party/html5lib \
  tools/third_party/webencodings \
  tools/third_party/atomicwrites \
  dom \
  domparsing \
  domxpath \
  selection \
  url \
  urlpattern \
  encoding \
  compression \
  console \
  fetch/api \
  fetch/data-urls \
  xhr \
  streams \
  websockets \
  webmessaging \
  eventsource \
  cors \
  html/semantics/forms \
  html/semantics/scripting-1 \
  html/semantics/tabular-data \
  html/semantics/interactive-elements \
  html/dom \
  html/webappapis/atob \
  html/webappapis/microtask-queuing \
  html/webappapis/structured-clone \
  html/webappapis/timers \
  webstorage \
  IndexedDB \
  FileAPI \
  cookies \
  cookiestore/resources \
  html/semantics/embedded-content/the-img-element/resources \
  loading/resources \
  css/cssom \
  css/cssom-view \
  css/selectors \
  css/css-variables \
  css/css-properties-values-api \
  intersection-observer \
  resize-observer \
  WebCryptoAPI \
  workers \
  hr-time \
  user-timing \
  performance-timeline \
  resource-timing \
  trusted-types \
  subresource-integrity \
  content-security-policy \
  webmcp

echo "[diting-wpt] Ready at commit $(git rev-parse HEAD) ($(git log -1 --format=%ci))"
du -sh "${TARGET_DIR}"
