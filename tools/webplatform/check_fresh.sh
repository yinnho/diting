#!/usr/bin/env bash
# Freshness gate (JS-PLATFORM-ARCH §3.5/M0): the checked-in generated JS must be
# exactly what the checked-in generators produce from the checked-in Chrome
# truth, and the truth files must not have been edited silently.
#   tools/webplatform/check_fresh.sh           # verify
#   tools/webplatform/check_fresh.sh --update  # regenerate artifacts + manifest
set -euo pipefail
cd "$(dirname "$0")/../.."
WP=tools/webplatform
sha() { if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$@"; else sha256sum "$@"; fi; }
# window_order follows the persona major: its truth is winorder-truth-<major>.json, so a bump that forgot to
# recapture the window own-name order fails here (missing file) instead of silently keeping the old order (#28:
# the 145 order hid every 146..157 interface as engine-internal - FontFaceSet at 11, requestResize non-enumerable).
MAJ=$(sed -n 's/^major *= *\([0-9]*\).*/\1/p' crates/diting_env/chrome-target.toml)
[ -f "$WP/chrome/winorder-truth-$MAJ.json" ] || { echo "FAIL: missing $WP/chrome/winorder-truth-$MAJ.json" >&2; exit 1; }

if [ "${1:-}" = "--update" ]; then
  python3 $WP/gen/gen_webidl_rust.py
  (cd $WP/chrome && sha *.json > MANIFEST.sha256)
  echo "updated (font metrics regenerate separately: tools/webplatform/regen_font_metrics.sh)"; exit 0
fi

fail=0
# 1. truth files unchanged vs manifest (re-capturing is a deliberate --update)
(cd $WP/chrome && sha -c MANIFEST.sha256 >/dev/null) || { echo "FAIL: chrome truth differs from MANIFEST.sha256 (run --update if the recapture is deliberate)" >&2; fail=1; }
# 2. Single Chrome 157 WebIDL Rust generator (Phase D1i complete: ZERO generated JS
# files remain; canvas_face, webgl_ext, and svg_filters live in extras_gen.rs).
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
python3 $WP/gen/gen_webidl_rust.py "$tmp/tables_gen.rs" >/dev/null
diff -q "$tmp/tables_gen.rs" crates/diting_webidl/src/webapi/tables_gen.rs >/dev/null \
  || { echo "FAIL: crates/diting_webidl/src/webapi/tables_gen.rs is stale vs gen_webidl_rust.py" >&2; fail=1; }
python3 $WP/gen/gen_webidl_rust.py --finalize "$tmp/finalize_gen.rs" >/dev/null
diff -q "$tmp/finalize_gen.rs" crates/diting_webidl/src/webapi/finalize_gen.rs >/dev/null \
  || { echo "FAIL: crates/diting_webidl/src/webapi/finalize_gen.rs is stale vs gen_webidl_rust.py" >&2; fail=1; }
python3 $WP/gen/gen_webidl_rust.py --reflect "$tmp/reflect_gen.rs" >/dev/null
diff -q "$tmp/reflect_gen.rs" crates/diting_webidl/src/webapi/reflect_gen.rs >/dev/null \
  || { echo "FAIL: crates/diting_webidl/src/webapi/reflect_gen.rs is stale vs gen_webidl_rust.py" >&2; fail=1; }
python3 $WP/gen/gen_webidl_rust.py --extras "$tmp/extras_gen.rs" >/dev/null
diff -q "$tmp/extras_gen.rs" crates/diting_webidl/src/webapi/extras_gen.rs >/dev/null \
  || { echo "FAIL: crates/diting_webidl/src/webapi/extras_gen.rs is stale vs gen_webidl_rust.py" >&2; fail=1; }
# 3c. font metrics artifact v2 is validated structurally here. Full truth
# regeneration is the separate font-truth lane because the 145 corpus lives in
# diting-webplatform-truth, not in ordinary source checkouts.
python3 $WP/check_font_artifact.py >/dev/null \
  || { python3 $WP/check_font_artifact.py >&2; fail=1; }
# 4. every Chrome full version we can claim really shipped; all layers follow the one target
python3 tools/apply_chrome_target.py --check >/dev/null && python3 tools/check_coherence.py >/dev/null || { python3 tools/check_coherence.py >&2; fail=1; }
python3 $WP/check_versions.py >/dev/null || { python3 $WP/check_versions.py >&2; fail=1; }
[ "$fail" = 0 ] && echo "webplatform generated files fresh (4 artifacts, $(ls $WP/chrome/*.json | wc -l | tr -d ' ') truth files)"
exit $fail
