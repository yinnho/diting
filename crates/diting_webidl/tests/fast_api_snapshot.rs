//! Isolated-process full V8 snapshot bake + Track C Fast API / DOM runtime
//! regression test (runs in its own integration-test binary so `init_runtime()`
//! registers all external references and native faces before V8 starts).

use std::rc::Rc;

use diting_dom::DomTree;
use diting_runtime::v8;
use diting_runtime::vm::Vm;
use diting_webidl::layout_host::{
    DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
    LayoutStyleHost, RegisteredPropReply, WritePlacement,
};

struct NoopLayoutHost;

impl LayoutStyleHost for NoopLayoutHost {
    fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
        (0.0, 0.0)
    }
    fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
        false
    }
    fn has_layout_observers(&self) -> bool {
        false
    }
    fn invalidate_layout(&self, _: bool) {}
    fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
    fn csp_meta(&self, _: Option<&str>) -> bool {
        false
    }
    fn set_viewport(&self, _: f32, _: f32) {}
    fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
    fn document_base_url(&self) -> String {
        "https://example.test/".to_string()
    }
    fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
        Vec::new()
    }
    fn computed_style_prop(&self, _: i32, _: &str) -> String {
        String::new()
    }
    fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
        None
    }
    fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
        None
    }
    fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
        String::new()
    }
    fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
        Vec::new()
    }
    fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
        RegisteredPropReply::Entries(Vec::new())
    }
    fn css_zoom(&self, _: i32) -> f64 {
        1.0
    }
    fn anim_candidate_selectors(&self) -> Option<(String, String)> {
        None
    }
    fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
    fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
        None
    }
    fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
        None
    }
    fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
        None
    }
    fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
        None
    }
    fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
        None
    }
    fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
        None
    }
    fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
        Some((1280.0, 720.0))
    }
    fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
        DomFallbackBoxGeom::default()
    }
    fn is_viewport_fixed(&self, _: i32) -> bool {
        false
    }
    fn is_scroll_container(&self, _: i32, _: &str) -> bool {
        false
    }
    fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
        None
    }
    fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
        None
    }
    fn paint_order(&self) -> Vec<i32> {
        Vec::new()
    }
    fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
        None
    }
    fn observer_geom_stamp(&self) -> String {
        "0".to_string()
    }
    fn inner_text(&self, _: i32) -> Option<String> {
        None
    }
    fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
        None
    }
    fn font_validate(&self, _: u64, _: &str) -> bool {
        false
    }
    fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
    fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
        Vec::new()
    }
}

fn bake_full_webidl_snapshot() -> &'static [u8] {
    static BLOB: std::sync::OnceLock<&'static [u8]> = std::sync::OnceLock::new();
    BLOB.get_or_init(|| {
        diting_webidl::init_runtime();
        let hooks: &[(&str, diting_runtime::SnapshotHook)] = &[("", |cs, global| {
            diting_webidl::webidl::install_core_bootstrap(cs, global);
            diting_webidl::webidl::install_dom_core(cs, global);
            diting_webidl::webidl::install_html_core(cs, global);
            diting_webidl::webidl::install_streams_and_async(cs, global);
            diting_webidl::webidl::install_cssom_and_elements(cs, global);
            diting_webidl::webidl::install_fetch_and_forms_early(cs, global);
            diting_webidl::webidl::install_persona_and_timers(cs, global);
            diting_webidl::webidl::install_canvas_and_media_early(cs, global);
            diting_webidl::webidl::install_workers_iframes_storage(cs, global);
            diting_webidl::webidl::install_dom_html_apis(cs, global);
            diting_webidl::webidl::install_crypto_net_perf(cs, global);
            diting_webidl::webidl::apply_surface_stage(cs, global);
            diting_webidl::webidl::apply_interface_sweep_stage(cs, global);
            diting_webidl::webidl::install_cssom_svg_gaps(cs, global);
            diting_webidl::webidl::install_tail_and_security(cs, global);
            diting_webidl::webidl::apply_prototype_ladders_and_mixins(cs, global);
            diting_webidl::webidl::apply_final_chrome_shape(cs, global);
        })];
        let bytes = diting_runtime::vm::create_snapshot_with_hooks(&[], &[], hooks);
        Box::leak(bytes.into_boxed_slice())
    })
}

fn eval_str(vm: &mut Vm, code: &str) -> String {
    vm.with_scope(|scope| {
        v8::tc_scope!(let tc, scope);
        let src = v8::String::new(tc, code).unwrap();
        let script = v8::Script::compile(tc, src, None).expect("compile");
        match script.run(tc) {
            Some(v) => v.to_rust_string_lossy(tc),
            None => {
                let msg = tc
                    .exception()
                    .map(|e| e.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| "<no exception>".to_string());
                panic!("JS threw: {msg}");
            }
        }
    })
}

#[test]
fn full_snapshot_bake_restore_and_track_c_runtime() {
    let blob = bake_full_webidl_snapshot();
    assert!(!blob.is_empty());

    let mut vm = Vm::from_snapshot(blob).expect("restore V8 snapshot");
    let dom = DomTree::new();
    let html =
        dom.new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
    let head =
        dom.new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
    let body =
        dom.new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
    dom.append_child(dom.document(), html);
    dom.append_child(html, head);
    dom.append_child(html, body);
    let core = Rc::new(diting_webidl::DomCore::new());
    diting_webidl::set_dom_tree(&mut vm, Some(dom));
    diting_webidl::set_dom_core(&mut vm, core);
    diting_webidl::set_layout_host(&mut vm, Rc::new(NoopLayoutHost));
    vm.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        diting_webidl::webidl::run_diting_init(scope, g, true);
    });

    let result = eval_str(
        &mut vm,
        r#"
        (function() {
            const root = document.createElement('div');
            root.id = 'app';
            document.body.appendChild(root);

            // 1. C.2 fast_html_parse + entity decode + fallback + DOMParser
            root.innerHTML = '<ul class="todo-list"><li id="t1" class="item active"><div class="view"><input id="cb1" class="toggle" type="checkbox"><label>Buy &amp; Sell &lt;1&gt; &quot;ok&quot; &#39;x&#39;</label></div></li><li id="t2" class="item" data-k="v"><span name="namedSpan">S</span></li></ul>';
            if (root.querySelectorAll('li.item').length !== 2) throw new Error('qsa li.item');
            if (root.querySelector('ul.todo-list > li.item.active label').textContent !== 'Buy & Sell <1> "ok" \'x\'') {
                throw new Error('entity decode mismatch: ' + root.querySelector('label').textContent);
            }
            const tblHost = document.createElement('div');
            tblHost.innerHTML = '<!-- c --><table><tr><td>cell</td></tr></table>';
            if (tblHost.firstChild.nodeType !== 8 || tblHost.querySelector('td').textContent !== 'cell') {
                throw new Error('html5ever fallback failed');
            }
            const parsedDoc = new DOMParser().parseFromString('<!DOCTYPE html><p class="dp">Hi &amp; bye</p>', 'text/html');
            if (parsedDoc.querySelector('p.dp').textContent !== 'Hi & bye') {
                throw new Error('DOMParser fast parse failed');
            }

            // 2. C.3 Lazy HTMLCollection + Blink prototype-chain shadowing (22e718f2)
            const all = root.getElementsByTagName('*');
            if (all.length !== 7) throw new Error('all.length=' + all.length);
            if (all[1].id !== 't1' || all.item(1) !== all[1]) throw new Error('lazy idx');
            if (all.namedItem('t2').id !== 't2' || all.t2 !== all.namedItem('t2')) throw new Error('namedItem');
            const desc = Object.getOwnPropertyDescriptor(all, 't2');
            if (!desc || desc.writable !== false || desc.enumerable !== false || desc.configurable !== true) {
                throw new Error('bad HC desc: ' + JSON.stringify(desc));
            }
            const sub = Object.create(all);
            sub.t2 = 42;
            if (sub.t2 !== 42 || all.t2.id !== 't2') throw new Error('HC proto shadow broken');

            // 3. C.1 nodeValue getter + Attr + live Range + C.5 Type::Void V8 Fast APIs under JIT hot loop
            const el = root.querySelector('#t2');
            const attr = el.getAttributeNode('data-k');
            if (attr.nodeValue !== 'v') throw new Error('attr.nodeValue=' + attr.nodeValue);
            attr.nodeValue = 'v2';
            if (attr.nodeValue !== 'v2' || el.getAttribute('data-k') !== 'v2') {
                throw new Error('attr.nodeValue set mismatch');
            }
            const txt = document.createTextNode('init');
            el.appendChild(txt);
            if (txt.nodeValue !== 'init') throw new Error('nodeValue get');
            for (let i = 0; i < 4000; i++) {
                el.className = 'item c' + (i & 3);
                el.id = (i & 1) ? 't2' : 't2b';
                el.setAttribute('data-i', String(i & 7));
                el.removeAttribute('data-i');
                el.classList.add('hot');
                el.classList.remove('hot');
                txt.nodeValue = 'v' + (i & 7);
            }
            el.id = 't2';
            if (txt.nodeValue !== 'v7' || el.hasAttribute('data-i') || el.classList.contains('hot')) {
                throw new Error('DOM fast API state mismatch');
            }
            const rng = document.createRange();
            rng.setStart(txt, 1);
            rng.setEnd(txt, 2);
            txt.nodeValue = txt.nodeValue;
            if (rng.startOffset !== 0 || rng.endOffset !== 0) {
                throw new Error('live Range did not collapse on nodeValue assign: ' + rng.startOffset + ',' + rng.endOffset);
            }
            const tc = document.createElement('span');
            for (let i = 0; i < 4000; i++) {
                tc.textContent = 'tc' + (i & 3);
            }
            if (tc.textContent !== 'tc3') throw new Error('textContent fast API');

            // 4. C.5 Canvas2D Type::Void Fast APIs under JIT hot loop
            const canvas = document.createElement('canvas');
            canvas.width = 32;
            canvas.height = 32;
            const ctx = canvas.getContext('2d');
            for (let i = 0; i < 4000; i++) {
                ctx.save();
                ctx.beginPath();
                ctx.moveTo(1, 2);
                ctx.lineTo(10, 12);
                ctx.rect(0, 0, 8, 8);
                ctx.arc(8, 8, 4, 0, 6.28, false);
                ctx.closePath();
                ctx.clip();
                ctx.fill();
                ctx.stroke();
                ctx.fillRect(0, 0, 4, 4);
                ctx.clearRect(0, 0, 2, 2);
                ctx.restore();
            }

            // 5. C.4 Hidden-class-safe cb_el_click + pure-Rust checkbox activation
            const cb = root.querySelector('#cb1');
            const log = [];
            cb.addEventListener('click', (e) => {
                log.push('click:' + cb.checked + ':' + Object.getOwnPropertyNames(cb).includes('_ditingInClick'));
                cb.click(); // re-entrant click must be ignored
            });
            cb.addEventListener('input', () => log.push('input:' + cb.checked));
            cb.addEventListener('change', () => log.push('change:' + cb.checked));
            cb.click();
            if (log.join(',') !== 'click:true:false,input:true,change:true') {
                throw new Error('cb click log=' + log.join(','));
            }
            const log2 = [];
            cb.addEventListener('click', (e) => {
                log2.push('beforeCancel:' + cb.checked);
                e.preventDefault();
            }, { once: true });
            cb.click();
            if (log2.join(',') !== 'beforeCancel:false' || cb.checked !== true) {
                throw new Error('cb cancel failed: checked=' + cb.checked + ' log2=' + log2);
            }
            // Disabled fieldset + first legend exemption
            const fs = document.createElement('fieldset');
            fs.setAttribute('disabled', '');
            fs.innerHTML = '<legend><button id="b_ok">ok</button></legend><button id="b_no">no</button>';
            root.appendChild(fs);
            let okHits = 0, noHits = 0;
            fs.querySelector('#b_ok').addEventListener('click', () => okHits++);
            fs.querySelector('#b_no').addEventListener('click', () => noHits++);
            fs.querySelector('#b_ok').click();
            fs.querySelector('#b_no').click();
            if (okHits !== 1 || noHits !== 0) {
                throw new Error('fieldset disabled mismatch: ok=' + okHits + ' no=' + noHits);
            }

            // 6. C.2 1-pass innerHTML detach
            root.innerHTML = '';
            if (root.childNodes.length !== 0 || all.length !== 0) {
                throw new Error('innerHTML clear failed');
            }
            return 'OK';
        })()
        "#,
    );
    assert_eq!(result, "OK");
}
