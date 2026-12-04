//! Native WebIDL media & WebRTC value families (`RTCIceCandidate`, `VTTCue`) (Phase C2).

use super::convert::{
    boolean, dom_string, double, fail, illegal_invocation, throw_dom_exception,
    unrestricted_double, unsigned_short,
};
use super::finalize::ObjHelpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, define_method_on, define_wm_getter, parse_optional_dict, push_hide_list,
    require_args, require_new, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn media_rtc_external_refs() -> [RawCb; 6] {
    [
        cb_rtcice_ctor,
        cb_rtcice_tojson,
        cb_vttcue_ctor,
        cb_vttcue_get,
        cb_vttcue_set,
        cb_vttcue_html,
    ]
}

// ---------------------------------------------------------------------------
// Group C2: RTCIceCandidate
// ---------------------------------------------------------------------------

struct ParsedIceCandidate {
    foundation: String,
    component: Option<&'static str>,
    priority: u64,
    address: String,
    protocol: &'static str,
    port: u32,
    cand_type: &'static str,
    tcp_type: Option<&'static str>,
    related_address: Option<String>,
    related_port: Option<u32>,
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn parse_u64_digits(s: &str) -> Option<u64> {
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() {
        Some(0)
    } else {
        trimmed.parse::<u64>().ok()
    }
}

fn parse_ice_candidate(raw: &str) -> Option<ParsedIceCandidate> {
    let mut s = raw.strip_prefix("a=").unwrap_or(raw);
    s = s
        .strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s);
    let rest = s.strip_prefix("candidate:")?;
    let t: Vec<&str> = rest.split(' ').collect();
    if t.len() < 8 {
        return None;
    }
    let [foundation, comp, transport, prio, addr, port, typ, cand_type] =
        [t[0], t[1], t[2], t[3], t[4], t[5], t[6], t[7]];
    if foundation.is_empty()
        || !is_ascii_digits(comp)
        || !is_ascii_digits(prio)
        || !is_ascii_digits(port)
    {
        return None;
    }
    let protocol = if transport.eq_ignore_ascii_case("udp") {
        "udp"
    } else if transport.eq_ignore_ascii_case("tcp") {
        "tcp"
    } else {
        return None;
    };
    let priority = parse_u64_digits(prio)?;
    let port_n = parse_u64_digits(port)?;
    if priority > 4_294_967_295 || port_n > 65_535 {
        return None;
    }
    let cand_type = match cand_type {
        "host" => "host",
        "srflx" => "srflx",
        "prflx" => "prflx",
        "relay" => "relay",
        _ => return None,
    };
    if addr.is_empty() || typ != "typ" {
        return None;
    }
    let component = match comp {
        "1" => Some("rtp"),
        "2" => Some("rtcp"),
        _ => None,
    };
    let address = if addr.contains(':') && !addr.starts_with('[') {
        format!("[{addr}]")
    } else {
        addr.to_string()
    };

    let mut tcp_type = None;
    let mut raddr: Option<&str> = None;
    let mut rport: Option<u32> = None;
    let mut i = 8;
    while i + 1 < t.len() {
        match t[i] {
            "raddr" => {
                raddr = Some(t[i + 1]);
                i += 1;
            }
            "rport" => {
                if !is_ascii_digits(t[i + 1]) {
                    return None;
                }
                let rp = parse_u64_digits(t[i + 1])?;
                if rp > 65_535 {
                    return None;
                }
                rport = Some(rp as u32);
                i += 1;
            }
            "tcptype" => {
                tcp_type = Some(match t[i + 1] {
                    "active" => "active",
                    "passive" => "passive",
                    "so" => "so",
                    _ => return None,
                });
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    let (related_address, related_port) = if raddr.is_some() || rport.is_some() {
        (
            Some(raddr.unwrap_or("").to_string()),
            Some(rport.unwrap_or(0)),
        )
    } else {
        (None, None)
    };
    Some(ParsedIceCandidate {
        foundation: foundation.to_string(),
        component,
        priority,
        address,
        protocol,
        port: port_n as u32,
        cand_type,
        tcp_type,
        related_address,
        related_port,
    })
}

const RTCICE_GETTERS: &[&str] = &[
    "candidate",
    "sdpMid",
    "sdpMLineIndex",
    "foundation",
    "component",
    "priority",
    "address",
    "protocol",
    "port",
    "type",
    "tcpType",
    "relatedAddress",
    "relatedPort",
    "usernameFragment",
    "relayProtocol",
    "url",
];

fn opt_str_val<'s>(scope: &mut v8::PinScope<'s, '_>, s: Option<&str>) -> Local<'s, v8::Value> {
    match s {
        Some(v) => v8::String::new(scope, v).unwrap().into(),
        None => v8::null(scope).into(),
    }
}

unsafe extern "C" fn cb_rtcice_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'RTCIceCandidate'";
    if !require_new(scope, &args, CTX) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(init_opt) = parse_optional_dict(scope, args.get(0), "RTCIceCandidateInit", CTX) else {
        return;
    };

    let mut candidate = String::new();
    let mut sdp_mline_index: Option<u16> = None;
    let mut sdp_mid: Option<String> = None;
    let mut username_fragment: Option<String> = None;

    if let Some(o) = init_opt {
        let kc = v8::String::new(scope, "candidate").unwrap();
        let Some(vc) = o.get(scope, kc.into()) else {
            return;
        };
        if !vc.is_undefined() {
            let p = format!(
                "{CTX}: Failed to read the 'candidate' property from 'RTCIceCandidateInit'"
            );
            let Some(s) = dom_string(scope, vc, &p) else {
                return;
            };
            candidate = s;
        }
        let km = v8::String::new(scope, "sdpMLineIndex").unwrap();
        let Some(vm) = o.get(scope, km.into()) else {
            return;
        };
        if !vm.is_undefined() && !vm.is_null() {
            let p = format!(
                "{CTX}: Failed to read the 'sdpMLineIndex' property from 'RTCIceCandidateInit'"
            );
            let Some(n) = unsigned_short(scope, vm, &p) else {
                return;
            };
            sdp_mline_index = Some(n);
        }
        let kd = v8::String::new(scope, "sdpMid").unwrap();
        let Some(vd) = o.get(scope, kd.into()) else {
            return;
        };
        if !vd.is_undefined() && !vd.is_null() {
            let p =
                format!("{CTX}: Failed to read the 'sdpMid' property from 'RTCIceCandidateInit'");
            let Some(s) = dom_string(scope, vd, &p) else {
                return;
            };
            sdp_mid = Some(s);
        }
        let ku = v8::String::new(scope, "usernameFragment").unwrap();
        let Some(vu) = o.get(scope, ku.into()) else {
            return;
        };
        if !vu.is_undefined() && !vu.is_null() {
            let p = format!(
                "{CTX}: Failed to read the 'usernameFragment' property from 'RTCIceCandidateInit'"
            );
            let Some(s) = dom_string(scope, vu, &p) else {
                return;
            };
            username_fragment = Some(s);
        }
    }

    if sdp_mid.is_none() && sdp_mline_index.is_none() {
        fail(scope, "sdpMid and sdpMLineIndex are both null.", Some(CTX));
        return;
    }

    let parsed = parse_ice_candidate(&candidate);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let vals = v8::Array::new(scope, 16);
    let v_mid = opt_str_val(scope, sdp_mid.as_deref());
    let v_ufrag = opt_str_val(scope, username_fragment.as_deref());
    vals.set_index(scope, 0, v8::String::new(scope, &candidate).unwrap().into());
    vals.set_index(scope, 1, v_mid);
    vals.set_index(
        scope,
        2,
        sdp_mline_index
            .map(|n| v8::Integer::new(scope, i32::from(n)).into())
            .unwrap_or(null_v),
    );
    if let Some(p) = parsed {
        let v_comp = opt_str_val(scope, p.component);
        let v_tcp = opt_str_val(scope, p.tcp_type);
        let v_raddr = opt_str_val(scope, p.related_address.as_deref());
        vals.set_index(
            scope,
            3,
            v8::String::new(scope, &p.foundation).unwrap().into(),
        );
        vals.set_index(scope, 4, v_comp);
        vals.set_index(scope, 5, v8::Number::new(scope, p.priority as f64).into());
        vals.set_index(scope, 6, v8::String::new(scope, &p.address).unwrap().into());
        vals.set_index(scope, 7, v8::String::new(scope, p.protocol).unwrap().into());
        vals.set_index(
            scope,
            8,
            v8::Integer::new_from_unsigned(scope, p.port).into(),
        );
        vals.set_index(
            scope,
            9,
            v8::String::new(scope, p.cand_type).unwrap().into(),
        );
        vals.set_index(scope, 10, v_tcp);
        vals.set_index(scope, 11, v_raddr);
        vals.set_index(
            scope,
            12,
            p.related_port
                .map(|n| v8::Integer::new_from_unsigned(scope, n).into())
                .unwrap_or(null_v),
        );
    } else {
        for idx in 3..=12 {
            vals.set_index(scope, idx, null_v);
        }
    }
    vals.set_index(scope, 13, v_ufrag);
    vals.set_index(scope, 14, null_v); // relayProtocol
    vals.set_index(scope, 15, null_v); // url
    wm_set(scope, wm, args.this().into(), vals.into());
}

unsafe extern "C" fn cb_rtcice_tojson(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(vals) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let empty: Local<v8::Value> = v8::String::empty(scope).into();
    let cand = vals.get_index(scope, 0).unwrap_or(empty);
    let mid = vals.get_index(scope, 1).unwrap_or(empty);
    let mline = vals.get_index(scope, 2);
    let ufrag = vals.get_index(scope, 13).unwrap_or(empty);

    let out = v8::Object::new(scope);
    let kc = v8::String::new(scope, "candidate").unwrap();
    let kd = v8::String::new(scope, "sdpMid").unwrap();
    let km = v8::String::new(scope, "sdpMLineIndex").unwrap();
    let ku = v8::String::new(scope, "usernameFragment").unwrap();
    let _ = out.set(scope, kc.into(), cand);
    let _ = out.set(scope, kd.into(), if mid.is_null() { empty } else { mid });
    if let Some(m) = mline {
        if !m.is_null() && !m.is_undefined() {
            let _ = out.set(scope, km.into(), m);
        }
    }
    let _ = out.set(
        scope,
        ku.into(),
        if ufrag.is_null() { empty } else { ufrag },
    );
    rv.set(out.into());
}

// ---------------------------------------------------------------------------
// Group C3: VTTCue
// ---------------------------------------------------------------------------

const VTTCUE_PROPS: &[&str] = &[
    "vertical",
    "snapToLines",
    "line",
    "position",
    "size",
    "align",
    "text",
];
const VTT_VERTICAL: &[&str] = &["", "rl", "lr"];
const VTT_ALIGN: &[&str] = &["start", "center", "end", "left", "right"];

fn vtt_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

enum AutoOrDouble {
    Auto,
    Num(f64),
}

fn vtt_auto_or(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prop: &str,
) -> Option<AutoOrDouble> {
    let ctx = format!("Failed to set the '{prop}' property on 'VTTCue'");
    if v.is_string() || (v.is_object() && !v.is_function() && !v.is_null()) {
        if v.is_string() && v.to_rust_string_lossy(scope) == "auto" {
            return Some(AutoOrDouble::Auto);
        }
        let s = v.to_string(scope)?.to_rust_string_lossy(scope);
        fail(
            scope,
            &format!("The provided value '{s}' is not a valid enum value of type AutoKeyword."),
            Some(&ctx),
        );
        return None;
    }
    double(scope, v, &ctx).map(AutoOrDouble::Num)
}

fn vtt_check_range(scope: &mut v8::PinScope<'_, '_>, n: f64, prop: &str) -> Option<f64> {
    if !(0.0..=100.0).contains(&n) {
        let n_str = v8::Number::new(scope, n)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| n.to_string());
        throw_dom_exception(
            scope,
            &format!(
                "Failed to set the '{prop}' property on 'VTTCue': The value provided ({n_str}) is outside the range [0, 100]."
            ),
            "IndexSizeError",
        );
        return None;
    }
    Some(n)
}

unsafe extern "C" fn cb_vttcue_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'VTTCue'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 3, CTX) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(start) = double(scope, args.get(0), CTX) else {
        return;
    };
    let Some(end) = unrestricted_double(scope, args.get(1), CTX) else {
        return;
    };
    let Some(text) = dom_string(scope, args.get(2), CTX) else {
        return;
    };
    if end.is_nan() {
        fail(scope, "The endTime is not a number.", Some(CTX));
        return;
    }

    // Plain JS object stored in `globalThis.__diting_cueState` so `text_cue.js`
    // (`TextTrackCue` prototype) reads/writes `id`/`startTime`/`endTime`/`pauseOnExit`.
    let st = v8::Object::new(scope);
    let empty: Local<v8::Value> = v8::String::empty(scope).into();
    let auto_s: Local<v8::Value> = v8::String::new(scope, "auto").unwrap().into();
    let center_s: Local<v8::Value> = v8::String::new(scope, "center").unwrap().into();
    let fields: [(&str, Local<v8::Value>); 11] = [
        ("id", empty),
        ("startTime", v8::Number::new(scope, start).into()),
        ("endTime", v8::Number::new(scope, end).into()),
        ("pauseOnExit", v8::Boolean::new(scope, false).into()),
        ("vertical", empty),
        ("snapToLines", v8::Boolean::new(scope, true).into()),
        ("line", auto_s),
        ("position", auto_s),
        ("size", v8::Number::new(scope, 100.0).into()),
        ("align", center_s),
        ("text", v8::String::new(scope, &text).unwrap().into()),
    ];
    for (k, v) in fields {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    wm_set(scope, wm, args.this().into(), st.into());
}

unsafe extern "C" fn cb_vttcue_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(prop) = VTTCUE_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = vtt_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    if let Some(val) = st.get(scope, k.into()) {
        rv.set(val);
    }
}

unsafe extern "C" fn cb_vttcue_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&prop) = VTTCUE_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = vtt_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let v = args.get(0);
    let k = v8::String::new(scope, prop).unwrap();
    match prop {
        "vertical" => {
            let Some(s) = v.to_string(scope) else { return };
            let r = s.to_rust_string_lossy(scope);
            if VTT_VERTICAL.contains(&r.as_str()) {
                let _ = st.set(scope, k.into(), s.into());
            }
        }
        "align" => {
            let Some(s) = v.to_string(scope) else { return };
            let r = s.to_rust_string_lossy(scope);
            if VTT_ALIGN.contains(&r.as_str()) {
                let _ = st.set(scope, k.into(), s.into());
            }
        }
        "snapToLines" => {
            let b = boolean(scope, v);
            let _ = st.set(scope, k.into(), v8::Boolean::new(scope, b).into());
        }
        "line" => {
            let Some(val) = vtt_auto_or(scope, v, "line") else {
                return;
            };
            let jv: Local<v8::Value> = match val {
                AutoOrDouble::Auto => v8::String::new(scope, "auto").unwrap().into(),
                AutoOrDouble::Num(n) => v8::Number::new(scope, n).into(),
            };
            let _ = st.set(scope, k.into(), jv);
        }
        "position" => {
            let Some(val) = vtt_auto_or(scope, v, "position") else {
                return;
            };
            let jv: Local<v8::Value> = match val {
                AutoOrDouble::Auto => v8::String::new(scope, "auto").unwrap().into(),
                AutoOrDouble::Num(n) => {
                    let Some(ok) = vtt_check_range(scope, n, "position") else {
                        return;
                    };
                    v8::Number::new(scope, ok).into()
                }
            };
            let _ = st.set(scope, k.into(), jv);
        }
        "size" => {
            let Some(n) = double(scope, v, "Failed to set the 'size' property on 'VTTCue'") else {
                return;
            };
            let Some(ok) = vtt_check_range(scope, n, "size") else {
                return;
            };
            let _ = st.set(scope, k.into(), v8::Number::new(scope, ok).into());
        }
        "text" => {
            let Some(s) = dom_string(scope, v, "Failed to set the 'text' property on 'VTTCue'")
            else {
                return;
            };
            let _ = st.set(scope, k.into(), v8::String::new(scope, &s).unwrap().into());
        }
        _ => {}
    }
}

fn decode_vtt_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel_semi) = s[i + 1..].find(';') {
                let ent = &s[i + 1..i + 1 + rel_semi];
                let decoded: Option<String> = if let Some(num) = ent.strip_prefix('#') {
                    let parsed = if let Some(hex) =
                        num.strip_prefix('x').or_else(|| num.strip_prefix('X'))
                    {
                        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                            u32::from_str_radix(hex, 16).ok()
                        } else {
                            None
                        }
                    } else if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
                        num.parse::<u32>().ok()
                    } else {
                        None
                    };
                    parsed
                        .filter(|&c| c > 0 && c <= 0x10_ffff)
                        .and_then(char::from_u32)
                        .map(|ch| ch.to_string())
                } else if !ent.is_empty() && ent.bytes().all(|b| b.is_ascii_alphabetic()) {
                    match ent {
                        "amp" => Some("&".to_string()),
                        "lt" => Some("<".to_string()),
                        "gt" => Some(">".to_string()),
                        "lrm" => Some("\u{200e}".to_string()),
                        "rlm" => Some("\u{200f}".to_string()),
                        "nbsp" => Some(" ".to_string()),
                        "quot" => Some("\"".to_string()),
                        "apos" => Some("'".to_string()),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(d) = decoded {
                    out.push_str(&d);
                    i += rel_semi + 2;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    recv: Local<'_, v8::Object>,
    name: &str,
    call_args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = Local::<v8::Function>::try_from(recv.get(scope, k.into())?).ok()?;
    f.call(scope, recv.into(), call_args)
}

unsafe extern "C" fn cb_vttcue_html(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = vtt_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let tk = v8::String::new(scope, "text").unwrap();
    let text = st
        .get(scope, tk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    let global = scope.get_current_context().global(scope);
    let dk = v8::String::new(scope, "document").unwrap();
    let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(frag_v) = call_method(scope, doc, "createDocumentFragment", &[]) else {
        return;
    };
    let Ok(frag) = Local::<v8::Object>::try_from(frag_v) else {
        return;
    };

    let mut stack: Vec<(Local<v8::Object>, String)> = vec![(frag, String::new())];
    let mut pos = 0usize;
    while pos < text.len() {
        let rest = &text[pos..];
        if let Some(after_lt) = rest.strip_prefix('<') {
            if let Some(gt) = after_lt.find('>') {
                let raw = &after_lt[..gt];
                pos += gt + 2;
                if let Some(close_raw) = raw.strip_prefix('/') {
                    let close_name = close_raw
                        .trim()
                        .split(|c: char| c == '.' || c.is_whitespace())
                        .next()
                        .unwrap_or("");
                    for i in (1..stack.len()).rev() {
                        if stack[i].1 == close_name {
                            stack.truncate(i);
                            break;
                        }
                    }
                    continue;
                }
                let head = raw.split(char::is_whitespace).next().unwrap_or("");
                let mut parts_iter = head.split('.');
                let name = parts_iter.next().unwrap_or("");
                let tag = match name {
                    "b" => "b",
                    "i" => "i",
                    "u" => "u",
                    "ruby" => "ruby",
                    "rt" => "rt",
                    "c" | "v" | "lang" => "span",
                    _ => continue,
                };
                if name == "rt" && stack.last().map(|s| s.1.as_str()) != Some("ruby") {
                    continue;
                }
                let tag_v: Local<v8::Value> = v8::String::new(scope, tag).unwrap().into();
                let Some(el_v) = call_method(scope, doc, "createElement", &[tag_v]) else {
                    return;
                };
                let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
                    return;
                };
                let classes: Vec<&str> = parts_iter.filter(|c| !c.is_empty()).collect();
                if !classes.is_empty() {
                    let ck = v8::String::new(scope, "className").unwrap();
                    let cv = v8::String::new(scope, &classes.join(" ")).unwrap();
                    let _ = el.set(scope, ck.into(), cv.into());
                }
                let ann = raw[head.len()..].trim();
                if name == "v" {
                    let ak: Local<v8::Value> = v8::String::new(scope, "title").unwrap().into();
                    let av: Local<v8::Value> = v8::String::new(scope, &decode_vtt_entities(ann))
                        .unwrap()
                        .into();
                    let _ = call_method(scope, el, "setAttribute", &[ak, av]);
                } else if name == "lang" {
                    let ak: Local<v8::Value> = v8::String::new(scope, "lang").unwrap().into();
                    let av: Local<v8::Value> = v8::String::new(scope, ann).unwrap().into();
                    let _ = call_method(scope, el, "setAttribute", &[ak, av]);
                }
                let top = stack.last().unwrap().0;
                let _ = call_method(scope, top, "appendChild", &[el.into()]);
                stack.push((el, name.to_string()));
                continue;
            }
            // Unclosed `<`: consume as literal text to avoid infinite loop.
            pos += 1;
            continue;
        }
        let next_lt = rest.find('<').unwrap_or(rest.len());
        let txt = decode_vtt_entities(&rest[..next_lt]);
        pos += next_lt;
        let tv: Local<v8::Value> = v8::String::new(scope, &txt).unwrap().into();
        if let Some(tn) = call_method(scope, doc, "createTextNode", &[tv]) {
            let top = stack.last().unwrap().0;
            let _ = call_method(scope, top, "appendChild", &[tn]);
        }
    }

    rv.set(frag.into());
}

pub(super) fn install_media_rtc_values(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
) {
    // Group C2: RTCIceCandidate
    if let Some(wm) = new_weak_map(scope, global) {
        let slot = alloc_patch_slot(scope, global, wm.into());
        if let Some((ctor_obj, proto)) = build_iface(
            scope,
            global,
            "RTCIceCandidate",
            0,
            cb_rtcice_ctor,
            Some(slot),
        ) {
            for (i, &name) in RTCICE_GETTERS.iter().enumerate() {
                define_wm_getter(scope, global, h, proto, wm, name, i as i32);
            }
            let tj_slot = alloc_patch_slot(scope, global, wm.into());
            define_method_on(scope, proto, "toJSON", 0, cb_rtcice_tojson, Some(tj_slot));
            seal_iface(scope, ctor_obj, proto);
        }
    }

    // Group C3: VTTCue + __diting_cueState
    if let Some(wm) = new_weak_map(scope, global) {
        let ck = v8::String::new(scope, "__diting_cueState").unwrap();
        let _ =
            global.define_own_property(scope, ck.into(), wm.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "__diting_cueState");

        let slot = alloc_patch_slot(scope, global, wm.into());
        if let Some((ctor_obj, proto)) =
            build_iface(scope, global, "VTTCue", 3, cb_vttcue_ctor, Some(slot))
        {
            for (i, &prop) in VTTCUE_PROPS.iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, wm.into());
                pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
                let pslot = alloc_patch_slot(scope, global, pair.into());
                let gname = format!("get {prop}");
                let sname = format!("set {prop}");
                let gf = make_native_fn(scope, cb_vttcue_get, &gname, 0, Some(pslot));
                let sf = make_native_fn(scope, cb_vttcue_set, &sname, 1, Some(pslot));
                let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
                define_accessor(scope, h, proto, fk, gf, sf, true, true);
            }
            let html_slot = alloc_patch_slot(scope, global, wm.into());
            define_method_on(
                scope,
                proto,
                "getCueAsHTML",
                0,
                cb_vttcue_html,
                Some(html_slot),
            );
            seal_iface(scope, ctor_obj, proto);
        }
    }
}
