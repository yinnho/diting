//! 测试共享底座：runtime 构造器与跨域锁。桶文件经 `use super::common::…` 引用。
use super::super::*;
use diting_dom::parse_html;

pub(super) fn setup_runtime(html: &str) -> JsRuntime {
    let dom = parse_html(html);
    let rt = JsRuntime::new();
    rt.set_dom(dom);
    rt.set_url("http://example.com/test");
    rt.set_title("Test Page");
    rt
}

/// Test-only helper: temporarily expose selected private `diting#g:*` realm
/// hooks onto `globalThis` for unit tests that exercise internal hooks from JS.
pub(super) fn expose_priv_hooks(rt: &mut JsRuntime, pairs: &[(&str, &[u8])]) {
    rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        for &(js_name, priv_key) in pairs {
            if let (Some(k), Some(v)) = (
                v8::String::new(scope, js_name),
                diting_webidl::global_priv_get(scope, g, priv_key),
            ) {
                let _ = g.set(scope, k.into(), v);
            }
        }
    });
}

/// Test-only helper: bind read/write accessors on `globalThis.<js_name>` backed
/// by `v8::Private` `priv_key`, so unit tests can spy on internal Rust-to-Rust
/// hooks without keeping them exposed on `globalThis` in production.
pub(super) fn expose_priv_hooks_rw(rt: &mut JsRuntime, pairs: &[(&str, &[u8])]) {
    rt.runtime.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        for &(js_name, priv_key) in pairs {
            let Some(k) = v8::String::new(scope, js_name) else {
                continue;
            };
            let Some(pk_v) =
                v8::String::new_from_one_byte(scope, priv_key, v8::NewStringType::Normal)
            else {
                continue;
            };
            let getter = v8::Function::builder(
                |scope: &mut v8::PinScope,
                 args: v8::FunctionCallbackArguments,
                 mut rv: v8::ReturnValue| {
                    let g = scope.get_current_context().global(scope);
                    let key = args.data().to_rust_string_lossy(scope);
                    if let Some(v) = diting_webidl::global_priv_get(scope, g, key.as_bytes()) {
                        rv.set(v);
                    }
                },
            )
            .data(pk_v.into())
            .build(scope);
            let setter = v8::Function::builder(
                |scope: &mut v8::PinScope,
                 args: v8::FunctionCallbackArguments,
                 _rv: v8::ReturnValue| {
                    let g = scope.get_current_context().global(scope);
                    let key = args.data().to_rust_string_lossy(scope);
                    diting_webidl::global_priv_set(scope, g, key.as_bytes(), args.get(0));
                },
            )
            .data(pk_v.into())
            .build(scope);
            if let (Some(gf), Some(sf)) = (getter, setter) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                desc.set_enumerable(false);
                desc.set_configurable(true);
                let _ = g.define_property(scope, k.into(), &desc);
            }
        }
    });
}

pub(super) fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub(super) fn setup_runtime_with_cookies(
    html: &str,
) -> (JsRuntime, std::sync::Arc<diting_net::CookieJar>) {
    let dom = diting_dom::parse_html(html);
    let jar = std::sync::Arc::new(diting_net::CookieJar::new());
    let rt = JsRuntime::new();
    rt.set_dom(dom);
    rt.set_url("http://example.com/test");
    rt.set_title("Test Page");
    rt.set_cookie_jar(jar.clone());
    (rt, jar)
}

// localStorage persistence (obscura#629 class): writes flush (debounced)
// to one JSON file per origin, and a fresh realm — the process-restart
// equivalent — reads them back. sessionStorage stays memory-only: its
// per-tab lifetime is the spec'd behavior, and nothing it holds may
// reach the disk.
pub(super) static STORAGE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
