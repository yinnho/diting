//! Snapshot roundtrip pin for native `dom_wrapper` allocators.
//! Own test binary because snapshot creation is a whole-isolate exclusive op.

use diting_runtime::vm::Vm;
use std::sync::Mutex;

static ISOLATE_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn native_dom_allocator_survives_snapshot_roundtrip() {
    let _g = ISOLATE_LOCK.lock().unwrap();
    diting_webidl::init_runtime();
    let hooks: &[(&str, diting_runtime::SnapshotHook)] = &[("hook.js", |scope, global| {
        let k = diting_runtime::v8::String::new(scope, "FakeDiv").unwrap();
        let pk = diting_runtime::v8::String::new(scope, "prototype").unwrap();
        let ctor = global
            .get(scope, k.into())
            .and_then(|v| diting_runtime::v8::Local::<diting_runtime::v8::Object>::try_from(v).ok())
            .unwrap();
        let proto = ctor
            .get(scope, pk.into())
            .and_then(|v| diting_runtime::v8::Local::<diting_runtime::v8::Object>::try_from(v).ok())
            .unwrap();
        diting_webidl::dom_wrapper::attach_dom_allocator(scope, proto)
            .expect("attach_dom_allocator succeeds");
    })];
    let blob = diting_runtime::vm::create_snapshot_with_hooks(
        &[(
            "hook.js",
            "globalThis.FakeDiv = function FakeDiv() { throw new TypeError('Illegal constructor'); };",
        )],
        &[],
        hooks,
    );
    let blob: &'static [u8] = Box::leak(blob.into());
    let mut vm = Vm::from_snapshot(blob).unwrap();

    vm.with_scope(|scope| {
        let global = scope.get_current_context().global(scope);
        let k = diting_runtime::v8::String::new(scope, "FakeDiv").unwrap();
        let pk = diting_runtime::v8::String::new(scope, "prototype").unwrap();
        let ctor = global
            .get(scope, k.into())
            .and_then(|v| diting_runtime::v8::Local::<diting_runtime::v8::Object>::try_from(v).ok())
            .unwrap();
        let proto = ctor
            .get(scope, pk.into())
            .and_then(|v| diting_runtime::v8::Local::<diting_runtime::v8::Object>::try_from(v).ok())
            .unwrap();
        let el = diting_webidl::dom_wrapper::alloc_dom_node(
            scope,
            proto,
            42,
            diting_webidl::dom_wrapper::DOM_BRAND_ELEMENT
                | diting_webidl::dom_wrapper::DOM_BRAND_HTML,
        )
        .expect("alloc_dom_node succeeds after snapshot restore");
        assert_eq!(el.internal_field_count(), 2);
        assert_eq!(
            diting_webidl::dom_wrapper::dom_node_nid_unwrapped(scope, el),
            Some(42)
        );
        assert_eq!(
            diting_webidl::dom_wrapper::dom_node_brand_unwrapped(scope, el),
            Some(
                diting_webidl::dom_wrapper::DOM_BRAND_NODE
                    | diting_webidl::dom_wrapper::DOM_BRAND_ELEMENT
                    | diting_webidl::dom_wrapper::DOM_BRAND_HTML
            )
        );
        let ek = diting_runtime::v8::String::new(scope, "el").unwrap();
        global.set(scope, ek.into(), el.into());
    });
    assert_eq!(vm.eval_string("el instanceof FakeDiv").unwrap(), "true");
    assert_eq!(vm.eval_string("String(el._nid)").unwrap(), "undefined");
    assert_eq!(vm.eval_string("'_nid' in el").unwrap(), "false");
    assert_eq!(
        vm.eval_string("JSON.stringify(Object.getOwnPropertyNames(el))")
            .unwrap(),
        "[]"
    );
    assert_eq!(
        vm.eval_string("Object.prototype.hasOwnProperty.call(el, '_nid')")
            .unwrap(),
        "false"
    );
}
