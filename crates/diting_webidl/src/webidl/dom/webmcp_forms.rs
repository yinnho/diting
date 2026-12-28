//! Pure native V8 implementation of the WebMCP declarative API:
//! `<form toolname tooldescription>` discovery, MutationObserver watching,
//! JSON Schema derivation, form-fill / submit execution, and active-form
//! pseudo-class management.
//!
//! Loaded from `webmcp_api.rs` via `#[path = "webmcp_forms.rs"]`.

use crate::webidl::core::v8_helpers::rv_opt;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use v8::{
    self, GetPropertyNamesArgs, IndexFilter, KeyCollectionMode, Local, PropertyDescriptor,
    PropertyFilter,
};

use super::core_d2::{OriginFilter, emit_single_tool, for_doc, peers, visible};
use super::{
    Arr, EX_FLAG_CLOSED, EX_FLAG_RESPONDED, EX_FLAGS, EX_RESPOND, FLAG_ELIGIBLE,
    MAX_TOOL_META_BYTES, MAX_TOOLS_PER_DOC, Obj, PRIV_SUBMIT_EX, PRIV_SUBMIT_UNRELATED, REALM_LIVE,
    REC_CDP_SENT, REC_FORM, REC_NAME, REC_SIG, ST_DECLARED, ST_DOC, ST_FLAGS, ST_PENDING, ST_TOOLS,
    Scope, Val, WHAT_EXECUTE, active, add_ev_once, coerce_bool, coerce_list, coerce_str,
    collect_objs, compile_pattern, control_val, controls_of, describe_of, dex, eligible, fail_dex,
    fire_event, flag_has, flag_set, get_attr, get_attr_v8, get_realm, has_attr,
    is_dom_exception_for_realm, label_text, later, local_name_of, manager_d2, mk_cb, nav_sentinel,
    norm_ws, parse_num_attr, qsa_objs, rm_ev_tc, schedule_microtask, set_tool_active,
    settle_promise_in_realm, state_of_doc, submitter_of, top_of, type_of,
};
use crate::webidl::core::dispatch::unwrap_platform_proxy;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_str, get_priv_val, idx_arr, idx_fn, idx_map, idx_obj, idx_set,
    idx_str_lossy, istr, parse_js_float_prefix, prop_bool, prop_fn, prop_obj, prop_str_lossy,
    set_priv_bool, set_priv_val, set_prop_bool, set_prop_f64, set_prop_str, webidl_cb,
};
use crate::webidl::crypto::crypto_keys::as_resolver;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::perf::notification_api::call_event_state_trusted;
use crate::webmcp::validate_tool_name;

const MAX_FORM_CONTROLS: usize = 256;
const PRIV_FORM_REJECTED: &str = "diting:webmcp_form_rejected";
const PRIV_WATCHED_FRAME: &str = "diting:webmcp_watched_frame";

#[rustfmt::skip]
const WATCH: &[&str] = &[
    "toolname", "tooldescription", "tooltitle", "toolautosubmit", "toolparamdescription",
    "name", "type", "required", "pattern", "min", "max", "step", "multiple", "value",
    "disabled", "readonly", "id", "for", "aria-description", "label", "form",
];
const SKIP_TYPES: &[&str] = &["submit", "reset", "button", "image", "file", "password"];
const PATTERN_TYPES: &[&str] = &[
    "text", "search", "tel", "url", "email", "hidden", "number", "range",
];
#[rustfmt::skip]
const WRITABLE_TYPES: &[&str] = &[
    "text", "search", "tel", "url", "email", "number", "date", "datetime-local", "month",
    "week", "time",
];

// Declarative form execution state array (len 12)
const EX_ST: u32 = 0;
const EX_FORM: u32 = 1;
const EX_BUTTON: u32 = 2;
const EX_TOOL_NAME: u32 = 3;
// EX_FLAGS = 4, EX_RESPOND = 5 (shared with `super` for SubmitEvent.respondWith)
const EX_EV: u32 = 6;
const EX_CAP_FN: u32 = 7;
const EX_RESET_FN: u32 = 8;
const EX_RESOLVER: u32 = 9;
const EX_ORIG_SUBMIT: u32 = 10;
const EX_SIGNAL_PAIR: u32 = 11;

const EX_FLAG_NAVIGATED: i32 = 1 << 0;
const EX_FLAG_SETTLED: i32 = 1 << 1;
const EX_FLAG_DRIVING: i32 = 1 << 3;
const EX_FLAG_SHADOWED: i32 = 1 << 5;

fn unknown_err<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, msg: &str) -> Val<'s> {
    dex(
        s,
        g,
        &format!("{WHAT_EXECUTE}: {msg}"),
        "OperationError",
        None,
    )
}

fn abort_err<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, msg: &str, st: Option<Arr<'_>>) -> Val<'s> {
    dex(s, g, &format!("{WHAT_EXECUTE}: {msg}"), "AbortError", st)
}

fn fail_data<T>(s: &mut Scope<'_, '_>, g: Obj<'_>, msg: &str) -> Option<T> {
    fail_dex(s, g, &format!("{WHAT_EXECUTE}: {msg}"), "DataError", None)
}

fn map_entries<'s>(s: &mut Scope<'s, '_>, map: Local<'_, v8::Map>) -> Vec<(Obj<'s>, Arr<'s>)> {
    let flat = map.as_array(s);
    let mut out = Vec::with_capacity((flat.length() / 2) as usize);
    let mut i = 0;
    while i + 1 < flat.length() {
        if let (Some(k), Some(v)) = (idx_obj(s, flat, i), idx_arr(s, flat, i + 1)) {
            out.push((k, v));
        }
        i += 2;
    }
    out
}

fn select_opts<'s>(s: &mut Scope<'s, '_>, c: Obj<'_>) -> Vec<Obj<'s>> {
    prop_obj(s, c, "options")
        .map(|o| collect_objs(s, o))
        .unwrap_or_default()
}

// ============================================================================
// JSON Schema derivation
// ============================================================================

fn time_tail(s: &mut Scope<'_, '_>, c: Obj<'_>) -> &'static str {
    const SEC: &str = "([01][0-9]|2[0-3]):[0-5][0-9]";
    let Some(step_s) = get_attr(s, c, "step") else {
        return SEC;
    };
    let n = v8_str(s, &step_s).number_value(s).unwrap_or(f64::NAN);
    if n.is_nan() || n <= 0.0 || n % 60.0 == 0.0 {
        return SEC;
    }
    if n.is_finite() && n.fract() == 0.0 {
        return "([01][0-9]|2[0-3]):[0-5][0-9](:[0-5][0-9])?";
    }
    "([01][0-9]|2[0-3]):[0-5][0-9](:[0-5][0-9](\\.[0-9]{1,3})?)?"
}

fn format_of(s: &mut Scope<'_, '_>, kind: &str, c: Obj<'_>) -> Option<String> {
    match kind {
        "date" => Some("date".to_string()),
        "datetime-local" => Some(format!(
            "^[0-9]{{4}}-(0[1-9]|1[0-2])-[0-9]{{2}}T{}$",
            time_tail(s, c)
        )),
        "month" => Some("^[0-9]{4}-(0[1-9]|1[0-2])$".to_string()),
        "week" => Some("^[0-9]{4}-W(0[1-9]|[1-4][0-9]|5[0-3])$".to_string()),
        "time" => Some(format!("^{}$", time_tail(s, c))),
        "color" => Some("^#[0-9a-zA-Z]{6}$".to_string()),
        _ => None,
    }
}

struct FormEntry<'s> {
    name: String,
    kind: String,
    ctls: Vec<Obj<'s>>,
}

struct FormPlan<'s> {
    entries: Vec<FormEntry<'s>>,
    by_name: HashMap<String, usize>,
    schema: Obj<'s>,
}

fn collect_entries<'s>(s: &mut Scope<'s, '_>, form: Obj<'_>) -> Vec<FormEntry<'s>> {
    let mut order: Vec<(String, Vec<Obj<'s>>, Vec<String>)> = Vec::new();
    let mut by: HashMap<String, usize> = HashMap::new();
    for (seen, c) in controls_of(s, form).into_iter().enumerate() {
        if seen >= MAX_FORM_CONTROLS {
            break;
        }
        let Some(name) = get_attr(s, c, "name").filter(|n| !n.is_empty()) else {
            continue;
        };
        if has_attr(s, c, "disabled") {
            continue;
        }
        let mut kind = local_name_of(s, c);
        if kind == "input" {
            kind = type_of(s, c);
            if SKIP_TYPES.contains(&kind.as_str())
                || (kind == "hidden" && !has_attr(s, c, "toolparamdescription"))
                || (has_attr(s, c, "readonly") && WRITABLE_TYPES.contains(&kind.as_str()))
            {
                continue;
            }
        } else if kind == "textarea" && has_attr(s, c, "readonly") {
            continue;
        }
        let idx = *by.entry(name.clone()).or_insert_with(|| {
            order.push((name, Vec::new(), Vec::new()));
            order.len() - 1
        });
        order[idx].1.push(c);
        order[idx].2.push(kind);
    }
    let mut out = Vec::new();
    for (name, ctls, kinds) in order {
        let k0 = &kinds[0];
        let multi_ok = kinds.iter().all(|k| k == k0) && (k0 == "radio" || k0 == "checkbox");
        if ctls.len() > 1 && !multi_ok {
            continue;
        }
        let kind = if ctls.len() == 1 && k0 == "select" && prop_bool(s, ctls[0], "multiple") {
            "selectmulti".to_string()
        } else if ctls.len() > 1 && k0 == "checkbox" {
            "checkgroup".to_string()
        } else {
            k0.clone()
        };
        out.push(FormEntry { name, kind, ctls });
    }
    out
}

fn build_enum_schema<'s>(s: &mut Scope<'s, '_>, items: &[(String, String)]) -> Obj<'s> {
    let mut any_vals: Vec<Val> = Vec::with_capacity(items.len());
    let mut enum_vals: Vec<Val> = Vec::with_capacity(items.len());
    for (val, title) in items {
        let o = v8::Object::new(s);
        set_prop_str(s, o, "type", "string");
        set_prop_str(s, o, "const", val);
        if !title.is_empty() {
            set_prop_str(s, o, "title", title);
        }
        any_vals.push(o.into());
        enum_vals.push(v8_str(s, val).into());
    }
    let out = v8::Object::new(s);
    set_prop_str(s, out, "type", "string");
    set_prop(
        s,
        out,
        "anyOf",
        v8::Array::new_with_elements(s, &any_vals).into(),
    );
    set_prop(
        s,
        out,
        "enum",
        v8::Array::new_with_elements(s, &enum_vals).into(),
    );
    out
}

fn build_array_enum<'s>(s: &mut Scope<'s, '_>, items: &[(String, String)]) -> Obj<'s> {
    let es = build_enum_schema(s, items);
    let p = v8::Object::new(s);
    set_prop_str(s, p, "type", "array");
    set_prop(s, p, "items", es.into());
    set_prop_bool(s, p, "uniqueItems", true);
    p
}

fn build_num_schema<'s>(s: &mut Scope<'s, '_>, c: Obj<'_>, is_range: bool) -> Obj<'s> {
    let obj = v8::Object::new(s);
    set_prop_str(s, obj, "type", "number");
    let (min_a, max_a) = (get_attr(s, c, "min"), get_attr(s, c, "max"));
    let mut min = parse_num_attr(s, min_a.as_deref());
    let mut max = parse_num_attr(s, max_a.as_deref());
    if is_range {
        min = min.or(Some(0.0));
        max = max.or(Some(100.0));
    }
    if let Some(mn) = min {
        set_prop_f64(s, obj, "minimum", mn);
    }
    if let Some(mx) = max {
        set_prop_f64(s, obj, "maximum", mx);
    }
    let (mut step, mut any) = (1.0_f64, false);
    if let Some(sa) = get_attr(s, c, "step") {
        if sa.trim().eq_ignore_ascii_case("any") {
            any = true;
        } else {
            let parsed = parse_js_float_prefix(&sa);
            if parsed > 0.0 && parsed.is_finite() {
                step = parsed;
            }
        }
    }
    if !any {
        let q = min.unwrap_or(0.0) / step;
        if (q - q.round()).abs() < 1e-9 {
            set_prop_f64(s, obj, "multipleOf", step);
        }
    }
    obj
}

fn property_of<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, e: &FormEntry<'_>) -> Obj<'s> {
    let (c, k) = (e.ctls[0], e.kind.as_str());
    let desc = describe_of(s, c);
    if k == "radio" || k == "checkgroup" {
        let items: Vec<(String, String)> = e
            .ctls
            .iter()
            .map(|r| (control_val(s, *r), label_text(s, *r)))
            .collect();
        return if k == "radio" {
            build_enum_schema(s, &items)
        } else {
            build_array_enum(s, &items)
        };
    }
    let p = if k == "select" || k == "selectmulti" {
        let items: Vec<(String, String)> = select_opts(s, c)
            .iter()
            .map(|o| {
                let t = norm_ws(&prop_str_lossy(s, *o, "text").unwrap_or_default());
                (control_val(s, *o), t)
            })
            .collect();
        if k == "select" {
            build_enum_schema(s, &items)
        } else {
            build_array_enum(s, &items)
        }
    } else if k == "number" || k == "range" {
        build_num_schema(s, c, k == "range")
    } else {
        let obj = v8::Object::new(s);
        if k == "checkbox" {
            set_prop_str(s, obj, "type", "boolean");
        } else if let Some(fmt) = format_of(s, k, c) {
            set_prop_str(s, obj, "type", "string");
            set_prop_str(s, obj, "format", &fmt);
        } else {
            set_prop_str(s, obj, "type", "string");
        }
        obj
    };
    if PATTERN_TYPES.contains(&k)
        && let Some(pat) = get_attr(s, c, "pattern")
        && compile_pattern(s, g, &pat).is_some()
    {
        set_prop_str(s, p, "pattern", &pat);
    }
    let d = if k == "date" {
        const HINT: &str = "Dates MUST be provided in 'YYYY-MM-DD' format.";
        match desc {
            Some(ref st) if !st.is_empty() => Some(format!("{st} {HINT}")),
            _ => Some(HINT.to_string()),
        }
    } else {
        desc
    };
    if let Some(ds) = d.filter(|st| !st.is_empty()) {
        set_prop_str(s, p, "description", &ds);
    }
    p
}

fn plan_of<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, form: Obj<'_>) -> FormPlan<'s> {
    let entries = collect_entries(s, form);
    let properties = v8::Object::new(s);
    let mut req_names: Vec<Val> = Vec::new();
    let mut by_name = HashMap::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        let prop = property_of(s, g, e);
        set_prop(s, properties, &e.name, prop.into());
        if e.ctls.iter().any(|c| has_attr(s, *c, "required")) {
            req_names.push(v8_str(s, &e.name).into());
        }
        by_name.insert(e.name.clone(), i);
    }
    let schema = v8::Object::new(s);
    set_prop_str(s, schema, "type", "object");
    set_prop(s, schema, "properties", properties.into());
    set_prop(
        s,
        schema,
        "required",
        v8::Array::new_with_elements(s, &req_names).into(),
    );
    FormPlan {
        entries,
        by_name,
        schema,
    }
}

// ============================================================================
// Registry reconciliation, MutationObserver attach, and frame discovery
// ============================================================================

fn is_form_rejected(s: &mut Scope<'_, '_>, form: Obj<'_>, st: Arr<'_>) -> bool {
    unwrap_platform_proxy(s, form)
        .and_then(|raw| get_priv_val(s, raw, PRIV_FORM_REJECTED))
        .is_some_and(|v| v.strict_equals(st.into()))
}

fn set_form_rejected(s: &mut Scope<'_, '_>, form: Obj<'_>, st: Arr<'_>, on: bool) {
    let Some(raw) = unwrap_platform_proxy(s, form) else {
        return;
    };
    if on {
        set_priv_val(s, raw, PRIV_FORM_REJECTED, st.into());
    } else if get_priv_val(s, raw, PRIV_FORM_REJECTED).is_some_and(|v| v.strict_equals(st.into())) {
        let u: Val = v8::undefined(s).into();
        set_priv_val(s, raw, PRIV_FORM_REJECTED, u);
    }
}

fn push_lp(buf: &mut String, s: &str) {
    let _ = write!(buf, "{}:{};", s.len(), s);
}

struct WantedTool<'s> {
    form: Obj<'s>,
    name_v: Local<'s, v8::String>,
    desc_v: Local<'s, v8::String>,
    title_v: Local<'s, v8::String>,
    schema_v: Local<'s, v8::String>,
    sig: String,
}

fn build_sig(
    s: &mut Scope<'_, '_>,
    parts: [&str; 4],
    autosubmit: bool,
    entries: &[FormEntry<'_>],
) -> String {
    let mut sig = String::with_capacity(parts.iter().map(|p| p.len()).sum::<usize>() + 64);
    for p in parts {
        push_lp(&mut sig, p);
    }
    sig.push(if autosubmit { '1' } else { '0' });
    sig.push('|');
    for e in entries {
        push_lp(&mut sig, &e.name);
        push_lp(&mut sig, &e.kind);
        for c in &e.ctls {
            match describe_of(s, *c) {
                None => sig.push('N'),
                Some(d) => {
                    sig.push('S');
                    push_lp(&mut sig, &d);
                }
            }
        }
        sig.push('|');
    }
    sig
}

fn wanted<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, st: Arr<'_>) -> Vec<WantedTool<'s>> {
    let mut out = Vec::new();
    let (Some(doc), Some(tools)) = (idx_obj(s, st, ST_DOC), idx_map(s, st, ST_TOOLS)) else {
        return out;
    };
    let mut seen: HashSet<String> = HashSet::new();
    for f in qsa_objs(s, doc, "form[toolname]") {
        if out.len() >= MAX_TOOLS_PER_DOC {
            break;
        }
        let (Some(name_v), Some(desc_v)) = (
            get_attr_v8(s, f, "toolname"),
            get_attr_v8(s, f, "tooldescription"),
        ) else {
            continue;
        };
        let name = name_v.to_rust_string_lossy(s);
        if validate_tool_name(&name).is_err() || is_form_rejected(s, f, st) {
            continue;
        }
        if seen.contains(&name) {
            set_form_rejected(s, f, st, true);
            continue;
        }
        if let Some(owner_v) = tools.get(s, name_v.into()).filter(|v| !v.is_undefined()) {
            let same = as_arr(owner_v)
                .and_then(|rec| idx_obj(s, rec, REC_FORM))
                .is_some_and(|rf| rf.strict_equals(f.into()));
            if !same {
                set_form_rejected(s, f, st, true);
                continue;
            }
        }
        seen.insert(name.clone());
        let title_str = get_attr(s, f, "tooltitle").unwrap_or_default();
        let title_v = v8_str(s, &title_str);
        let plan = plan_of(s, g, f);
        let Some(schema_v) = v8::json::stringify(s, plan.schema.into()) else {
            continue;
        };
        if name_v.length() + desc_v.length() + title_v.length() + schema_v.length()
            > MAX_TOOL_META_BYTES
        {
            continue;
        }
        let desc_str = desc_v.to_rust_string_lossy(s);
        let schema_str = schema_v.to_rust_string_lossy(s);
        let autosubmit = has_attr(s, f, "toolautosubmit");
        let sig = build_sig(
            s,
            [&name, &desc_str, &title_str, &schema_str],
            autosubmit,
            &plan.entries,
        );
        out.push(WantedTool {
            form: f,
            name_v,
            desc_v,
            title_v,
            schema_v,
            sig,
        });
    }
    out
}

pub(super) fn reconcile(s: &mut Scope<'_, '_>, g: Obj<'_>, st: Arr<'_>, announce_changes: bool) {
    let (Some(declared), Some(pending), Some(tools), Some(doc)) = (
        idx_map(s, st, ST_DECLARED),
        idx_map(s, st, ST_PENDING),
        idx_map(s, st, ST_TOOLS),
        idx_obj(s, st, ST_DOC),
    ) else {
        return;
    };
    if !flag_has(s, st, ST_FLAGS, FLAG_ELIGIBLE) || !active(s, doc) {
        return;
    }
    let want = wanted(s, g, st);
    let (mut removed, mut added): (Vec<Arr>, Vec<Arr>) = (Vec::new(), Vec::new());
    for (form, rec) in map_entries(s, declared) {
        let cur_sig = idx_str_lossy(s, rec, REC_SIG).unwrap_or_default();
        let same = want
            .iter()
            .find(|w| w.form.strict_equals(form.into()))
            .is_some_and(|w| w.sig == cur_sig);
        if !same {
            let _ = declared.delete(s, form.into());
            if let Some(nv) = rec.get_index(s, REC_NAME)
                && tools
                    .get(s, nv)
                    .is_some_and(|cur| cur.strict_equals(rec.into()))
            {
                let _ = tools.delete(s, nv);
            }
            removed.push(rec);
        }
    }
    let st_v: Val = Local::new(s, st).into();
    let (undef, null_v): (Val, Val) = (v8::undefined(s).into(), v8::null(s).into());
    for w in &want {
        if declared.has(s, w.form.into()).unwrap_or(false)
            || tools.has(s, w.name_v.into()).unwrap_or(false)
        {
            continue;
        }
        if tools.size() >= MAX_TOOLS_PER_DOC {
            break;
        }
        let rec_elems: [Val; 14] = [
            st_v,
            w.name_v.into(),
            w.desc_v.into(),
            w.title_v.into(),
            undef,
            null_v,
            w.schema_v.into(),
            undef,
            v8::Array::new(s, 0).into(),
            w.form.into(),
            v8_str(s, &w.sig).into(),
            v8::Boolean::new(s, true).into(),
            v8::Boolean::new(s, false).into(),
            v8::Boolean::new(s, true).into(),
        ];
        let rec = v8::Array::new_with_elements(s, &rec_elems);
        let _ = declared.set(s, w.form.into(), rec.into());
        let _ = tools.set(s, w.name_v.into(), rec.into());
        added.push(rec);
    }
    for (form, ex) in map_entries(s, pending) {
        let responded = flag_has(s, ex, EX_FLAGS, EX_FLAG_RESPONDED);
        let has_ev = ex
            .get_index(s, EX_EV)
            .is_some_and(|v| !v.is_null_or_undefined());
        let connected = prop_bool(s, form, "isConnected");
        if !responded && !has_ev && (!connected || !declared.has(s, form.into()).unwrap_or(false)) {
            let err = abort_err(s, g, "the declarative tool was unregistered.", Some(st));
            ex_settle(s, g, ex, false, err);
            let tn = ex.get_index(s, EX_TOOL_NAME).unwrap_or(undef);
            let pair = v8::Array::new_with_elements(s, &[st_v, tn]);
            later(s, g, cb_decl_toolcancel_later, Some(pair.into()));
        } else if !responded && !connected {
            let err = abort_err(s, g, "the form was removed.", Some(st));
            ex_settle(s, g, ex, false, err);
        }
    }
    if announce_changes && (!removed.is_empty() || !added.is_empty()) {
        for &r in &removed {
            emit_single_tool(s, g, "WebMCP.toolsRemoved", r);
        }
        for &r in &added {
            r.set_index(s, REC_CDP_SENT, v8::Boolean::new(s, true).into());
            emit_single_tool(s, g, "WebMCP.toolsAdded", r);
        }
        for o in peers(s, g, st) {
            let hit = o.strict_equals(st.into())
                || removed
                    .iter()
                    .chain(added.iter())
                    .any(|&r| visible(s, g, r, o, OriginFilter::All));
            if hit {
                fire_event(s, g, o, "Event", "toolchange", None);
            }
        }
        manager_d2::notify_tool_sources_for_state(s, g, st);
    }
}

fn attach_frame_doc(s: &mut Scope<'_, '_>, g: Obj<'_>, st: Arr<'_>, el: Obj<'_>) {
    v8::tc_scope!(let tc, s);
    if let (Some(d), Some(st_doc)) = (prop_obj(tc, el, "_iframeDoc"), idx_obj(tc, st, ST_DOC))
        && !d.strict_equals(st_doc.into())
    {
        let had = state_of_doc(tc, d).is_some();
        let _ = for_doc(tc, g, d);
        if !had && let Some(child_st) = state_of_doc(tc, d) {
            reconcile(tc, g, child_st, true);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(super) fn on_iframe_doc_ready(s: &mut Scope<'_, '_>, g: Obj<'_>, el: Obj<'_>) {
    let Some(live) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_LIVE)) else {
        return;
    };
    if live.size() == 0 {
        return;
    }
    let Some(d) = prop_obj(s, el, "_iframeDoc") else {
        return;
    };
    let had = state_of_doc(s, d).is_some();
    let _ = for_doc(s, g, d);
    if !had && let Some(child_st) = state_of_doc(s, d) {
        reconcile(s, g, child_st, true);
    }
}

fn watch_frame(s: &mut Scope<'_, '_>, g: Obj<'_>, st: Arr<'_>, el: Obj<'_>) {
    let Some(raw) = unwrap_platform_proxy(s, el) else {
        return;
    };
    if get_priv_val(s, raw, PRIV_WATCHED_FRAME).is_some_and(|v| v.strict_equals(st.into())) {
        return;
    }
    set_priv_val(s, raw, PRIV_WATCHED_FRAME, st.into());
    attach_frame_doc(s, g, st, el);
    let pair =
        v8::Array::new_with_elements(s, &[Local::new(s, st).into(), Local::new(s, el).into()]);
    if let Some(cb) = mk_cb(s, cb_decl_iframe_load, 0, Some(pair.into())) {
        v8::tc_scope!(let tc, s);
        let load_s = istr(tc, b"load");
        let _ = call_method(tc, el, "addEventListener", &[load_s.into(), cb.into()]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

pub(super) fn attach(s: &mut Scope<'_, '_>, g: Obj<'_>, st: Arr<'_>) {
    st.set_index(s, ST_DECLARED, v8::Map::new(s).into());
    st.set_index(s, ST_PENDING, v8::Map::new(s).into());
    let Some(doc) = idx_obj(s, st, ST_DOC) else {
        return;
    };
    let is_el = eligible(s, doc);
    flag_set(s, st, ST_FLAGS, FLAG_ELIGIBLE, is_el);
    if !is_el {
        return;
    }
    for f in qsa_objs(s, doc, "iframe, frame") {
        watch_frame(s, g, st, f);
    }
    reconcile(s, g, st, false);
    let (Some(mo_ctor), Some(mo_cb)) = (
        prop_fn(s, g, "MutationObserver"),
        mk_cb(s, cb_decl_mo, 1, Some(st.into())),
    ) else {
        return;
    };
    let Some(mo) = mo_ctor.new_instance(s, &[mo_cb.into()]) else {
        return;
    };
    let filter: Vec<Val> = WATCH.iter().map(|w| v8_str(s, w).into()).collect();
    let opts = v8::Object::new(s);
    set_prop_bool(s, opts, "childList", true);
    set_prop_bool(s, opts, "subtree", true);
    set_prop_bool(s, opts, "attributes", true);
    set_prop(
        s,
        opts,
        "attributeFilter",
        v8::Array::new_with_elements(s, &filter).into(),
    );
    let _ = call_method(s, mo, "observe", &[doc.into(), opts.into()]);
}

fn walk_frames(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>, depth: u8) {
    if depth > 8 {
        return;
    }
    for el in qsa_objs(s, doc, "iframe, frame") {
        let child_doc = {
            v8::tc_scope!(let tc, s);
            let d = prop_obj(tc, el, "contentDocument");
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                d
            }
        };
        if let Some(d) = child_doc.filter(|d| !d.strict_equals(doc.into())) {
            {
                v8::tc_scope!(let tc, s);
                let _ = for_doc(tc, g, d);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            walk_frames(s, g, d, depth + 1);
        }
    }
}

pub(super) fn discover(s: &mut Scope<'_, '_>, g: Obj<'_>, st: Arr<'_>) {
    {
        v8::tc_scope!(let tc, s);
        if let Some(top_doc) = idx_obj(tc, st, ST_DOC)
            .and_then(|d| top_of(tc, g, d))
            .and_then(|t| prop_obj(tc, t, "document"))
        {
            walk_frames(tc, g, top_doc, 0);
            let _ = for_doc(tc, g, top_doc);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    for o in peers(s, g, st) {
        v8::tc_scope!(let tc, s);
        reconcile(tc, g, o, true);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

webidl_cb!(pub(super) fn cb_decl_iframe_load(scope, global, args) {
    if let Some(pair) = as_arr(args.data())
        && let (Some(st), Some(el)) = (idx_arr(scope, pair, 0), idx_obj(scope, pair, 1)) {
            attach_frame_doc(scope, global, st, el);
        }
});

webidl_cb!(pub(super) fn cb_decl_mo(scope, global, args) -> Option<()> {
    let st = as_arr(args.data())?;
    v8::tc_scope!(let tc, scope);
    if let Some(records) = as_obj(args.get(0)) {
        let form_s = istr(tc, b"form");
        for mr in collect_objs(tc, records) {
            if let Some(target) = prop_obj(tc, mr, "target") {
                set_form_rejected(tc, target, st, false);
                if prop_fn(tc, target, "closest").is_some()
                    && let Some(anc) =
                        call_method(tc, target, "closest", &[form_s.into()]).and_then(as_obj)
                    {
                        set_form_rejected(tc, anc, st, false);
                    }
            }
            if let Some(added) = prop_obj(tc, mr, "addedNodes") {
                for n in collect_objs(tc, added) {
                    set_form_rejected(tc, n, st, false);
                    let ln = local_name_of(tc, n);
                    if ln == "iframe" || ln == "frame" {
                        watch_frame(tc, global, st, n);
                    }
                    if prop_fn(tc, n, "querySelectorAll").is_some() {
                        for cf in qsa_objs(tc, n, "form[toolname]") {
                            set_form_rejected(tc, cf, st, false);
                        }
                        for fr in qsa_objs(tc, n, "iframe, frame") {
                            watch_frame(tc, global, st, fr);
                        }
                    }
                }
            }
        }
    }
    let skip = idx_map(tc, st, ST_DECLARED).is_none_or(|m| m.size() == 0)
        && idx_map(tc, st, ST_PENDING).is_none_or(|m| m.size() == 0)
        && !idx_obj(tc, st, ST_DOC).is_some_and(|doc| {
            let sel = v8_str(tc, "form[toolname]");
            call_method(tc, doc, "querySelector", &[sel.into()])
                .is_some_and(|v| !v.is_null_or_undefined())
        });
    if !skip {
        reconcile(tc, global, st, true);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
});

webidl_cb!(pub(super) fn cb_decl_toolcancel_later(scope, global, args) {
    if let Some(pair) = as_arr(args.data())
        && let Some(st) = idx_arr(scope, pair, 0)
            && idx_obj(scope, st, ST_DOC).is_some_and(|d| active(scope, d)) {
                let tn = pair.get_index(scope, 1);
                fire_event(scope, global, st, "ToolCancelEvent", "toolcancel", tn);
            }
});

// ============================================================================
// Form execution, fill operations, validation, and submit interception
// ============================================================================

fn find_opt<'s>(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    key: &str,
    opts: &[Obj<'s>],
    want: &str,
) -> Option<Obj<'s>> {
    opts.iter()
        .copied()
        .find(|o| control_val(s, *o) == want)
        .or_else(|| fail_data(s, g, &format!("'{want}' is not an option of '{key}'.")))
}

fn check_opts(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    key: &str,
    opts: &[Obj<'_>],
    want: &[String],
) -> Option<()> {
    for w in want {
        if !opts.iter().any(|o| control_val(s, *o) == *w) {
            return fail_data(s, g, &format!("'{w}' is not an option of '{key}'."));
        }
    }
    Some(())
}

enum FillOp<'s> {
    Checkbox(Obj<'s>, bool),
    Checkgroup(Vec<Obj<'s>>, Vec<String>),
    Radio(Obj<'s>),
    Select(Obj<'s>, Obj<'s>, String),
    SelectMulti(Obj<'s>, Vec<Obj<'s>>, Vec<String>),
    Value(Obj<'s>, String),
}

fn build_fill_ops<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    plan: &FormPlan<'s>,
    args_obj: Obj<'_>,
) -> Option<Vec<FillOp<'s>>> {
    let keys = args_obj.get_own_property_names(
        s,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ONLY_ENUMERABLE | PropertyFilter::SKIP_SYMBOLS,
            index_filter: IndexFilter::IncludeIndices,
            ..Default::default()
        },
    )?;
    let mut ops = Vec::with_capacity(keys.length() as usize);
    for i in 0..keys.length() {
        let Some(kv) = keys.get_index(s, i) else {
            continue;
        };
        let key = kv.to_rust_string_lossy(s);
        let Some(&idx) = plan.by_name.get(&key) else {
            return fail_data(s, g, &format!("the form has no parameter '{key}'."));
        };
        let e = &plan.entries[idx];
        let (v, c) = (args_obj.get(s, kv)?, e.ctls[0]);
        match e.kind.as_str() {
            "checkbox" => ops.push(FillOp::Checkbox(c, coerce_bool(s, g, v, &key)?)),
            "checkgroup" => {
                let want = coerce_list(s, g, v, &key)?;
                check_opts(s, g, &key, &e.ctls, &want)?;
                ops.push(FillOp::Checkgroup(e.ctls.clone(), want));
            }
            "radio" => {
                let w = coerce_str(s, g, v, &key)?;
                ops.push(FillOp::Radio(find_opt(s, g, &key, &e.ctls, &w)?));
            }
            "select" => {
                let w = coerce_str(s, g, v, &key)?;
                let opts = select_opts(s, c);
                let opt = find_opt(s, g, &key, &opts, &w)?;
                ops.push(FillOp::Select(c, opt, w));
            }
            "selectmulti" => {
                let want = coerce_list(s, g, v, &key)?;
                let opts = select_opts(s, c);
                check_opts(s, g, &key, &opts, &want)?;
                ops.push(FillOp::SelectMulti(c, opts, want));
            }
            _ => ops.push(FillOp::Value(c, coerce_str(s, g, v, &key)?)),
        }
    }
    Some(ops)
}

fn apply_fill_op<'s>(s: &mut Scope<'s, '_>, op: &FillOp<'s>) -> Vec<Obj<'s>> {
    match op {
        FillOp::Checkbox(ctl, want) if prop_bool(s, *ctl, "checked") != *want => {
            set_prop_bool(s, *ctl, "checked", *want);
            vec![*ctl]
        }
        FillOp::Checkgroup(ctls, want) => ctls
            .iter()
            .copied()
            .filter(|&x| {
                let on = want.iter().any(|w| *w == control_val(s, x));
                let diff = prop_bool(s, x, "checked") != on;
                if diff {
                    set_prop_bool(s, x, "checked", on);
                }
                diff
            })
            .collect(),
        FillOp::Radio(target) if !prop_bool(s, *target, "checked") => {
            set_prop_bool(s, *target, "checked", true);
            vec![*target]
        }
        FillOp::Select(ctl, opt, val)
            if !(prop_bool(s, *opt, "selected") && control_val(s, *ctl) == *val) =>
        {
            set_prop_bool(s, *opt, "selected", true);
            vec![*ctl]
        }
        FillOp::SelectMulti(ctl, opts, want) => {
            let mut changed = false;
            for &o in opts {
                let on = want.iter().any(|w| *w == control_val(s, o));
                if prop_bool(s, o, "selected") != on {
                    set_prop_bool(s, o, "selected", on);
                    changed = true;
                }
            }
            if changed { vec![*ctl] } else { Vec::new() }
        }
        FillOp::Value(ctl, val) if control_val(s, *ctl) != *val => {
            set_prop_str(s, *ctl, "value", val);
            vec![*ctl]
        }
        _ => Vec::new(),
    }
}

fn fire_input_change(s: &mut Scope<'_, '_>, g: Obj<'_>, c: Obj<'_>) {
    for ev_type in ["input", "change"] {
        let init = v8::Object::new(s);
        set_prop_bool(s, init, "bubbles", true);
        let ty = v8_str(s, ev_type);
        let ctor = if ev_type == "input" {
            prop_fn(s, g, "InputEvent").or_else(|| prop_fn(s, g, "Event"))
        } else {
            prop_fn(s, g, "Event")
        };
        if let Some(ev) = ctor.and_then(|cf| cf.new_instance(s, &[ty.into(), init.into()])) {
            call_event_state_trusted(s, g, ev.into());
            let _ = call_method(s, c, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn check_invalid_entries(s: &mut Scope<'_, '_>, g: Obj<'_>, entries: Arr<'_>) -> bool {
    for i in 0..entries.length() {
        let Some(pair) = idx_arr(s, entries, i) else {
            continue;
        };
        let kind = idx_str_lossy(s, pair, 0).unwrap_or_default();
        let Some(ctls) = idx_arr(s, pair, 1) else {
            continue;
        };
        let Some(c) = idx_obj(s, ctls, 0) else {
            continue;
        };
        if kind == "radio" {
            let req = (0..ctls.length())
                .any(|j| idx_obj(s, ctls, j).is_some_and(|x| has_attr(s, x, "required")));
            let chk = (0..ctls.length())
                .any(|j| idx_obj(s, ctls, j).is_some_and(|x| prop_bool(s, x, "checked")));
            if req && !chk {
                return true;
            }
            continue;
        }
        if kind == "checkgroup" {
            continue;
        }
        if has_attr(s, c, "required") {
            let missing = if kind == "checkbox" {
                !prop_bool(s, c, "checked")
            } else {
                get_prop(s, c, "value")
                    .is_some_and(|v| v.is_null() || as_str(v).is_some_and(|st| st.length() == 0))
            };
            if missing {
                return true;
            }
        }
        if matches!(kind.as_str(), "select" | "selectmulti" | "checkbox") {
            continue;
        }
        let Some(val_v) = get_prop(s, c, "value")
            .filter(|v| !v.is_undefined() && !as_str(*v).is_some_and(|st| st.length() == 0))
        else {
            continue;
        };
        if PATTERN_TYPES.contains(&kind.as_str())
            && let Some(re) = get_attr(s, c, "pattern").and_then(|p| compile_pattern(s, g, &p))
            && call_method(s, re, "test", &[val_v]).is_some_and(|m| !m.boolean_value(s))
        {
            return true;
        }
        if kind == "number" || kind == "range" {
            let n = val_v.number_value(s).unwrap_or(f64::NAN);
            let (mn_a, mx_a) = (get_attr(s, c, "min"), get_attr(s, c, "max"));
            let (mn, mx) = (
                parse_num_attr(s, mn_a.as_deref()),
                parse_num_attr(s, mx_a.as_deref()),
            );
            if n.is_nan() || mn.is_some_and(|m| n < m) || mx.is_some_and(|m| n > m) {
                return true;
            }
        }
        if prop_obj(s, c, "validity")
            .and_then(|v| get_prop(s, v, "valid"))
            .is_some_and(|v| v.is_false())
        {
            return true;
        }
    }
    false
}

fn ex_clear_shadow(s: &mut Scope<'_, '_>, ex: Arr<'_>) {
    if !flag_has(s, ex, EX_FLAGS, EX_FLAG_SHADOWED) {
        return;
    }
    flag_set(s, ex, EX_FLAGS, EX_FLAG_SHADOWED, false);
    if let Some(form) = idx_obj(s, ex, EX_FORM) {
        v8::tc_scope!(let tc, s);
        let k = istr(tc, b"submit");
        let _ = form.delete(tc, k.into());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

fn ex_settle(s: &mut Scope<'_, '_>, g: Obj<'_>, ex: Arr<'_>, resolve: bool, val: Val<'_>) {
    if flag_has(s, ex, EX_FLAGS, EX_FLAG_SETTLED) {
        return;
    }
    flag_set(s, ex, EX_FLAGS, EX_FLAG_SETTLED | EX_FLAG_CLOSED, true);
    let (st_opt, form_opt) = (idx_arr(s, ex, EX_ST), idx_obj(s, ex, EX_FORM));
    if let (Some(st), Some(form)) = (st_opt, form_opt) {
        if let Some(pending) = idx_map(s, st, ST_PENDING)
            && pending
                .get(s, form.into())
                .is_some_and(|v| v.strict_equals(ex.into()))
        {
            let _ = pending.delete(s, form.into());
        }
        if let (Some(doc), Some(cap)) = (idx_obj(s, st, ST_DOC), idx_fn(s, ex, EX_CAP_FN)) {
            rm_ev_tc(s, doc, "submit", cap, true);
        }
    }
    if let (Some(form), Some(res_fn)) = (form_opt, idx_fn(s, ex, EX_RESET_FN)) {
        rm_ev_tc(s, form, "reset", res_fn, false);
    }
    if let Some(pair) = idx_arr(s, ex, EX_SIGNAL_PAIR)
        && let (Some(sig), Some(ab_fn)) = (idx_obj(s, pair, 0), idx_fn(s, pair, 1))
    {
        rm_ev_tc(s, sig, "abort", ab_fn, false);
    }
    ex_clear_shadow(s, ex);
    if let Some(form) = form_opt {
        v8::tc_scope!(let tc, s);
        set_tool_active(tc, g, form, false, false);
        if let Some(btn) = idx_obj(tc, ex, EX_BUTTON) {
            set_tool_active(tc, g, btn, true, false);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    if let Some(res) =
        crate::webidl::core::v8_util::own_index(s, ex, EX_RESOLVER).and_then(as_resolver)
    {
        if let Some(st) = idx_arr(s, ex, EX_ST) {
            settle_promise_in_realm(s, g, st, res, resolve, val);
        } else {
            let _ = if resolve {
                res.resolve(s, val)
            } else {
                res.reject(s, val)
            };
        }
    }
}

pub(super) fn execute_declarative<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    rec: Arr<'_>,
    args_obj: Obj<'_>,
    signal_opt: Option<Obj<'_>>,
) -> Option<Val<'s>> {
    let (form, doc) = (idx_obj(s, rec, REC_FORM)?, idx_obj(s, st, ST_DOC)?);
    if !prop_bool(s, form, "isConnected") || !active(s, doc) {
        return fail_dex(
            s,
            g,
            "the form is not connected.",
            "InvalidStateError",
            Some(st),
        );
    }
    let plan = plan_of(s, g, form);
    let ops = build_fill_ops(s, g, &plan, args_obj)?;
    if let Some(prev) = idx_map(s, st, ST_PENDING)
        .and_then(|p| p.get(s, form.into()))
        .and_then(as_arr)
    {
        let err = unknown_err(s, g, "the form was driven by another invocation.");
        ex_settle(s, g, prev, false, err);
    }
    for op in &ops {
        for changed in apply_fill_op(s, op) {
            fire_input_change(s, g, changed);
        }
    }
    if !active(s, doc) || !prop_bool(s, form, "isConnected") {
        let exc = abort_err(s, g, "the form was detached.", Some(st));
        s.throw_exception(exc);
        return None;
    }
    let button = submitter_of(s, form);
    let resolver = v8::PromiseResolver::new(s)?;
    let prom = resolver.get_promise(s);
    let null_v: Val = v8::null(s).into();
    let tn = rec.get_index(s, REC_NAME).unwrap_or(null_v);
    let ex_elems: [Val; 12] = [
        Local::new(s, st).into(),
        form.into(),
        button.map_or(null_v, Into::into),
        tn,
        v8::Integer::new(s, 0).into(),
        null_v,
        null_v,
        null_v,
        null_v,
        resolver.into(),
        null_v,
        null_v,
    ];
    let ex = v8::Array::new_with_elements(s, &ex_elems);
    if let Some(cap) = mk_cb(s, cb_decl_submit_cap, 1, Some(ex.into())) {
        ex.set_index(s, EX_CAP_FN, cap.into());
        let (sub_s, tr) = (istr(s, b"submit"), v8::Boolean::new(s, true));
        let _ = call_method(
            s,
            doc,
            "addEventListener",
            &[sub_s.into(), cap.into(), tr.into()],
        );
    }
    if let Some(reset) = mk_cb(s, cb_decl_reset, 0, Some(ex.into())) {
        ex.set_index(s, EX_RESET_FN, reset.into());
        let res_s = istr(s, b"reset");
        let _ = call_method(s, form, "addEventListener", &[res_s.into(), reset.into()]);
    }
    if let Some(sig) = signal_opt
        && let Some(ab) = mk_cb(s, cb_decl_abort, 0, Some(ex.into()))
    {
        let pair = v8::Array::new_with_elements(s, &[Local::new(s, sig).into(), ab.into()]);
        ex.set_index(s, EX_SIGNAL_PAIR, pair.into());
        add_ev_once(s, sig, "abort", ab);
    }
    if let Some(pending) = idx_map(s, st, ST_PENDING) {
        let _ = pending.set(s, form.into(), ex.into());
    }
    set_tool_active(s, g, form, false, true);
    if let Some(btn) = button {
        set_tool_active(s, g, btn, true, true);
    }
    if has_attr(s, form, "toolautosubmit") {
        let entry_vals: Vec<Val> = plan
            .entries
            .iter()
            .map(|e| {
                let ctls_v: Vec<Val> = e.ctls.iter().map(|c| (*c).into()).collect();
                let ctls_arr = v8::Array::new_with_elements(s, &ctls_v);
                let kv: Val = v8_str(s, &e.kind).into();
                v8::Array::new_with_elements(s, &[kv, ctls_arr.into()]).into()
            })
            .collect();
        let entries_v8 = v8::Array::new_with_elements(s, &entry_vals);
        let auto_ctx = v8::Array::new_with_elements(s, &[ex.into(), entries_v8.into()]);
        let _ = schedule_microtask(s, cb_decl_autosubmit, Some(auto_ctx.into()));
    } else if let Some(btn) = button {
        v8::tc_scope!(let tc, s);
        let _ = call_method(tc, btn, "focus", &[]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    Some(prom.into())
}

webidl_cb!(pub(super) fn cb_decl_submit_shadow(scope, args, mut rv) -> Option<()> {
    let ex = as_arr(args.data())?;
    flag_set(scope, ex, EX_FLAGS, EX_FLAG_NAVIGATED, true);
    if let Some(real) = idx_fn(scope, ex, EX_ORIG_SUBMIT) {
        let argv: Vec<Val> = (0..args.length()).map(|i| args.get(i)).collect();
        rv_opt(&mut rv, real.call(scope, args.this().into(), &argv));
    }
});

webidl_cb!(pub(super) fn cb_decl_submit_cap(scope, args) -> Option<()> {
    let (Some(ex), Some(ev)) = (as_arr(args.data()), as_obj(args.get(0))) else {
        return None;
    };
    let form = idx_obj(scope, ex, EX_FORM)?;
    if !get_prop(scope, ev, "target").is_some_and(|t| t.strict_equals(form.into())) {
        return None;
    }
    let btn_ok = idx_obj(scope, ex, EX_BUTTON).is_none_or(|b| {
        get_prop(scope, ev, "submitter").is_some_and(|s| s.strict_equals(b.into()))
    });
    if !(flag_has(scope, ex, EX_FLAGS, EX_FLAG_DRIVING) || btn_ok) {
        if !flag_has(scope, ex, EX_FLAGS, EX_FLAG_SETTLED)
            && let Some(raw_ev) = unwrap_platform_proxy(scope, ev) {
                set_priv_bool(scope, raw_ev, PRIV_SUBMIT_UNRELATED, false);
            }
        return None;
    }
    ex.set_index(scope, EX_EV, ev.into());
    flag_set(scope, ex, EX_FLAGS, EX_FLAG_CLOSED, false);
    {
        v8::tc_scope!(let tc, scope);
        let sk = istr(tc, b"submit");
        if let Some(real) = prop_fn(tc, form, "submit")
            && form.has_own_property(tc, sk.into()) != Some(true) {
                ex.set_index(tc, EX_ORIG_SUBMIT, real.into());
                if let Some(shadow) = mk_cb(tc, cb_decl_submit_shadow, 0, Some(ex.into())) {
                    let mut desc = PropertyDescriptor::new_from_value_writable(shadow.into(), true);
                    desc.set_configurable(true);
                    desc.set_enumerable(false);
                    if form.define_property(tc, sk.into(), &desc) == Some(true) {
                        flag_set(tc, ex, EX_FLAGS, EX_FLAG_SHADOWED, true);
                    }
                }
            }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    if let Some(ev_u) = unwrap_platform_proxy(scope, ev) {
        set_priv_val(scope, ev_u, PRIV_SUBMIT_EX, ex.into());
    }
    let pair = v8::Array::new_with_elements(scope, &[ex.into(), ev.into()]);
    let _ = schedule_microtask(scope, cb_decl_outcome, Some(pair.into()));
});

webidl_cb!(pub(super) fn cb_decl_outcome(scope, global, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let (Some(ex), Some(ev)) = (idx_arr(scope, pair, 0), idx_obj(scope, pair, 1)) else {
        return None;
    };
    flag_set(scope, ex, EX_FLAGS, EX_FLAG_CLOSED, true);
    ex_clear_shadow(scope, ex);
    if flag_has(scope, ex, EX_FLAGS, EX_FLAG_SETTLED) {
        return None;
    }
    let nav: Val = nav_sentinel(scope, global);
    if !prop_bool(scope, ev, "defaultPrevented") {
        ex_settle(scope, global, ex, true, nav);
        return None;
    }
    let Some(resp) = ex.get_index(scope, EX_RESPOND).filter(|v| !v.is_null_or_undefined()) else {
        if flag_has(scope, ex, EX_FLAGS, EX_FLAG_NAVIGATED) {
            ex_settle(scope, global, ex, true, nav);
        } else {
            let err =
                unknown_err(scope, global, "the submit event was canceled without respondWith().");
            ex_settle(scope, global, ex, false, err);
        }
        return None;
    };
    if let Ok(prom) = Local::<v8::Promise>::try_from(resp)
        && let (Some(ok), Some(err)) = (
            mk_cb(scope, cb_decl_respond_ok, 1, Some(ex.into())),
            mk_cb(scope, cb_decl_respond_err, 1, Some(ex.into())),
        ) {
            let _ = prom.then2(scope, ok, err);
        }
});

webidl_cb!(pub(super) fn cb_decl_respond_ok(scope, global, args) {
    if let Some(ex) = as_arr(args.data()) {
        ex_settle(scope, global, ex, true, args.get(0));
    }
});

webidl_cb!(pub(super) fn cb_decl_respond_err(scope, global, args) {
    if let Some(ex) = as_arr(args.data()) {
        let err = unknown_err(scope, global, "the submission was rejected.");
        ex_settle(scope, global, ex, false, err);
    }
});

webidl_cb!(pub(super) fn cb_decl_reset(scope, global, args) {
    if let Some(ex) = as_arr(args.data())
        .filter(|e| !flag_has(scope, *e, EX_FLAGS, EX_FLAG_RESPONDED))
    {
        let st = idx_arr(scope, ex, EX_ST);
        let err = abort_err(scope, global, "the form was reset.", st);
        ex_settle(scope, global, ex, false, err);
    }
});

webidl_cb!(pub(super) fn cb_decl_abort(scope, global, args) {
    if let Some(ex) = as_arr(args.data()) {
        let st = idx_arr(scope, ex, EX_ST);
        let err = dex(scope, global, "The tool invocation was canceled.", "AbortError", st);
        ex_settle(scope, global, ex, false, err);
    }
});

webidl_cb!(pub(super) fn cb_decl_autosubmit(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(ex), Some(entries)) = (idx_arr(scope, ctx, 0), idx_arr(scope, ctx, 1)) else {
        return None;
    };
    if flag_has(scope, ex, EX_FLAGS, EX_FLAG_SETTLED) {
        return None;
    }
    let (Some(st), Some(form)) = (idx_arr(scope, ex, EX_ST), idx_obj(scope, ex, EX_FORM)) else {
        return None;
    };
    let doc = idx_obj(scope, st, ST_DOC)?;
    let caught = {
        v8::tc_scope!(let tc, scope);
        if !prop_bool(tc, form, "isConnected") || !active(tc, doc) {
            let exc = unknown_err(tc, global, "the form was detached.");
            tc.throw_exception(exc);
        } else if check_invalid_entries(tc, global, entries) {
            let exc = unknown_err(tc, global, "the form values fail validation.");
            tc.throw_exception(exc);
        } else {
            flag_set(tc, ex, EX_FLAGS, EX_FLAG_DRIVING, true);
            if let Some(btn) = idx_obj(tc, ex, EX_BUTTON) {
                let _ = call_method(tc, form, "requestSubmit", &[btn.into()]);
            } else {
                let _ = call_method(tc, form, "requestSubmit", &[]);
            }
            let no_ev = ex.get_index(tc, EX_EV).is_none_or(|v| v.is_null_or_undefined());
            if !tc.has_caught() && no_ev {
                let exc = unknown_err(tc, global, "the form did not submit.");
                tc.throw_exception(exc);
            }
        }
        if tc.has_caught() {
            let exc = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            exc
        } else {
            None
        }
    };
    flag_set(scope, ex, EX_FLAGS, EX_FLAG_DRIVING, false);
    if let Some(err) = caught {
        let out = if is_dom_exception_for_realm(scope, global, Some(st), err) {
            err
        } else {
            unknown_err(scope, global, "the form could not be submitted.")
        };
        ex_settle(scope, global, ex, false, out);
    }
});
