//! Phase D1h: CSSStyleDeclaration native binding (Wave 9B-2: `NativeArena<CssDeclState>`).
//!
//! Stores CSS declarations and `!important` flags directly in per-realm Rust
//! `NativeArena<CssDeclState>` (insertion-ordered `Vec<(String, String, bool)>`)
//! with weak V8 finalizer reclamation, eliminating JS `_props` / `_priorities`
//! property-bag objects and V8 FFI round-trips during parsing, mutation, lookup,
//! and CSSOM serialization.

pub(super) mod helpers;
mod serialize;

use serialize::{join_bg_pos_layers, serialize_css_props};

use v8::{self, Local};

use crate::arena::{get_arena_handle, set_arena_handle, ArenaHandle};
use crate::realm_state::{ensure_realm_from_scope, realm_from_scope};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::css_rules_keyframes_d1m::{
    canonicalize_css_decl_value, canonicalize_flex_shorthand, canonicalize_overflow_shorthand,
    contains_var_ci, expand_box_shorthand, format_css_color_read_value, is_css_wide_keyword,
    reconstruct_box_shorthand, shorthand_longhands, split_bg_position_xy, split_css_important,
};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::tail_dom_canvas::alloc_patch_slot;

crate::webidl::v8_util::ext_refs!(=>
    cb_new_css_decl, cb_css_decl_ctor, cb_css_decl_set_property, cb_css_decl_remove_property,
    cb_css_decl_get_property_value, cb_css_decl_get_property_priority, cb_css_decl_csstext_get,
    cb_css_decl_csstext_set, cb_css_decl_length_get, cb_css_decl_item,
);

use super::v8_util::{
    as_obj, prop_fn, prop_obj, prop_str, read_slot_obj, set_prop_bool, webidl_cb,
};

// ============================================================================
// 1. Native Rust CSS declaration storage (`NativeArena<CssDeclState>`)
// ============================================================================

/// Pure-Rust CSS declaration list backing a `CSSStyleDeclaration` instance.
///
/// Entries preserve exact CSSOM insertion order as `(property_name, value, important)`.
#[derive(Default)]
pub(crate) struct CssDeclState {
    pub(crate) entries: Vec<(String, String, bool)>,
}

impl CssDeclState {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub(crate) fn key_at(&self, idx: usize) -> Option<&str> {
        self.entries.get(idx).map(|e| e.0.as_str())
    }

    #[inline]
    pub(crate) fn contains_key(&self, k: &str) -> bool {
        self.entries.iter().any(|e| e.0 == k)
    }

    #[inline]
    pub(crate) fn get(&self, k: &str) -> Option<&str> {
        self.entries.iter().find(|e| e.0 == k).map(|e| e.1.as_str())
    }

    #[inline]
    pub(crate) fn is_important(&self, k: &str) -> bool {
        self.entries.iter().find(|e| e.0 == k).is_some_and(|e| e.2)
    }

    fn remove(&mut self, k: &str) -> bool {
        if let Some(idx) = self.entries.iter().position(|e| e.0 == k) {
            self.entries.remove(idx);
            true
        } else {
            false
        }
    }

    fn remove_all_non_custom(&mut self) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.0.starts_with("--"));
        self.entries.len() != before
    }

    /// Clear pending-substitution (`var(...)`) shorthands that own `key`, returning
    /// `false` if an `!important` owning shorthand blocks a non-important write.
    fn clear_owning_var_shorthands(
        &mut self,
        key: &str,
        is_important: bool,
        respect_existing_important: bool,
    ) -> bool {
        for &sh in helpers::owning_shorthands_for(key) {
            if let Some(idx) = self.entries.iter().position(|e| e.0 == sh) {
                let sh_imp = self.entries[idx].2;
                if respect_existing_important && sh_imp && !is_important {
                    return false;
                }
                if contains_var_ci(&self.entries[idx].1) {
                    self.entries.remove(idx);
                }
            }
        }
        true
    }

    fn needs_logical_group_move(&self, key: &str) -> bool {
        let Some((gid, is_log)) = helpers::logical_prop_group(key) else {
            return false;
        };
        let mut seen_key = false;
        for (ks, _, _) in &self.entries {
            if ks == key {
                seen_key = true;
            } else if seen_key
                && helpers::logical_prop_group(ks).is_some_and(|(g, l)| g == gid && l != is_log)
            {
                return true;
            }
        }
        false
    }

    /// Set one property/priority slot, returning whether the stored value,
    /// priority, or logical declaration order changed.
    fn set_one_slot(
        &mut self,
        key: &str,
        val_str: &str,
        is_important: bool,
        respect_existing_important: bool,
        move_on_redeclare: bool,
    ) -> bool {
        if !self.clear_owning_var_shorthands(key, is_important, respect_existing_important) {
            return false;
        }
        let existing_idx = self.entries.iter().position(|e| e.0 == key);
        let was_imp = existing_idx.is_some_and(|i| self.entries[i].2);
        if respect_existing_important && was_imp && !is_important {
            return false;
        }
        let same = existing_idx
            .is_some_and(|i| self.entries[i].1 == val_str && self.entries[i].2 == is_important);
        let should_move =
            existing_idx.is_some() && (move_on_redeclare || self.needs_logical_group_move(key));
        if same && !should_move {
            return false;
        }
        if let Some(i) = existing_idx {
            if should_move {
                self.entries.remove(i);
                self.entries
                    .push((key.to_string(), val_str.to_string(), is_important));
            } else {
                self.entries[i].1.clear();
                self.entries[i].1.push_str(val_str);
                self.entries[i].2 = is_important;
            }
        } else {
            self.entries
                .push((key.to_string(), val_str.to_string(), is_important));
        }
        true
    }

    fn try_expand_shorthand(
        &mut self,
        k_str: &str,
        val_trim: &str,
        is_important: bool,
        from_block: bool,
    ) -> Option<bool> {
        if contains_var_ci(val_trim) {
            return None;
        }
        let clear_and_set_pairs = |st: &mut Self, pairs: &[(&str, &str)]| -> bool {
            if !from_block {
                st.remove(k_str);
            }
            let mut ch = false;
            for &(lh, lv) in pairs {
                ch |= st.set_one_slot(lh, lv, is_important, from_block, from_block);
            }
            ch
        };
        if k_str == "overflow" {
            return Some(
                canonicalize_overflow_shorthand(val_trim).is_some_and(|(ox, oy)| {
                    clear_and_set_pairs(self, &[("overflow-x", &ox), ("overflow-y", &oy)])
                }),
            );
        }
        if k_str == "background-position" {
            return Some(split_bg_position_xy(val_trim).is_some_and(|(bx, by)| {
                clear_and_set_pairs(
                    self,
                    &[
                        ("background-position-x", &bx),
                        ("background-position-y", &by),
                    ],
                )
            }));
        }
        if k_str == "flex" {
            return Some(
                canonicalize_flex_shorthand(val_trim).is_some_and(|(g, s, b)| {
                    clear_and_set_pairs(
                        self,
                        &[("flex-grow", &g), ("flex-shrink", &s), ("flex-basis", &b)],
                    )
                }),
            );
        }
        if let Some(expanded) = expand_box_shorthand(k_str, val_trim) {
            let Some(pairs) = expanded else {
                return Some(false);
            };
            let _ = self.clear_owning_var_shorthands(k_str, is_important, from_block);
            let refs: Vec<(&str, &str)> = pairs.iter().map(|(lh, lv)| (*lh, lv.as_str())).collect();
            return Some(clear_and_set_pairs(self, &refs));
        }
        None
    }

    fn parse_css_str(&mut self, text: &str, rule_kind: Option<&str>, is_fresh: bool) {
        if !is_fresh {
            self.entries.clear();
        }
        if text.is_empty() {
            return;
        }
        for decl in super::css_rules_parse_d1m::split_css_decls(text) {
            let Some(colon) = decl.find(':') else {
                continue;
            };
            if colon == 0 {
                continue;
            }
            let raw_k = decl[..colon].trim();
            if raw_k.contains('{')
                || raw_k.contains('}')
                || raw_k.contains('&')
                || raw_k.contains('@')
                || raw_k.bytes().any(|b| b.is_ascii_whitespace())
            {
                continue;
            }
            let raw_after_colon = &decl[colon + 1..];
            let k_str = normalize_css_prop_name(raw_k, true);
            if k_str.is_empty()
                || !helpers::is_known_css_property(&k_str, rule_kind)
                || !helpers::prop_allowed_in_rule_kind(rule_kind, &k_str)
            {
                continue;
            }
            let (raw_v, is_important) = if k_str.starts_with("--") {
                let (stripped, imp) = split_css_important(raw_after_colon);
                if stripped.is_empty() {
                    (" ", imp)
                } else {
                    (stripped, imp)
                }
            } else {
                let raw_v_full = raw_after_colon.trim();
                if raw_v_full.is_empty() {
                    continue;
                }
                let (rv, imp) = split_css_important(raw_v_full);
                if rv.is_empty() {
                    continue;
                }
                (rv, imp)
            };
            if self
                .try_expand_shorthand(&k_str, raw_v, is_important, true)
                .is_some()
            {
                continue;
            }
            let Some(mut canon_v) = canonicalize_css_decl_value(&k_str, raw_v) else {
                continue;
            };
            if rule_kind == Some("style-ext")
                && (k_str == "color" || k_str.ends_with("-color"))
                && raw_v.trim().starts_with('#')
            {
                canon_v = raw_v.trim().to_string();
            }
            if super::css_dom_d1e::css_decl_accepted_rust(&k_str, &canon_v) {
                let clear_lhs: &[&str] = if k_str == "background" {
                    &[
                        "background-color",
                        "background-image",
                        "background-position",
                        "background-position-x",
                        "background-position-y",
                        "background-repeat",
                        "background-size",
                        "background-attachment",
                        "background-origin",
                        "background-clip",
                    ]
                } else if contains_var_ci(&canon_v) {
                    shorthand_longhands(&k_str).unwrap_or(&[])
                } else {
                    &[]
                };
                for &lh in clear_lhs {
                    if !self.is_important(lh) || is_important {
                        self.remove(lh);
                    }
                }
                let _ = self.set_one_slot(&k_str, &canon_v, is_important, true, true);
            }
        }
    }

    fn read_prop_value(&self, k_str: &str) -> String {
        if let Some(v) = self.get(k_str).filter(|v| !v.is_empty()) {
            return v.to_string();
        }
        if k_str == "overflow" {
            if let (Some(xs), Some(ys)) = (self.get("overflow-x"), self.get("overflow-y")) {
                if self.is_important("overflow-x") == self.is_important("overflow-y")
                    && !xs.is_empty()
                    && !ys.is_empty()
                {
                    return if xs == ys {
                        xs.to_string()
                    } else {
                        format!("{xs} {ys}")
                    };
                }
            }
        }
        if k_str == "background-position" {
            if let (Some(xs), Some(ys)) = (
                self.get("background-position-x"),
                self.get("background-position-y"),
            ) {
                if self.is_important("background-position-x")
                    == self.is_important("background-position-y")
                    && !xs.is_empty()
                    && !ys.is_empty()
                {
                    return join_bg_pos_layers(xs, ys);
                }
            }
            if let Some(bgs) = self.get("background") {
                if let Some((bx, by)) = helpers::extract_bg_shorthand_position(bgs) {
                    return join_bg_pos_layers(&bx, &by);
                }
            }
            return String::new();
        }
        if k_str == "background-position-x" || k_str == "background-position-y" {
            if let Some(bgs) = self.get("background") {
                if let Some((bx, by)) = helpers::extract_bg_shorthand_position(bgs) {
                    return if k_str == "background-position-x" {
                        bx
                    } else {
                        by
                    };
                }
            }
            return String::new();
        }
        if k_str == "flex" {
            if let (Some(gs), Some(ss), Some(bs)) = (
                self.get("flex-grow"),
                self.get("flex-shrink"),
                self.get("flex-basis"),
            ) {
                let pg = self.is_important("flex-grow");
                if pg == self.is_important("flex-shrink")
                    && pg == self.is_important("flex-basis")
                    && !gs.is_empty()
                    && !ss.is_empty()
                    && !bs.is_empty()
                {
                    let any_wide = is_css_wide_keyword(gs)
                        || is_css_wide_keyword(ss)
                        || is_css_wide_keyword(bs);
                    if any_wide {
                        return if gs == ss && ss == bs {
                            gs.to_string()
                        } else {
                            String::new()
                        };
                    }
                    return format!("{gs} {ss} {bs}");
                }
            }
        }
        if let Some(lhs) = shorthand_longhands(k_str) {
            if !matches!(k_str, "overflow" | "flex" | "background-position") {
                let p0 = self.is_important(lhs[0]);
                let mut vals: Vec<&str> = Vec::with_capacity(lhs.len());
                for &lh in lhs {
                    if self.is_important(lh) != p0 {
                        return String::new();
                    }
                    let Some(s) = self.get(lh).filter(|s| !s.is_empty()) else {
                        return String::new();
                    };
                    vals.push(s);
                }
                let any_wide = vals.iter().any(|v| is_css_wide_keyword(v));
                if any_wide && !vals.iter().all(|v| v == &vals[0]) {
                    return String::new();
                }
                return reconstruct_box_shorthand(&vals);
            }
        }
        String::new()
    }
}

fn normalize_css_prop_name(raw_k: &str, from_css_block: bool) -> String {
    let t = raw_k.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.starts_with("--") {
        return if t.len() > 2 {
            t.to_string()
        } else {
            String::new()
        };
    }
    if from_css_block {
        return t.to_ascii_lowercase();
    }
    let starts_upper = t.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
    let is_vendor_pascal = t.starts_with("Webkit") || t.starts_with("Moz");
    if t.contains('-')
        || t.bytes().all(|b| !b.is_ascii_lowercase())
        || (starts_upper && !is_vendor_pascal)
    {
        return t.to_ascii_lowercase();
    }
    super::css_dom_d1e::camel_to_kebab(t)
}

fn decl_rule_kind(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) -> Option<String> {
    prop_str(scope, raw, "_ruleKind").filter(|s| !s.is_empty())
}

// ============================================================================
// 2. Private slots & NativeArena handle helpers
// ============================================================================

const PRIV_DECL_HANDLE: &str = "diting:css_decl_handle";
const PRIV_DECL_OWNER: &str = "diting:css_decl_owner";
const PRIV_DECL_LAST: &str = "diting:css_decl_last";
const PRIV_DECL_PROTO: &str = "diting:css_decl_proto";
const PRIV_DECL_CSSTEXT: &str = "diting:decl_csstext_cache";

fn decl_priv<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

fn attach_decl_state(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    state: CssDeclState,
) -> Option<ArenaHandle> {
    let realm = ensure_realm_from_scope(scope)?;
    let handle = realm.css_decls.borrow_mut().alloc(scope, raw, state);
    let pk = decl_priv(scope, PRIV_DECL_HANDLE);
    set_arena_handle(scope, raw, pk, handle);
    Some(handle)
}

pub(super) fn with_decl_state<R>(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    f: impl FnOnce(&CssDeclState) -> R,
) -> Option<R> {
    let raw = super::dispatch::unwrap_platform_proxy(scope, obj)?;
    let pk = decl_priv(scope, PRIV_DECL_HANDLE);
    let handle = get_arena_handle(scope, raw, pk)?;
    let realm = realm_from_scope(scope)?;
    let arena = realm.css_decls.borrow();
    arena.get(handle).map(f)
}

fn with_decl_state_mut<R>(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    f: impl FnOnce(&mut CssDeclState) -> R,
) -> Option<R> {
    let raw = super::dispatch::unwrap_platform_proxy(scope, obj)?;
    let pk = decl_priv(scope, PRIV_DECL_HANDLE);
    let handle = get_arena_handle(scope, raw, pk)?;
    let realm = realm_from_scope(scope)?;
    let mut arena = realm.css_decls.borrow_mut();
    arena.get_mut(handle).map(f)
}

pub(super) fn css_decl_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = decl_priv(scope, PRIV_DECL_PROTO);
    global.get_private(scope, pk).and_then(as_obj)
}

pub(super) fn has_decl_state(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) -> bool {
    let pk = decl_priv(scope, PRIV_DECL_HANDLE);
    get_arena_handle(scope, raw, pk).is_some()
}

pub(super) fn decl_has_owner(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) -> bool {
    let pk = decl_priv(scope, PRIV_DECL_OWNER);
    raw.get_private(scope, pk)
        .is_some_and(|v| v.is_object() && !v.is_null())
}

fn decl_owner_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = decl_priv(scope, PRIV_DECL_OWNER);
    raw.get_private(scope, pk)
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
}

// ============================================================================
// 3. Attribute pull / push sync
// ============================================================================

pub(super) fn css_decl_pull(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let Some(owner) = decl_owner_obj(scope, raw) else {
        return;
    };
    let pk_last = decl_priv(scope, PRIV_DECL_LAST);
    let last_v = raw.get_private(scope, pk_last);
    if let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, owner) {
        if nid >= 0 {
            if let Some(attr_opt) =
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.get_attribute(nid, "style"))
            {
                let unchanged = match (&attr_opt, last_v) {
                    (None, None) => true,
                    (None, Some(lv)) => lv.is_null_or_undefined(),
                    (Some(cur), Some(lv)) if lv.is_string() => {
                        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 256];
                        Local::<v8::String>::try_from(lv)
                            .ok()
                            .is_some_and(|ls| ls.to_rust_cow_lossy(scope, &mut buf) == cur.as_str())
                    }
                    _ => false,
                };
                if unchanged {
                    return;
                }
                let rk = decl_rule_kind(scope, raw);
                let _ = with_decl_state_mut(scope, raw, |st| {
                    st.parse_css_str(attr_opt.as_deref().unwrap_or(""), rk.as_deref(), false);
                });
                let next_last: Local<v8::Value> = match attr_opt {
                    Some(s) => v8_str(scope, &s).into(),
                    None => v8::null(scope).into(),
                };
                let _ = raw.set_private(scope, pk_last, next_last);
                return;
            }
        }
    }
    let sk = v8_str(scope, "style");
    let Some(attr) = call_method(scope, owner, "getAttribute", &[sk.into()]) else {
        return;
    };
    if let Some(last) = last_v {
        if attr.strict_equals(last) {
            return;
        }
    }
    let rk = decl_rule_kind(scope, raw);
    let text = if attr.is_null_or_undefined() || !attr.boolean_value(scope) {
        String::new()
    } else {
        attr.to_rust_string_lossy(scope)
    };
    let _ = with_decl_state_mut(scope, raw, |st| {
        st.parse_css_str(&text, rk.as_deref(), false);
    });
    let _ = raw.set_private(scope, pk_last, attr);
}

fn decl_csstext_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    decl_priv(scope, PRIV_DECL_CSSTEXT)
}

fn css_decl_push(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let pk = decl_csstext_priv(scope);
    let _ = raw.delete_private(scope, pk);
    let Some(owner) = decl_owner_obj(scope, raw) else {
        if let Some(rule) = get_prop(scope, raw, "_parentRule")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(as_obj)
        {
            if let Some(sheet) = get_prop(scope, rule, "parentStyleSheet")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(as_obj)
            {
                let tr = v8::Boolean::new(scope, true);
                install_hidden_val(scope, sheet, "_cssomEdited", tr.into());
                let _ = call_method(scope, sheet, "_cssomChanged", &[]);
            }
        }
        return;
    };
    let Some((text, is_display_none)) = with_decl_state(scope, raw, |st| {
        let text = serialize_css_props(&st.entries);
        let disp_none = st
            .get("display")
            .is_some_and(|v| v.eq_ignore_ascii_case("none"));
        (text, disp_none)
    }) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let tv = v8_str(scope, &text);
    let pk_last = decl_priv(scope, PRIV_DECL_LAST);
    let _ = raw.set_private(scope, pk_last, tv.into());
    let sk = v8_str(scope, "style");
    // CSSOM §6.7.2: updating the style attribute ALWAYS writes `setAttribute("style", text)`
    // (including `""`), never removing the attribute.
    let _ = call_method(scope, owner, "setAttribute", &[sk.into(), tv.into()]);
    // HTML §6.6.3: setting `display: none` on the focused element or an ancestor clears focus.
    if is_display_none {
        if let Some(doc) = prop_obj(scope, global, "document") {
            if let Some(ae) =
                get_prop(scope, doc, "activeElement").filter(|v| v.is_object() && !v.is_null())
            {
                let hidden_focus = ae.strict_equals(owner.into())
                    || call_method(scope, owner, "contains", &[ae])
                        .is_some_and(|v| v.boolean_value(scope));
                if hidden_focus {
                    let _ = crate::dom_host::with_dom_host_ref(scope, |h| {
                        h.set_focus_visible(-1, false, false, -1)
                    });
                    let sf = v8_str(scope, "set_focus");
                    let emp = v8_str(scope, "");
                    let _ = call_global(
                        scope,
                        global,
                        "_domCmd",
                        &[sf.into(), emp.into(), emp.into()],
                    );
                }
            }
        }
    }
}

// ============================================================================
// 4. Construction & WebIDL callbacks
// ============================================================================

pub(super) fn create_rule_decl_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: &str,
    parent_rule: Local<'_, v8::Object>,
    rule_kind: &str,
) -> Option<Local<'s, v8::Object>> {
    let proto = css_decl_proto(scope, global)?;
    let raw = v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[]);
    let pk_owner = decl_priv(scope, PRIV_DECL_OWNER);
    let nl: Local<v8::Value> = v8::null(scope).into();
    let _ = raw.set_private(scope, pk_owner, nl);
    let rk_opt = (!rule_kind.is_empty()).then_some(rule_kind);
    if let Some(rk) = rk_opt {
        let rkv = v8_str(scope, rk);
        let rkk = v8_str(scope, "_ruleKind");
        let _ = raw.define_own_property(
            scope,
            rkk.into(),
            rkv.into(),
            v8::PropertyAttribute::DONT_ENUM,
        );
        if rk == "font-face" {
            let tag = v8::Symbol::get_to_string_tag(scope);
            let tv = v8_str(scope, "CSSFontFaceDescriptors");
            let mut td = v8::PropertyDescriptor::new_from_value_writable(tv.into(), false);
            td.set_enumerable(false);
            td.set_configurable(true);
            let _ = raw.define_property(scope, tag.into(), &td);
        }
    }
    let mut state = CssDeclState::default();
    if !text.is_empty() {
        state.parse_css_str(text, rk_opt, true);
    }
    let _ = attach_decl_state(scope, raw, state);
    let prk = v8_str(scope, "_parentRule");
    let _ = raw.define_own_property(
        scope,
        prk.into(),
        parent_rule.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    super::css_dom_d1e::wrap_style_proxy_direct(scope, global, raw)
}

webidl_cb!(fn cb_new_css_decl(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(ctrl) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(ctor) = get_prop(scope, global, "CSSStyleDeclaration")
        .ok_or(())
        .and_then(|v| Local::<v8::Function>::try_from(v).map_err(|_| ()))
    else {
        return;
    };
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, ctrl, "mint", tr.into());
    let inst = ctor.new_instance(scope, &[args.get(0)]);
    set_prop(scope, ctrl, "mint", fl.into());
    if let Some(o) = inst {
        rv.set(o.into());
    }
});

webidl_cb!(fn cb_css_decl_ctor(scope, global, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let minted = read_slot_obj(scope, global, slot)
        .and_then(|c| get_prop(scope, c, "mint"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !minted {
        throw_type_error(
            scope,
            "Failed to construct 'CSSStyleDeclaration': Illegal constructor",
        );
        return;
    }
    let this = args.this();
    let _ = attach_decl_state(scope, this, CssDeclState::default());
    let owner = args.get(0);
    let owner_v: Local<v8::Value> = if owner.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        owner
    };
    let pk_owner = decl_priv(scope, PRIV_DECL_OWNER);
    let _ = this.set_private(scope, pk_owner, owner_v);
    if !owner_v.is_null() {
        let pk_last = decl_priv(scope, PRIV_DECL_LAST);
        let nl: Local<v8::Value> = v8::null(scope).into();
        let _ = this.set_private(scope, pk_last, nl);
    }
});

fn require_css_decl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        super::convert::illegal_invocation(scope);
        return None;
    };
    if !has_decl_state(scope, raw)
        && !super::value_families::is_instance_of_global(
            scope,
            global,
            raw.into(),
            "CSSStyleDeclaration",
        )
    {
        super::convert::illegal_invocation(scope);
        return None;
    }
    Some(raw)
}

pub(super) fn set_property_direct(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    raw: Local<'_, v8::Object>,
    name_raw: &str,
    val: Local<'_, v8::Value>,
) {
    set_property_core(scope, raw, name_raw, val, None);
}

fn set_property_core(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    name_raw: &str,
    val: Local<'_, v8::Value>,
    prio_arg: Option<Local<'_, v8::Value>>,
) {
    css_decl_pull(scope, raw);
    if !has_decl_state(scope, raw) {
        return;
    }
    let k_str = normalize_css_prop_name(name_raw, false);
    let rk = decl_rule_kind(scope, raw);
    if k_str.is_empty()
        || !helpers::is_known_css_property(&k_str, rk.as_deref())
        || !helpers::prop_allowed_in_rule_kind(rk.as_deref(), &k_str)
    {
        return;
    }
    // WebIDL `[LegacyNullToEmptyString] DOMString value`:
    // `null` -> `""` (removes property), while `undefined` -> `"undefined"`
    // (invalid no-op for standard properties; literal `"undefined"` for `--*`).
    // Coerce all JS arguments BEFORE borrowing `NativeArena<CssDeclState>`.
    let is_empty_remove =
        val.is_null() || (val.is_string() && val.to_rust_string_lossy(scope).is_empty());
    let changed = if is_empty_remove {
        with_decl_state_mut(scope, raw, |st| {
            if k_str == "all" {
                st.remove_all_non_custom()
            } else {
                let mut ch = st.remove(&k_str);
                if let Some(lhs) = shorthand_longhands(&k_str) {
                    for &lh in lhs {
                        ch |= st.remove(lh);
                    }
                }
                ch
            }
        })
        .unwrap_or(false)
    } else {
        // CSSOM §6.7.2: priority must be "" or ASCII case-insensitive "important",
        // otherwise setProperty returns without modifying the declaration.
        let is_important = match prio_arg {
            None => false,
            Some(pa) if pa.is_undefined() || pa.is_null() => false,
            Some(pa) => {
                let p_str = pa.to_rust_string_lossy(scope);
                if p_str.is_empty() {
                    false
                } else if p_str.eq_ignore_ascii_case("important") {
                    true
                } else {
                    return;
                }
            }
        };
        let Some(v_js) = val.to_string(scope) else {
            return;
        };
        let v_str = v_js.to_rust_string_lossy(scope);
        // CSSOM §6.7.2: `!important` in the value argument of setProperty is invalid
        // for standard properties and must be ignored.
        if !k_str.starts_with("--") && split_css_important(&v_str).1 {
            return;
        }
        with_decl_state_mut(scope, raw, |st| {
            if let Some(sh_changed) =
                st.try_expand_shorthand(&k_str, v_str.trim(), is_important, false)
            {
                return sh_changed;
            }
            let Some(canon_str) = canonicalize_css_decl_value(&k_str, &v_str) else {
                return false;
            };
            let final_str = if k_str == "font-family" {
                let Some(ff) = super::css_dom_d1e::canon_font_family(&canon_str) else {
                    return false;
                };
                ff
            } else {
                canon_str
            };
            if !super::css_dom_d1e::css_decl_accepted_rust(&k_str, &final_str) {
                return false;
            }
            if contains_var_ci(&final_str) {
                if let Some(lhs) = shorthand_longhands(&k_str) {
                    for &lh in lhs {
                        st.remove(lh);
                    }
                }
            }
            st.set_one_slot(&k_str, &final_str, is_important, false, false)
        })
        .unwrap_or(false)
    };
    if changed {
        css_decl_push(scope, raw);
    }
}

webidl_cb!(fn cb_css_decl_set_property(scope, args) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CSSStyleDeclaration",
        "setProperty",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    set_property_core(scope, raw, &name_raw, args.get(1), Some(args.get(2)));
});

webidl_cb!(fn cb_css_decl_remove_property(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "removeProperty",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(&name_raw, false);
    if k_str.is_empty() {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let Some((changed, old_str)) = with_decl_state_mut(scope, raw, |st| {
        if k_str == "all" {
            return (st.remove_all_non_custom(), String::new());
        }
        let old = st.read_prop_value(&k_str);
        let mut ch = st.remove(&k_str);
        if let Some(lhs) = shorthand_longhands(&k_str) {
            for &lh in lhs {
                ch |= st.remove(lh);
            }
        }
        (ch, old)
    }) else {
        rv.set(v8::String::empty(scope).into());
        return;
    };
    if changed {
        css_decl_push(scope, raw);
    }
    rv.set(v8_str(scope, &old_str).into());
});

pub(super) fn get_property_value_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    raw_decl: Local<'_, v8::Object>,
    name_raw: &str,
) -> Local<'s, v8::String> {
    css_decl_pull(scope, raw_decl);
    let k_str = normalize_css_prop_name(name_raw, false);
    if k_str.is_empty() {
        return v8::String::empty(scope);
    }
    let Some(raw_val) = with_decl_state(scope, raw_decl, |st| st.read_prop_value(&k_str)) else {
        return v8::String::empty(scope);
    };
    if raw_val.is_empty() {
        return v8::String::empty(scope);
    }
    let formatted = format_css_color_read_value(&k_str, &raw_val);
    v8_str(scope, &formatted)
}

webidl_cb!(fn cb_css_decl_get_property_value(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "getPropertyValue",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw_decl) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw_decl);
    if !has_decl_state(scope, raw_decl) {
        if this.is_proxy() {
            if let Some(f) = prop_fn(scope, this, "getPropertyValue") {
                if let Some(res) = f.call(scope, this.into(), &[args.get(0)]) {
                    rv.set(res);
                    return;
                }
            }
        }
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(&name_raw, false);
    if k_str.is_empty() {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let raw_val = with_decl_state(scope, raw_decl, |st| st.read_prop_value(&k_str))
        .unwrap_or_default();
    if raw_val.is_empty() {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let formatted = format_css_color_read_value(&k_str, &raw_val);
    let out = v8_str(scope, &formatted);
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_get_property_priority(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "getPropertyPriority",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(raw) = require_css_decl(scope, global, args.this()) else {
        return;
    };
    css_decl_pull(scope, raw);
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(&name_raw, false);
    let is_imp = with_decl_state(scope, raw, |st| {
        if let Some(lhs) = shorthand_longhands(&k_str) {
            if lhs.iter().all(|lh| st.is_important(lh)) {
                return true;
            }
        }
        st.is_important(&k_str)
    })
    .unwrap_or(false);
    let out = if is_imp {
        v8_str(scope, "important")
    } else {
        v8::String::empty(scope)
    };
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_csstext_get(scope, global, args, mut rv) {
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let is_rule_decl = !decl_has_owner(scope, raw);
    if is_rule_decl {
        let pk = decl_csstext_priv(scope);
        if let Some(cached) = raw.get_private(scope, pk).filter(|v| v.is_string()) {
            rv.set(cached);
            return;
        }
    }
    let text = with_decl_state(scope, raw, |st| serialize_css_props(&st.entries))
        .unwrap_or_default();
    let out = v8_str(scope, &text);
    if is_rule_decl {
        let pk = decl_csstext_priv(scope);
        let _ = raw.set_private(scope, pk, out.into());
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_csstext_set(scope, global, args) {
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    let val = args.get(0);
    let text = if val.is_null_or_undefined() || !val.boolean_value(scope) {
        String::new()
    } else {
        val.to_rust_string_lossy(scope)
    };
    let rk = decl_rule_kind(scope, raw);
    let _ = with_decl_state_mut(scope, raw, |st| {
        st.parse_css_str(&text, rk.as_deref(), false);
    });
    css_decl_push(scope, raw);
});

webidl_cb!(fn cb_css_decl_length_get(scope, global, args, mut rv) {
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let len = with_decl_state(scope, raw, |st| st.len() as u32).unwrap_or(0);
    let out = v8::Integer::new_from_unsigned(scope, len);
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_item(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "item",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let idx = args.get(0).uint32_value(scope);
    let key = idx.and_then(|i| {
        with_decl_state(scope, raw, |st| st.key_at(i as usize).map(str::to_string)).flatten()
    });
    let out: Local<v8::Value> = match key {
        Some(s) => v8_str(scope, &s).into(),
        None => v8::String::empty(scope).into(),
    };
    rv.set(out);
});

pub fn install_css_style_decl(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ctrl = v8::Object::new(scope);
    set_prop_bool(scope, ctrl, "mint", false);
    let ctrl_slot = alloc_patch_slot(scope, global, ctrl.into());
    let ctrl_v: Local<v8::Value> = v8::Integer::new(scope, ctrl_slot).into();

    let ctor = mk_ctor(scope, cb_css_decl_ctor, "CSSStyleDeclaration", 0, ctrl_v);
    if let Some(proto) = prop_obj(scope, ctor.into(), "prototype") {
        let pk_proto = decl_priv(scope, PRIV_DECL_PROTO);
        let _ = global.set_private(scope, pk_proto, proto.into());
        crate::webidl_methods!(
            scope,
            proto,
            [
                ("setProperty", cb_css_decl_set_property, 2),
                ("removeProperty", cb_css_decl_remove_property, 1),
                ("getPropertyValue", cb_css_decl_get_property_value, 1),
                ("getPropertyPriority", cb_css_decl_get_property_priority, 0),
                ("item", cb_css_decl_item, 1),
            ]
        );
        crate::webidl_accessors!(
            scope,
            proto,
            [
                (
                    "cssText",
                    get = cb_css_decl_csstext_get,
                    set = cb_css_decl_csstext_set
                ),
                ("length", get = cb_css_decl_length_get),
            ]
        );
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    let f_new = mk_fn(scope, cb_new_css_decl, "_newCssDecl", 1, ctrl_v);
    let k = v8_str(scope, "__diting_newCssDecl");
    let mut d = v8::PropertyDescriptor::new_from_value_writable(f_new.into(), true);
    d.set_enumerable(false);
    d.set_configurable(true);
    let _ = global.define_property(scope, k.into(), &d);

    set_prop(scope, global, "CSSStyleDeclaration", ctor.into());
    install_hidden_val(scope, global, "_newCssDecl", f_new.into());
}
