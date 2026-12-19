//! Integration tests for the generic `diting_runtime::webidl` binding kernel.
//!
//! Own test binary because snapshot creation is a whole-isolate exclusive op.

use diting_runtime::state::OpState;
use diting_runtime::vm::{create_snapshot, Vm};
use diting_webidl::webidl::{
    attr_flags, convert, install_all, is_brand, read_handle, register_segment, with_op_state,
    write_handle, CtorKind, IfaceDesc, IfaceFlags, MemberDesc, MemberHandler, MemberKey,
    StubReturn, WebIdlRegistry, WellKnownSymbol, WindowEntry,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;
use v8::{FunctionCallbackArguments, Local, ReturnValue};

static LOCK: Mutex<()> = Mutex::new(());

const SEG_TEST: u8 = 2;

const BRAND_BASE: u16 = 500;
const BRAND_CHILD: u16 = 501;
const BRAND_GRAND: u16 = 502;
const BRAND_SIB: u16 = 503;
const BRAND_BIG: u16 = 504;

struct HostCounter {
    values: Vec<i32>,
}

fn ctor_handle(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    iface: &'static IfaceDesc,
    _rv: &mut ReturnValue<'_, v8::Value>,
) {
    let init = args.get(0).int32_value(scope).unwrap_or(0);
    let idx = with_op_state(scope, |st| {
        let mut st = st.borrow_mut();
        if let Some(c) = st.try_borrow_mut::<HostCounter>() {
            let id = c.values.len() as u32;
            c.values.push(init);
            id
        } else {
            0
        }
    })
    .unwrap_or(0);
    write_handle(scope, args.this(), iface.brand_id, idx);
}

fn get_val(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    iface: &'static IfaceDesc,
    _member: &'static MemberDesc,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    let Some(id) = read_handle(scope, this, iface.brand_id, iface.subtree_end) else {
        convert::illegal_invocation(scope);
        return;
    };
    let val = with_op_state(scope, |st| {
        let st = st.borrow();
        st.try_borrow::<HostCounter>()
            .and_then(|c| c.values.get(id as usize).copied())
            .unwrap_or(-1)
    })
    .unwrap_or(-1);
    rv.set(v8::Integer::new(scope, val).into());
}

fn set_val(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    value: Local<'_, v8::Value>,
    iface: &'static IfaceDesc,
    _member: &'static MemberDesc,
) {
    let Some(id) = read_handle(scope, this, iface.brand_id, iface.subtree_end) else {
        convert::illegal_invocation(scope);
        return;
    };
    let Some(n) = convert::long(scope, value, "Failed to set 'val'") else {
        return;
    };
    with_op_state(scope, |st| {
        let mut st = st.borrow_mut();
        if let Some(c) = st.try_borrow_mut::<HostCounter>() {
            if let Some(slot) = c.values.get_mut(id as usize) {
                *slot = n;
            }
        }
    });
}

fn method_conv_check(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    _iface: &'static IfaceDesc,
    _member: &'static MemberDesc,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    let p = "Failed to execute 'convCheck' on 'TestBase'";
    let Some(o) = convert::octet(scope, args.get(0), p) else {
        return;
    };
    let Some(s) = convert::short(scope, args.get(1), p) else {
        return;
    };
    let Some(bs) = convert::byte_string(scope, args.get(2), p) else {
        return;
    };
    let Some(ev) = convert::enum_str(scope, args.get(3), "Mode", &["fast", "safe"], p) else {
        return;
    };
    let Some(fl) = convert::float(scope, args.get(4), p) else {
        return;
    };
    let out = format!("{o}:{s}:{bs}:{ev}:{fl}");
    rv.set(v8::String::new(scope, &out).unwrap().into());
}

fn method_entries(
    scope: &mut v8::PinScope<'_, '_>,
    _args: &FunctionCallbackArguments<'_>,
    _iface: &'static IfaceDesc,
    _member: &'static MemberDesc,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    rv.set(v8::String::new(scope, "entries-called").unwrap().into());
}

// Build a 100-member mixed interface to prove we exceed the old 64-member limit
// and preserve exact Chrome interleaved order.
const fn big_member(i: u32, name: &'static str, kind: u8) -> MemberDesc {
    let handler = match kind {
        0 => MemberHandler::StubGetter(StubReturn::Zero),
        1 => MemberHandler::StubSync(StubReturn::True),
        _ => MemberHandler::ConstI32(i as i32),
    };
    let attrs = if kind == 2 {
        attr_flags::CONST
    } else {
        attr_flags::NONE
    };
    MemberDesc {
        iface_id: 4,
        key: MemberKey::Str(name),
        attrs,
        arity: if kind == 1 { 1 } else { 0 },
        handler,
    }
}

macro_rules! big_block {
    ($($idx:literal => ($name:literal, $kind:literal)),* $(,)?) => {
        &[
            // 0..4: TestBase.prototype
            MemberDesc {
                iface_id: 0,
                key: MemberKey::Str("val"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::NativeGet(get_val),
            },
            MemberDesc {
                iface_id: 0,
                key: MemberKey::Str("convCheck"),
                attrs: attr_flags::NONE,
                arity: 5,
                handler: MemberHandler::NativeMethod(method_conv_check),
            },
            MemberDesc {
                iface_id: 0,
                key: MemberKey::Str("asyncFalse"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::StubPromise(StubReturn::False),
            },
            MemberDesc {
                iface_id: 0,
                key: MemberKey::Str("asyncReject"),
                attrs: attr_flags::NONE,
                arity: 1,
                handler: MemberHandler::StubPromise(StubReturn::NotSupportedError),
            },
            // 4..5: TestBase statics
            MemberDesc {
                iface_id: 0,
                key: MemberKey::Str("isAvailable"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::StaticStubPromise(StubReturn::True),
            },
            // 5..7: TestChild.prototype
            MemberDesc {
                iface_id: 1,
                key: MemberKey::Str("val"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::NativeGetSet(get_val, set_val),
            },
            MemberDesc {
                iface_id: 1,
                key: MemberKey::Str("childOnly"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::StubSync(StubReturn::EmptyStr),
            },
            // 7..8: TestGrandChild.prototype
            MemberDesc {
                iface_id: 2,
                key: MemberKey::Str("grandOnly"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::StubSync(StubReturn::True),
            },
            // 8..9: TestSibling.prototype
            MemberDesc {
                iface_id: 3,
                key: MemberKey::Str("sibOnly"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::StubSync(StubReturn::False),
            },
            // 9..11: TestBig entries + Symbol.iterator alias (index 9 and 10)
            MemberDesc {
                iface_id: 4,
                key: MemberKey::Str("entries"),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::NativeMethod(method_entries),
            },
            MemberDesc {
                iface_id: 4,
                key: MemberKey::Symbol(WellKnownSymbol::Iterator),
                attrs: attr_flags::NONE,
                arity: 0,
                handler: MemberHandler::Alias(9),
            },
            // 11..91: 80 interleaved members (total 82 on TestBig > old 64 limit)
            $(big_member($idx, $name, $kind),)*
        ]
    };
}

const TEST_MEMBERS: &[MemberDesc] = big_block!(
    0 => ("m00", 0), 1 => ("m01", 1), 2 => ("m02", 2), 3 => ("m03", 0),
    4 => ("m04", 1), 5 => ("m05", 2), 6 => ("m06", 0), 7 => ("m07", 1),
    8 => ("m08", 2), 9 => ("m09", 0), 10 => ("m10", 1), 11 => ("m11", 2),
    12 => ("m12", 0), 13 => ("m13", 1), 14 => ("m14", 2), 15 => ("m15", 0),
    16 => ("m16", 1), 17 => ("m17", 2), 18 => ("m18", 0), 19 => ("m19", 1),
    20 => ("m20", 2), 21 => ("m21", 0), 22 => ("m22", 1), 23 => ("m23", 2),
    24 => ("m24", 0), 25 => ("m25", 1), 26 => ("m26", 2), 27 => ("m27", 0),
    28 => ("m28", 1), 29 => ("m29", 2), 30 => ("m30", 0), 31 => ("m31", 1),
    32 => ("m32", 2), 33 => ("m33", 0), 34 => ("m34", 1), 35 => ("m35", 2),
    36 => ("m36", 0), 37 => ("m37", 1), 38 => ("m38", 2), 39 => ("m39", 0),
    40 => ("m40", 1), 41 => ("m41", 2), 42 => ("m42", 0), 43 => ("m43", 1),
    44 => ("m44", 2), 45 => ("m45", 0), 46 => ("m46", 1), 47 => ("m47", 2),
    48 => ("m48", 0), 49 => ("m49", 1), 50 => ("m50", 2), 51 => ("m51", 0),
    52 => ("m52", 1), 53 => ("m53", 2), 54 => ("m54", 0), 55 => ("m55", 1),
    56 => ("m56", 2), 57 => ("m57", 0), 58 => ("m58", 1), 59 => ("m59", 2),
    60 => ("m60", 0), 61 => ("m61", 1), 62 => ("m62", 2), 63 => ("m63", 0),
    64 => ("m64", 1), 65 => ("m65", 2), 66 => ("m66", 0), 67 => ("m67", 1),
    68 => ("m68", 2), 69 => ("m69", 0), 70 => ("m70", 1), 71 => ("m71", 2),
    72 => ("m72", 0), 73 => ("m73", 1), 74 => ("m74", 2), 75 => ("m75", 0),
    76 => ("m76", 1), 77 => ("m77", 2), 78 => ("m78", 0), 79 => ("m79", 1),
);

const TEST_IFACES: &[IfaceDesc] = &[
    IfaceDesc {
        name: "TestBase",
        brand_id: BRAND_BASE,
        subtree_end: BRAND_GRAND,
        parent: None,
        ctor: CtorKind::Custom {
            arity: 0,
            func: ctor_handle,
        },
        internal_fields: 2,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (0, 4),
        static_members: (4, 1),
        aliases: &["WebKitTestBase"],
    },
    IfaceDesc {
        name: "TestChild",
        brand_id: BRAND_CHILD,
        subtree_end: BRAND_GRAND,
        parent: Some(0),
        ctor: CtorKind::Custom {
            arity: 0,
            func: ctor_handle,
        },
        internal_fields: 2,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (5, 2),
        static_members: (0, 0),
        aliases: &[],
    },
    IfaceDesc {
        name: "TestGrandChild",
        brand_id: BRAND_GRAND,
        subtree_end: BRAND_GRAND,
        parent: Some(1),
        ctor: CtorKind::Custom {
            arity: 0,
            func: ctor_handle,
        },
        internal_fields: 2,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (7, 1),
        static_members: (0, 0),
        aliases: &[],
    },
    IfaceDesc {
        name: "TestSibling",
        brand_id: BRAND_SIB,
        subtree_end: BRAND_SIB,
        parent: None,
        ctor: CtorKind::Illegal,
        internal_fields: 2,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (8, 1),
        static_members: (0, 0),
        aliases: &[],
    },
    IfaceDesc {
        name: "TestBig",
        brand_id: BRAND_BIG,
        subtree_end: BRAND_BIG,
        parent: None,
        ctor: CtorKind::Custom {
            arity: 0,
            func: ctor_handle,
        },
        internal_fields: 2,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (9, 82),
        static_members: (0, 0),
        aliases: &[],
    },
];

const TEST_WINDOW_ORDER: &[WindowEntry] = &[
    WindowEntry::Interface(4),
    WindowEntry::Interface(0),
    WindowEntry::Alias {
        name: "WebKitTestBase",
        iface_id: 0,
    },
    WindowEntry::Interface(1),
    WindowEntry::Interface(2),
    WindowEntry::Interface(3),
];

static TEST_REGISTRY: WebIdlRegistry = WebIdlRegistry {
    ifaces: TEST_IFACES,
    members: TEST_MEMBERS,
    window_order: TEST_WINDOW_ORDER,
};

fn setup_vm(from_snap: bool) -> Vm {
    diting_webidl::init_runtime();
    register_segment(SEG_TEST, &TEST_REGISTRY);
    let mut vm = if from_snap {
        let blob: &'static [u8] = Box::leak(create_snapshot(&[], &[]).into());
        Vm::from_snapshot(blob).unwrap()
    } else {
        Vm::new()
    };
    let mut op_state = OpState::new();
    op_state.put(HostCounter { values: Vec::new() });
    vm.set_op_state(Rc::new(RefCell::new(op_state)));
    vm
}

#[test]
fn webidl_kernel_brand_opstate_order_stubs_and_snapshot() {
    let _g = LOCK.lock().unwrap();
    for from_snap in [false, true] {
        let mut vm = setup_vm(from_snap);
        let out = vm
            .eval_string(
                r#"(() => {
                    const out = {};
                    // 1. Constructor alias identity + window_order
                    out.aliasSame = WebKitTestBase === TestBase;
                    let illegalCtorErr = '';
                    try { new TestSibling(); } catch (e) { illegalCtorErr = e.message; }
                    out.illegalCtor = illegalCtorErr;

                    // 2. OpState host-handle roundtrip + Euler-interval inheritance brand
                    const base = new TestBase(10);
                    const child = new TestChild(20);
                    const grand = new TestGrandChild(30);
                    out.vals = [base.val, child.val, grand.val];
                    child.val = 200;
                    grand.val = 300;
                    out.valsAfter = [base.val, child.val, grand.val];
                    out.grandChildOnly = grand.childOnly();
                    out.grandOwn = grand.grandOnly();

                    // 3. Anti-forgery: Object.setPrototypeOf cannot bypass V8 internal-field brand
                    const forged = new TestBase(99);
                    Object.setPrototypeOf(forged, TestChild.prototype);
                    let forgedErr = '';
                    try { forged.childOnly(); } catch (e) { forgedErr = e.message; }
                    out.forgedErr = forgedErr;

                    // 4. DOMRectReadOnly cannot invoke DOMRect writable setter
                    let rectRoSetErr = '';
                    try {
                        Object.getOwnPropertyDescriptor(DOMRect.prototype, 'x')
                            .set.call(new DOMRectReadOnly(1, 2, 3, 4), 9);
                    } catch (e) { rectRoSetErr = e.message; }
                    out.rectRoSetErr = rectRoSetErr;

                    // 5. >64 members exact interleaved order + Symbol.iterator alias identity
                    const big = new TestBig(0);
                    const names = Object.getOwnPropertyNames(TestBig.prototype);
                    out.bigCount = names.length; // entries + 80 mXX + constructor = 82
                    out.bigHead = names.slice(0, 6).join(',');
                    out.bigTail = names.slice(-4).join(',');
                    out.iterAlias = TestBig.prototype[Symbol.iterator] === TestBig.prototype.entries;
                    out.m79 = big.m79();
                    out.m77 = TestBig.prototype.m77;

                    // 6. Native toString + arity + WebIDL convert matrix
                    out.nativeToStr = Function.prototype.toString.call(TestBase.prototype.asyncFalse);
                    out.arity = TestBase.prototype.asyncReject.length;
                    out.conv = base.convCheck(260, -32770, 'ok', 'safe', 1.5);
                    let byteErr = '';
                    try { base.convCheck(1, 1, '中', 'safe', 1); } catch (e) { byteErr = e.message; }
                    out.byteErr = byteErr;

                    // 7. Native Promise stubs (instance & static)
                    const p1 = base.asyncFalse();
                    const p2 = base.asyncReject();
                    const p3 = TestBase.isAvailable();
                    out.isPromises = [p1 instanceof Promise, p2 instanceof Promise, p3 instanceof Promise];
                    globalThis.__res = {};
                    p1.then(v => { globalThis.__res.p1 = v; });
                    p2.catch(e => { globalThis.__res.p2 = e.name; });
                    p3.then(v => { globalThis.__res.p3 = v; });
                    return JSON.stringify(out);
                })()"#,
            )
            .expect("kernel script runs");
        let _ = vm.poll();
        let res_str = vm
            .eval_string("JSON.stringify(globalThis.__res)")
            .expect("res reads");

        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let r: serde_json::Value = serde_json::from_str(&res_str).unwrap();

        assert_eq!(v["aliasSame"], true, "snap={from_snap}");
        assert_eq!(v["illegalCtor"], "Illegal constructor", "snap={from_snap}");
        assert_eq!(v["vals"], serde_json::json!([10, 20, 30]));
        assert_eq!(v["valsAfter"], serde_json::json!([10, 200, 300]));
        assert_eq!(v["grandChildOnly"], "");
        assert_eq!(v["grandOwn"], true);
        assert_eq!(v["forgedErr"], "Illegal invocation");
        assert_eq!(v["rectRoSetErr"], "Illegal invocation");
        assert_eq!(v["bigCount"], 82);
        assert_eq!(v["bigHead"], "entries,m00,m01,m02,m03,m04");
        assert_eq!(v["bigTail"], "m77,m78,m79,constructor");
        assert_eq!(v["iterAlias"], true);
        assert_eq!(v["m79"], true);
        assert_eq!(v["m77"], 77);
        assert_eq!(v["nativeToStr"], "function asyncFalse() { [native code] }");
        assert_eq!(v["arity"], 1);
        assert_eq!(v["conv"], "4:32766:ok:safe:1.5");
        assert!(v["byteErr"].as_str().unwrap().contains("ISO-8859-1"));
        assert_eq!(v["isPromises"], serde_json::json!([true, true, true]));
        assert_eq!(r["p1"], false);
        assert_eq!(r["p2"], "NotSupportedError");
        assert_eq!(r["p3"], true);
    }
}

#[test]
fn webidl_kernel_multi_realm_isolation() {
    let _g = LOCK.lock().unwrap();
    let mut vm = setup_vm(false);
    let isolated = vm.with_isolate(|isolate| {
        v8::scope!(let scope, isolate);
        let ctx1 = v8::Context::new(scope, Default::default());
        let ctx2 = v8::Context::new(scope, Default::default());

        let (base1, inst1) = {
            let cs = &mut v8::ContextScope::new(scope, ctx1);
            let g1 = ctx1.global(cs);
            install_all(cs, g1);
            let k = v8::String::new(cs, "TestBase").unwrap();
            let ctor = Local::<v8::Function>::try_from(g1.get(cs, k.into()).unwrap()).unwrap();
            let inst = ctor.new_instance(cs, &[]).unwrap();
            assert!(is_brand(cs, inst, BRAND_BASE, BRAND_GRAND));
            (v8::Global::new(cs, ctor), v8::Global::new(cs, inst))
        };

        let base2 = {
            let cs = &mut v8::ContextScope::new(scope, ctx2);
            let g2 = ctx2.global(cs);
            install_all(cs, g2);
            let k = v8::String::new(cs, "TestBase").unwrap();
            let ctor = Local::<v8::Function>::try_from(g2.get(cs, k.into()).unwrap()).unwrap();
            v8::Global::new(cs, ctor)
        };

        let cs = &mut v8::ContextScope::new(scope, ctx1);
        let b1 = v8::Local::new(cs, &base1);
        let b2 = v8::Local::new(cs, &base2);
        let i1 = v8::Local::new(cs, &inst1);
        // Different constructor objects across realms, and realm1 instance is NOT instanceof realm2 constructor.
        !b1.strict_equals(b2.into()) && i1.instance_of(cs, b2.into()) == Some(false)
    });
    assert!(
        isolated,
        "two realms must have isolated constructors/prototypes"
    );
}
