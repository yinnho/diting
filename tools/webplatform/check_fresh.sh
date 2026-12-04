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
# window_order.js follows the persona major: its truth is winorder-truth-<major>.json, so a bump that forgot to
# recapture the window own-name order fails here (missing file) instead of silently keeping the old order (#28:
# the 145 order hid every 146..157 interface as engine-internal - FontFaceSet at 11, requestResize non-enumerable).
MAJ=$(sed -n 's/^major *= *\([0-9]*\).*/\1/p' crates/diting_env/chrome-target.toml)
WINORDER=$WP/chrome/winorder-truth-$MAJ.json

if [ "${1:-}" = "--update" ]; then
  python3 $WP/gen/gen_globals_surface.py
  python3 $WP/gen/gen_canvas_face.py
  python3 $WP/gen/gen_window_order.py "$WINORDER"
  python3 $WP/gen/gen_iface.py $WP/spec/storage.json crates/diting_js/js/platform/gen/storage.gen.js gen/storage
  python3 $WP/gen/gen_iface.py $WP/spec/css-typed-om.json crates/diting_js/js/platform/gen/cssunit.gen.js gen/cssunit $WP/chrome/cssunit-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/css-keyword.json crates/diting_js/js/platform/gen/csskeyword.gen.js gen/csskeyword $WP/chrome/csskeyword-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/input-device.json crates/diting_js/js/platform/gen/inputdevice.gen.js gen/inputdevice $WP/chrome/inputdevice-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/textformat.json crates/diting_js/js/platform/gen/textformat.gen.js gen/textformat $WP/chrome/textformat-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/webrtc-ice.json crates/diting_js/js/platform/gen/rtcice.gen.js gen/rtcice $WP/chrome/rtcicecandidate-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/xpath-eval.json crates/diting_js/js/platform/gen/xpath.gen.js gen/xpath $WP/chrome/xpath-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/css-animations.json crates/diting_js/js/platform/gen/animationevent.gen.js gen/animationevent
  python3 $WP/gen/gen_iface.py $WP/spec/hashchange.json crates/diting_js/js/platform/gen/hashchange.gen.js gen/hashchange
  python3 $WP/gen/gen_iface.py $WP/spec/css-transitions.json crates/diting_js/js/platform/gen/transitionevent.gen.js gen/transitionevent
  python3 $WP/gen/gen_iface.py $WP/spec/css-contain.json crates/diting_js/js/platform/gen/contentvisibilityevent.gen.js gen/contentvisibilityevent
  python3 $WP/gen/gen_iface.py $WP/spec/xhr.json crates/diting_js/js/platform/gen/progressevent.gen.js gen/progressevent
  python3 $WP/gen/gen_iface.py $WP/spec/cssom-view.json crates/diting_js/js/platform/gen/mediaquerylistevent.gen.js gen/mediaquerylistevent
  python3 $WP/gen/gen_iface.py $WP/spec/page-transition.json crates/diting_js/js/platform/gen/pagetransitionevent.gen.js gen/pagetransitionevent
  python3 $WP/gen/gen_iface.py $WP/spec/character-bounds.json crates/diting_js/js/platform/gen/characterbounds.gen.js gen/characterbounds
  python3 $WP/gen/gen_iface.py $WP/spec/textupdate.json crates/diting_js/js/platform/gen/textupdate.gen.js gen/textupdate
  python3 $WP/gen/gen_iface.py $WP/spec/webvtt.json crates/diting_js/js/platform/gen/vttcue.gen.js gen/vttcue $WP/chrome/vttcue-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/speech-phrase.json crates/diting_js/js/platform/gen/phrase.gen.js gen/phrase $WP/chrome/phrase-truth-157.json
  python3 $WP/gen/gen_iface.py $WP/spec/htmlelement.json crates/diting_js/js/platform/gen/htmlelement.gen.js gen/htmlelement $WP/chrome/htmlelement-truth-157.json patch-common
  python3 $WP/gen/gen_iface.py $WP/spec/htmlmedia.json crates/diting_js/js/platform/gen/htmlmedia.gen.js gen/htmlmedia $WP/chrome/htmlmedia-truth-157.json patch-media
  python3 $WP/gen/gen_iface.py $WP/spec/htmlmedia.json crates/diting_js/js/platform/gen/htmlreflect.gen.js gen/htmlreflect $WP/chrome/htmlreflect-truth-157.json patch-reflect
  python3 $WP/gen/gen_reflect_specs.py
  python3 $WP/gen/gen_webidl_rust.py
  python3 $WP/bundle.py
  (cd $WP/chrome && sha *.json > MANIFEST.sha256)
  echo "updated (font metrics regenerate separately: tools/webplatform/regen_font_metrics.sh)"; exit 0
fi

fail=0
# 1. truth files unchanged vs manifest (re-capturing is a deliberate --update)
(cd $WP/chrome && sha -c MANIFEST.sha256 >/dev/null) || { echo "FAIL: chrome truth differs from MANIFEST.sha256 (run --update if the recapture is deliberate)" >&2; fail=1; }
# 2. regenerate into a temp dir and diff against the checked-in artifacts
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
python3 $WP/gen/gen_globals_surface.py "$tmp" >/dev/null
python3 $WP/gen/gen_canvas_face.py "$tmp" >/dev/null
python3 $WP/gen/gen_window_order.py "$WINORDER" "$tmp/window_order.js" >/dev/null \
  || { echo "FAIL: $WINORDER missing or unreadable - recapture Object.getOwnPropertyNames(window) on Chrome $MAJ" >&2; fail=1; }
for f in global_surface.js canvas_face.js window_order.js; do
  if ! diff -q "$tmp/$f" "crates/diting_js/js/$f" >/dev/null; then
    echo "FAIL: crates/diting_js/js/$f is stale vs its generator" >&2; fail=1
  fi
done
# 3. IDL-generated module skeletons, then the module bundle built from them
python3 $WP/gen/gen_iface.py $WP/spec/storage.json "$tmp/storage.gen.js" gen/storage >/dev/null
diff -q "$tmp/storage.gen.js" crates/diting_js/js/platform/gen/storage.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/storage.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# 3a. the value-strategy modules (geometry, cssunit) carry their own truth
# files; cssunit is the issue #67 gen-family pilot (ctor conversion preamble).
gen_value() { # <spec> <name> <truth>
  python3 $WP/gen/gen_iface.py "$WP/spec/$1" "$tmp/$2.gen.js" "gen/$2" "$WP/chrome/$3" >/dev/null
  diff -q "$tmp/$2.gen.js" "crates/diting_js/js/platform/gen/$2.gen.js" >/dev/null \
    || { echo "FAIL: crates/diting_js/js/platform/gen/$2.gen.js is stale vs gen_iface.py" >&2; fail=1; }
}
# geometry is native (crates/diting_runtime/src/native/): the truth file stays
# (native_matrix.rs diffs against it) but no JS is generated from the spec.
gen_value css-typed-om.json cssunit cssunit-truth-157.json
# CSSKeywordValue: one USVString. Keyword parse() constructs it.
gen_value css-keyword.json csskeyword csskeyword-truth-157.json
# InputDeviceCapabilities: length 0 and firesTouchEvents. The dictionary stays in the impl.
gen_value input-device.json inputdevice inputdevice-truth-157.json
# TextFormat: length 0 and four readonly getters. Enum and unsigned long stay in the impl.
gen_value textformat.json textformat textformat-truth-157.json
# RTCIceCandidate: length 0 and the parsed candidate fields. Dictionary and parse stay in the impl.
gen_value webrtc-ice.json rtcice rtcicecandidate-truth-157.json
# XPathEvaluator: length 0 and the three mixin operations. Evaluation stays in the impl.
gen_value xpath-eval.json xpath xpath-truth-157.json
# vttcue: the #67 marginal-cost family, generated with no generator change.
gen_value webvtt.json vttcue vttcue-truth-157.json
# SpeechRecognitionPhrase: simple DOMString ctor; float boost stays in the impl.
gen_value speech-phrase.json phrase phrase-truth-157.json
python3 $WP/gen/gen_iface.py $WP/spec/css-animations.json "$tmp/animationevent.gen.js" gen/animationevent >/dev/null
diff -q "$tmp/animationevent.gen.js" crates/diting_js/js/platform/gen/animationevent.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/animationevent.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# HashChangeEvent: two USVString dictionary fields. The mkEvent face left domsmall.
python3 $WP/gen/gen_iface.py $WP/spec/hashchange.json "$tmp/hashchange.gen.js" gen/hashchange >/dev/null
diff -q "$tmp/hashchange.gen.js" crates/diting_js/js/platform/gen/hashchange.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/hashchange.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# TransitionEvent: CSSOMString / double / CSSOMString. The class left event_classes.js.
python3 $WP/gen/gen_iface.py $WP/spec/css-transitions.json "$tmp/transitionevent.gen.js" gen/transitionevent >/dev/null
diff -q "$tmp/transitionevent.gen.js" crates/diting_js/js/platform/gen/transitionevent.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/transitionevent.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# ContentVisibilityAutoStateChangeEvent: one boolean. The class left event_classes.js.
python3 $WP/gen/gen_iface.py $WP/spec/css-contain.json "$tmp/contentvisibilityevent.gen.js" gen/contentvisibilityevent >/dev/null
diff -q "$tmp/contentvisibilityevent.gen.js" crates/diting_js/js/platform/gen/contentvisibilityevent.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/contentvisibilityevent.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# ProgressEvent: boolean plus two doubles. The class left event_classes.js.
python3 $WP/gen/gen_iface.py $WP/spec/xhr.json "$tmp/progressevent.gen.js" gen/progressevent >/dev/null
diff -q "$tmp/progressevent.gen.js" crates/diting_js/js/platform/gen/progressevent.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/progressevent.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# MediaQueryListEvent: CSSOMString media plus boolean matches. Replaces the throw stub.
python3 $WP/gen/gen_iface.py $WP/spec/cssom-view.json "$tmp/mediaquerylistevent.gen.js" gen/mediaquerylistevent >/dev/null
diff -q "$tmp/mediaquerylistevent.gen.js" crates/diting_js/js/platform/gen/mediaquerylistevent.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/mediaquerylistevent.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# PageTransitionEvent: one boolean. Replaces the throw stub.
python3 $WP/gen/gen_iface.py $WP/spec/page-transition.json "$tmp/pagetransitionevent.gen.js" gen/pagetransitionevent >/dev/null
diff -q "$tmp/pagetransitionevent.gen.js" crates/diting_js/js/platform/gen/pagetransitionevent.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/pagetransitionevent.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# CharacterBoundsUpdateEvent: two unsigned longs. The mkEvent face left editcontext.
python3 $WP/gen/gen_iface.py $WP/spec/character-bounds.json "$tmp/characterbounds.gen.js" gen/characterbounds >/dev/null
diff -q "$tmp/characterbounds.gen.js" crates/diting_js/js/platform/gen/characterbounds.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/characterbounds.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# TextUpdateEvent: DOMString plus four unsigned longs. The mkEvent face left editcontext.
python3 $WP/gen/gen_iface.py $WP/spec/textupdate.json "$tmp/textupdate.gen.js" gen/textupdate >/dev/null
diff -q "$tmp/textupdate.gen.js" crates/diting_js/js/platform/gen/textupdate.gen.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform/gen/textupdate.gen.js is stale vs gen_iface.py" >&2; fail=1; }
# 3b. the patch-strategy modules (HTMLElement common layer, media/image family,
# HTML reflect family) are measured-truth products too: regenerate and diff
gen_patch() { # <spec> <name> <truth> <strategy>
  python3 $WP/gen/gen_iface.py "$WP/spec/$1" "$tmp/$2.gen.js" "gen/$2" "$WP/chrome/$3" "$4" >/dev/null
  diff -q "$tmp/$2.gen.js" "crates/diting_js/js/platform/gen/$2.gen.js" >/dev/null \
    || { echo "FAIL: crates/diting_js/js/platform/gen/$2.gen.js is stale vs gen_iface.py ($4)" >&2; fail=1; }
}
gen_patch htmlelement.json htmlelement htmlelement-truth-157.json patch-common
gen_patch htmlmedia.json htmlmedia htmlmedia-truth-157.json patch-media
gen_patch htmlmedia.json htmlreflect htmlreflect-truth-157.json patch-reflect
# the native reflector table consumes the same generated file — both arms of
# the htmlreflect migration must regenerate from the same measured truth
python3 $WP/gen/gen_reflect_specs.py "$tmp/reflect_table.rs" >/dev/null
diff -q "$tmp/reflect_table.rs" crates/diting_runtime/src/native/reflect_table.rs >/dev/null \
  || { echo "FAIL: crates/diting_runtime/src/native/reflect_table.rs is stale vs gen_reflect_specs.py" >&2; fail=1; }
python3 $WP/gen/gen_webidl_rust.py "$tmp/tables_gen.rs" >/dev/null
diff -q "$tmp/tables_gen.rs" crates/diting_js/src/webapi/tables_gen.rs >/dev/null \
  || { echo "FAIL: crates/diting_js/src/webapi/tables_gen.rs is stale vs gen_webidl_rust.py" >&2; fail=1; }
python3 $WP/bundle.py "$tmp/platform_bundle.js" >/dev/null
diff -q "$tmp/platform_bundle.js" crates/diting_js/js/platform_bundle.js >/dev/null \
  || { echo "FAIL: crates/diting_js/js/platform_bundle.js is stale vs bundle.py" >&2; fail=1; }
# 3c. font metrics artifact v2 is validated structurally here. Full truth
# regeneration is the separate font-truth lane because the 145 corpus lives in
# diting-webplatform-truth, not in ordinary source checkouts.
python3 $WP/check_font_artifact.py >/dev/null \
  || { python3 $WP/check_font_artifact.py >&2; fail=1; }
# 4. every Chrome full version we can claim really shipped; all layers follow the one target
python3 tools/apply_chrome_target.py --check >/dev/null && python3 tools/check_coherence.py >/dev/null || { python3 tools/check_coherence.py >&2; fail=1; }
python3 $WP/check_versions.py >/dev/null || { python3 $WP/check_versions.py >&2; fail=1; }
[ "$fail" = 0 ] && echo "webplatform generated files fresh (8 artifacts, $(ls $WP/chrome/*.json | wc -l | tr -d ' ') truth files)"
exit $fail
