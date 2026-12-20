//! DOM 变更 pipeline 行为契约套件(三次搬家路线图 Phase 0 工件)。
//!
//! 这些测试是搬迁的准绳:每个 phase 前后它们必须全绿,meaning 是
//! "行为未变"而非"实现未变"。契约按 spec 语义命名,不绑定任何具体
//! 实现(scan/不 scan、JS/Rust 分布都不应影响结果)。
//!
//! 来源:2026-11 扫描迁移+卫生大扫除+移动语义修复期间的活体 probe
//! 固化,覆盖 insertion/removal/move/innerHTML/fragment/shadow/CE
//! 六个家族。

use super::common::setup_runtime;

/// 叶子 script 插入即执行一次;深子树中的 script 随子树插入执行。
/// 这是 insertion pipeline 最基本的契约:扫描实现与否,执行语义不变。
#[test]
fn contract_script_execution_leaf_and_subtree() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                window.__leaf = 0;
                const s = document.createElement('script');
                s.textContent = 'window.__leaf = 1';
                document.body.appendChild(s);
                const leafR = window.__leaf;
                window.__sub = 0;
                const w = document.createElement('div');
                w.appendChild(document.createElement('span'));
                const s2 = document.createElement('script');
                s2.textContent = 'window.__sub = 1';
                w.appendChild(s2);
                document.body.appendChild(w);
                return leafR + '/' + window.__sub;
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("1/1"),
        "leaf and deep-subtree scripts execute on insertion"
    );
}

/// 分离树中的 script 不得执行;attach 时执行且仅执行一次。
/// 移动(re-append)不得重执行(already-started 语义)。
#[test]
fn contract_script_detached_inert_attach_once_move_inert() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                window.__ds = 0;
                const w = document.createElement('div');
                const s = document.createElement('script');
                s.textContent = 'window.__ds++';
                w.appendChild(s);
                const afterDetached = window.__ds;
                document.body.appendChild(w);
                const afterAttach = window.__ds;
                // move the script to another parent — no re-execution
                const b = document.createElement('div');
                document.body.appendChild(b);
                b.appendChild(s);
                return [afterDetached, afterAttach, window.__ds].join('/');
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("0/1/1"),
        "detached inert, attach executes once, move does not re-execute"
    );
}

/// parser 构建树的 window 具名访问(bare identifier):boot 扫描契约。
/// 具名元素经 fragment 插入文档后同样可解析。
#[test]
fn contract_named_access_parser_tree_and_fragment() {
    let mut rt = setup_runtime(
        r#"<html><body><div id="bootdiv"></div><img name="bootimg" src="x"></body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(() => {
                const f = document.createDocumentFragment();
                const d = document.createElement('div');
                d.id = 'fragdiv';
                f.appendChild(d);
                document.body.appendChild(f);
                return [typeof bootdiv, typeof bootimg, typeof fragdiv].join('/');
            })()"#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("object/object/object"));
}

/// 深层具名元素随子树移除而注销:stale nid 不得别名到回收后再发行的
/// 任何元素(2026-11 innerHTML 深泄漏修复的契约化)。
#[test]
fn contract_named_deep_unregistration_on_removal() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                const w = document.createElement('div');
                const inner = document.createElement('div');
                const img = document.createElement('img');
                img.name = 'deepx';
                inner.appendChild(img);
                w.appendChild(inner);
                document.body.appendChild(w);
                const had = typeof deepx;
                document.body.removeChild(w);
                return had + '/' + typeof deepx;
            })()"#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("object/undefined"));
}

/// innerHTML 设置的 markup 中深层具名元素注册;再次 innerHTML 替换后
/// 全部注销(包括非直接子节点的承载者)。
#[test]
fn contract_named_innerhtml_register_and_wipe() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                const w = document.createElement('div');
                document.body.appendChild(w);
                w.innerHTML = '<a><b><c><img name="deepimg" src="x"></c></b></a>';
                const had = typeof deepimg;
                w.innerHTML = '<span>replaced</span>';
                return had + '/' + typeof deepimg;
            })()"#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("object/undefined"));
}

/// 移动语义(spec remove+insert 对):
/// - 移出文档:window 具名注销
/// - 从分离树移入:具名注册
/// - 文档内移动:具名存活
#[test]
fn contract_named_move_semantics() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                const r = [];
                // out
                const d1 = document.createElement('div');
                d1.id = 'mvout';
                document.body.appendChild(d1);
                const beforeOut = typeof mvout;
                const det = document.createElement('div');
                det.appendChild(d1);
                r.push(beforeOut + '>' + typeof mvout);
                // in
                const det2 = document.createElement('div');
                const d2 = document.createElement('div');
                d2.id = 'mvin';
                det2.appendChild(d2);
                const beforeIn = typeof mvin;
                document.body.appendChild(det2);
                r.push(beforeIn + '>' + typeof mvin);
                // within
                const d3 = document.createElement('div');
                d3.id = 'mvw';
                document.body.appendChild(d3);
                const a = document.createElement('div'), b = document.createElement('div');
                document.body.appendChild(a);
                document.body.appendChild(b);
                a.appendChild(d3);
                const mid = typeof mvw;
                b.appendChild(d3);
                r.push(mid + '>' + typeof mvw);
                return r.join('|');
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("object>undefined|undefined>object|object>object"),
        "move out unregisters, move in registers, move within preserves"
    );
}

/// custom element 全生命周期契约:
/// - connect/disconnect 成对
/// - 文档内移动先 disconnect 再 connect(spec remove+insert 反应对)
/// - 升级顺序是 tree order(preorder):parent 先于 child
#[test]
fn contract_custom_element_lifecycle_and_move_cycle() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                const log = [];
                customElements.define('x-cpar', class extends HTMLElement {
                    connectedCallback() { log.push('cpar+'); }
                    disconnectedCallback() { log.push('cpar-'); }
                });
                customElements.define('x-ckid', class extends HTMLElement {
                    connectedCallback() { log.push('ckid+'); }
                    disconnectedCallback() { log.push('ckid-'); }
                });
                // tree order upgrade
                const w = document.createElement('div');
                w.innerHTML = '<x-cpar><x-ckid></x-ckid></x-cpar><x-cpar></x-cpar>';
                document.body.appendChild(w);
                const order = log.join(',');
                log.length = 0;
                // move cycle: disconnect then connect
                const a = document.createElement('div'), b = document.createElement('div');
                document.body.appendChild(a);
                document.body.appendChild(b);
                const e = document.createElement('x-cpar');
                a.appendChild(e);
                log.length = 0;
                b.appendChild(e);
                const move = log.join(',');
                return order + '|' + move;
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("cpar+,ckid+,cpar+|cpar-,cpar+"),
        "preorder upgrades; move fires disconnect then connect"
    );
}

/// constructor 中 append 的自定义元素子节点经自己的插入 hook 升级;
/// 大子树(50 实例)全部升级——扫描驱动升级的完整性契约。
#[test]
fn contract_custom_element_nested_constructor_and_big_subtree() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                const log = [];
                customElements.define('x-nhost', class extends HTMLElement {
                    connectedCallback() {
                        log.push('host');
                        this.appendChild(document.createElement('x-nleaf'));
                    }
                });
                customElements.define('x-nleaf', class extends HTMLElement {
                    connectedCallback() { log.push('leaf'); }
                });
                const h = document.createElement('x-nhost');
                document.body.appendChild(h);
                const nested = log.join(',');
                // big subtree via innerHTML
                window.__big = 0;
                customElements.define('x-many', class extends HTMLElement {
                    connectedCallback() { window.__big++; }
                });
                const w = document.createElement('div');
                let html = '';
                for (let i = 0; i < 50; i++) html += '<div><span><x-many></x-many></span></div>';
                w.innerHTML = html;
                document.body.appendChild(w);
                return nested + '|' + window.__big;
            })()"#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("host,leaf|50"));
}

/// 分离元素的 innerHTML:constructor 立即跑,connectedCallback 等插入。
#[test]
fn contract_custom_element_detached_innerhtml_upgrade() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                const log = [];
                customElements.define('x-det1', class extends HTMLElement {
                    constructor() { super(); log.push('ctor'); }
                    connectedCallback() { log.push('conn'); }
                });
                const d = document.createElement('div');
                d.innerHTML = '<x-det1></x-det1>';
                const detached = log.join(',');
                document.body.appendChild(d);
                return detached + '|' + log.join(',');
            })()"#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("ctor|ctor,conn"));
}

/// fragment 多子插入保序;shadow root 中动态插入的 script 执行
/// (Chrome: 动态 script 在 shadow 树中照常执行)。
#[test]
fn contract_fragment_ordering_and_shadow_script() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let out = rt
        .evaluate(
            r#"(() => {
                const p = document.createElement('div');
                document.body.appendChild(p);
                const ref = document.createElement('i');
                p.appendChild(ref);
                const f = document.createDocumentFragment();
                const x = document.createElement('b');
                const y = document.createElement('u');
                f.appendChild(x);
                f.appendChild(y);
                p.insertBefore(f, ref);
                const order = p.children[0].tagName + ',' + p.children[1].tagName;
                // shadow script
                window.__sh = 0;
                const host = document.createElement('div');
                document.body.appendChild(host);
                const sr = host.attachShadow({mode: 'open'});
                const s = document.createElement('script');
                s.textContent = 'window.__sh++';
                sr.appendChild(s);
                return order + '|' + window.__sh;
            })()"#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("B,U|1"));
}

/// replaceChild 产生单个合并 mutation 记录(added+removed 同一条),
/// 不是 spec 的 remove+insert 两条——Chrome probe #272 的契约。
#[tokio::test(flavor = "current_thread")]
async fn contract_replacechild_single_combined_mutation_record() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                const p = document.createElement('div');
                document.body.appendChild(p);
                const a = document.createElement('span');
                p.appendChild(a);
                const recs = [];
                const mo = new MutationObserver(rs => recs.push(...rs));
                mo.observe(p, {childList: true});
                const b = document.createElement('em');
                p.replaceChild(b, a);
                await new Promise(r => setTimeout(r, 30));
                mo.disconnect();
                return JSON.stringify(recs.map(r => [r.type, r.addedNodes.length, r.removedNodes.length]));
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(r#"[["childList",1,1]]"#),
        "one combined record with one added and one removed node"
    );
}

/// 性能基线(防灾难性回退的烟雾探测器,非精确回归门):
/// release 实测叶子 append+remove 周期 ~6-9μs(2026-11 扫描下沉后);
/// debug profile(opt-level=0)在 Apple Silicon 实测 ~45μs、GitHub Actions
/// x86_64 共享 runner(ubuntu-26.04 20261129→20261214)实测 ~70-165μs。
/// 按 debug / release 分档设门(release 40μs, debug 350μs),结构回退(每族独立
/// 扫描复活、跨桥次数成倍膨胀)是 3-10 倍量级必然破线;采用 5 组独立窗口取最小
/// 值过滤宿主机短时 CPU steal。
#[test]
fn contract_perf_leaf_mutation_cycle() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let us = rt
        .evaluate(
            r#"(() => {
                const parent = document.createElement('div');
                document.body.appendChild(parent);
                const probe = document.createElement('span');
                probe.textContent = 'x';
                for (let i = 0; i < 500; i++) { parent.appendChild(probe); parent.removeChild(probe); }
                let bestMsPerOp = Infinity;
                for (let w = 0; w < 5; w++) {
                    const t0 = performance.now();
                    for (let i = 0; i < 1000; i++) { parent.appendChild(probe); parent.removeChild(probe); }
                    const perOp = (performance.now() - t0) / 1000;
                    if (perOp < bestMsPerOp) bestMsPerOp = perOp;
                }
                return bestMsPerOp;
            })()"#,
        )
        .unwrap();
    let us = us.as_f64().unwrap_or(f64::MAX) * 1000.0;
    let ceiling_us = if cfg!(debug_assertions) { 350.0 } else { 40.0 };
    assert!(
        us < ceiling_us,
        "leaf append+remove cycle best-of-5 {us:.1}us exceeds the {ceiling_us:.0}us contract ceiling (debug baseline ~45-165us, release ~6-9us)"
    );
}

/// 子树周期(含每轮 4x createElement + named img 双向同步 + 动态 <script> 准备与
/// 执行 + Phase 8-11 WPT Trusted Types/CSP/script_ctx 完整路径):
/// Apple Silicon 实测 release ~151μs / debug ~684μs;GitHub Actions x86_64
/// 共享 runner(ubuntu-26.04 20261214.36.1)debug 实测 ~1,650-1,830μs。
/// 按 debug(3000μs) / release(250μs)分档设门,覆盖 runner SKU 波动并拦截
/// 2-3 倍以上的结构性回退。
#[test]
fn contract_perf_subtree_mutation_cycle() {
    let mut rt = setup_runtime(r#"<html><body></body></html>"#);
    let us = rt
        .evaluate(
            r#"(() => {
                const parent = document.createElement('div');
                document.body.appendChild(parent);
                const mk = () => {
                    const w = document.createElement('div');
                    const m = document.createElement('div');
                    const img = document.createElement('img');
                    img.name = 'perfimg';
                    m.appendChild(img);
                    w.appendChild(m);
                    const s = document.createElement('script');
                    s.textContent = '0';
                    w.appendChild(s);
                    return w;
                };
                for (let i = 0; i < 150; i++) { const n = mk(); parent.appendChild(n); parent.removeChild(n); }
                let bestMsPerOp = Infinity;
                for (let w = 0; w < 5; w++) {
                    const t0 = performance.now();
                    for (let i = 0; i < 300; i++) { const n = mk(); parent.appendChild(n); parent.removeChild(n); }
                    const perOp = (performance.now() - t0) / 300;
                    if (perOp < bestMsPerOp) bestMsPerOp = perOp;
                }
                return bestMsPerOp;
            })()"#,
        )
        .unwrap();
    let us = us.as_f64().unwrap_or(f64::MAX) * 1000.0;
    let ceiling_us = if cfg!(debug_assertions) {
        3000.0
    } else {
        250.0
    };
    assert!(
        us < ceiling_us,
        "subtree append+remove cycle best-of-5 {us:.1}us exceeds the {ceiling_us:.0}us contract ceiling (debug baseline ~685-1830us, release ~151us)"
    );
}

#[test]
#[cfg(feature = "screenshot")]
fn cssom_insert_rule_preserves_data_uri_semicolons_and_later_rules() {
    let mut rt = setup_runtime(
        r#"<html><head><style data-styled="active"></style></head><body><div class="icon"></div><p class="fin"><span>or 9 x</span><b>$1.21</b></p></body></html>"#,
    );
    let v = rt
        .evaluate(
            r#"(() => {
                const st = document.querySelector('style[data-styled]');
                const sh = st.sheet;
                sh.insertRule('.icon { display: inline-block; background-image: url(data:image/png;base64,iVBORw0KGgo=); width: 12px; }', 0);
                sh.insertRule('.fin b { margin-left: 5px; }', 1);
                const icon = document.querySelector('.icon');
                icon.style.cssText = 'background-image: url("data:image/svg+xml;utf8,<svg/>"); padding-left: 7px; /* a;b */ margin-right: 4px;';
                const b = document.querySelector('.fin b');
                const csB = getComputedStyle(b);
                const csI = getComputedStyle(icon);
                return {
                    rule0: sh.cssRules[0].cssText,
                    bMarginLeft: csB.marginLeft,
                    iconPaddingLeft: csI.paddingLeft,
                    iconMarginRight: csI.marginRight,
                    iconBg: icon.style.backgroundImage,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(v["bMarginLeft"], serde_json::json!("5px"));
    assert_eq!(v["iconPaddingLeft"], serde_json::json!("7px"));
    assert_eq!(v["iconMarginRight"], serde_json::json!("4px"));
    assert!(
        v["rule0"]
            .as_str()
            .unwrap_or("")
            .contains("data:image/png;base64,iVBORw0KGgo="),
        "insertRule must keep data: URI intact, got: {}",
        v["rule0"]
    );
    assert!(
        v["iconBg"]
            .as_str()
            .unwrap_or("")
            .contains("data:image/svg+xml;utf8"),
        "style.cssText must keep quoted data: URI intact, got: {}",
        v["iconBg"]
    );
}

#[test]
fn iframe_window_isolates_constructors_for_cross_realm_has_instance_sandboxes() {
    let mut rt = setup_runtime(r#"<html><body><iframe id="sb"></iframe></body></html>"#);
    let v = rt
        .evaluate(
            r#"(() => {
                const f = document.getElementById('sb');
                const iw = f.contentWindow;
                const origHostHasInst = window.HTMLIFrameElement[Symbol.hasInstance];
                // Patch Symbol.hasInstance on iframe constructors the way
                // micro-frontend sandboxes (Garfish/qiankun) bridge realms.
                for (const key of ['HTMLIFrameElement', 'HTMLElement', 'Array', 'Error', 'MutationObserver', 'decodeURI']) {
                    const n = iw[key];
                    const r = window[key];
                    if (n && r && typeof n === 'function') {
                        Reflect.defineProperty(n, Symbol.hasInstance, {
                            value(e) {
                                return !!e && (
                                    (r != null && typeof Symbol !== 'undefined' && r[Symbol.hasInstance]
                                        ? !!r[Symbol.hasInstance](e)
                                        : e instanceof r)
                                    || (() => {
                                        for (let p = Object.getPrototypeOf(e); p; p = Object.getPrototypeOf(p)) {
                                            if (p === n.prototype) return true;
                                        }
                                        return false;
                                    })()
                                );
                            },
                        });
                    }
                }
                const el = document.createElement('iframe');
                const p = new iw.Proxy({ a: 1 }, {});
                return {
                    distinctIFrame: iw.HTMLIFrameElement !== window.HTMLIFrameElement,
                    distinctArray: iw.Array !== window.Array,
                    hostUntouched: window.HTMLIFrameElement[Symbol.hasInstance] === origHostHasInst,
                    elIsHostIFrame: el instanceof window.HTMLIFrameElement,
                    elIsIwIFrame: el instanceof iw.HTMLIFrameElement,
                    arrIsIwArray: [1, 2] instanceof iw.Array,
                    arrFrom: iw.Array.from([3, 4]),
                    moName: iw.MutationObserver.name,
                    moHasProto: Object.prototype.hasOwnProperty.call(iw.MutationObserver, 'prototype'),
                    proxyWorks: p.a === 1 && !Object.prototype.hasOwnProperty.call(iw.Proxy, 'prototype'),
                    atobWorks: iw.atob('aGk='),
                    decodeWorks: iw.decodeURI('a%20b'),
                    evType: new iw.Event('ping').type,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "distinctIFrame": true,
            "distinctArray": true,
            "hostUntouched": true,
            "elIsHostIFrame": true,
            "elIsIwIFrame": true,
            "arrIsIwArray": true,
            "arrFrom": [3, 4],
            "moName": "MutationObserver",
            "moHasProto": true,
            "proxyWorks": true,
            "atobWorks": "hi",
            "decodeWorks": "a b",
            "evType": "ping",
        })
    );
}

#[test]
fn round50_iframe_symbol_preserves_own_well_known_symbols_and_map_iterator() {
    let mut rt = setup_runtime(r#"<html><body><iframe id="f"></iframe></body></html>"#);
    let v = rt
        .evaluate(
            r#"(() => {
                const iw = document.getElementById('f').contentWindow;
                // Reproduce core-js v3 `well-known-symbol.js`:
                //   hasOwn(global.Symbol, 'iterator') ? global.Symbol.iterator : Symbol.for('Symbol.iterator')
                const probe = iw.eval(`(() => {
                    const hasOwn = Object.prototype.hasOwnProperty;
                    const symHasIter = hasOwn.call(Symbol, 'iterator');
                    const symHasTag = hasOwn.call(Symbol, 'toStringTag');
                    const symHasSpecies = hasOwn.call(Symbol, 'species');
                    const arrHasIsArray = hasOwn.call(Array, 'isArray');
                    const wks = symHasIter ? Symbol.iterator : Symbol.for('Symbol.iterator');
                    const iterProto = Object.getPrototypeOf(Object.getPrototypeOf([][wks]()));
                    const mapIterProto = Object.getPrototypeOf(new Map().keys());
                    return {
                        symHasIter,
                        symHasTag,
                        symHasSpecies,
                        arrHasIsArray,
                        wksMatchesTop: wks === top.Symbol.iterator,
                        protoChainIntact: Object.getPrototypeOf(mapIterProto) === iterProto,
                    };
                })()`);
                const m = new Map([['css', 1], ['xpath', 2]]);
                const parentKeys = [...m.keys()];
                return { probe, parentKeys };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "probe": {
                "symHasIter": true,
                "symHasTag": true,
                "symHasSpecies": true,
                "arrHasIsArray": true,
                "wksMatchesTop": true,
                "protoChainIntact": true,
            },
            "parentKeys": ["css", "xpath"],
        })
    );
}

#[test]
fn round50_element_text_content_fast_path_detaches_old_text_and_respects_mo() {
    let mut rt = setup_runtime(r#"<html><body><div id="host"></div></body></html>"#);
    let v = rt
        .evaluate(
            r#"(() => {
                const a = document.createElement('a');
                a.textContent = 'first';
                const oldText = a.firstChild;
                a.textContent = 'second';
                const detachedOld = oldText.parentNode === null && oldText.data === 'first';
                const newTextOk = a.firstChild !== oldText && a.textContent === 'second';
                a.textContent = '';
                const clearedOk = a.childNodes.length === 0 && a.textContent === '';
                // MutationObserver must still receive childList records on textContent writes.
                const host = document.getElementById('host');
                let moHits = 0;
                const mo = new MutationObserver((recs) => { moHits += recs.length; });
                mo.observe(host, { childList: true });
                host.textContent = 'observed';
                mo.takeRecords();
                host.textContent = 'observed2';
                const recs = mo.takeRecords();
                mo.disconnect();
                return { detachedOld, newTextOk, clearedOk, recsLen: recs.length, text: host.textContent };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "detachedOld": true,
            "newTextOk": true,
            "clearedOk": true,
            "recsLen": 1,
            "text": "observed2",
        })
    );
}

#[test]
fn native_dom_wrapper_internal_fields_zero_own_nid_and_ctors() {
    let mut rt = setup_runtime(
        r#"<html><body><div id="box"></div><form id="frm"><select id="sel"></select></form></body></html>"#,
    );
    let js_res = rt
        .evaluate(
            r#"(() => {
                const div = document.getElementById('box');
                const frm = document.getElementById('frm');
                const sel = document.getElementById('sel');
                const txt = new Text('a');
                const com = new Comment('b');
                const frag = new DocumentFragment();
                const doc2 = new Document();
                const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                const math = document.createElementNS('http://www.w3.org/1998/Math/MathML', 'math');
                const attr = document.createAttribute('data-k');
                const img = new Image(10, 20);
                const opt = new Option('lbl', 'val');
                const aud = new Audio();
                class XNativeEl extends HTMLElement {
                    constructor() { super(); this.flag = 7; }
                }
                customElements.define('x-native-el', XNativeEl);
                const ce = new XNativeEl();

                globalThis.__probeNodes = [div, frm, sel, txt, com, frag, doc2, svg, math, ce];
                globalThis.__probeAttr = attr;

                // Plain DOM nodes have ZERO own properties (no own `_nid`).
                // `<form>` exposes indexed/named own keys per HTML spec and `Document`
                // exposes `[LegacyUnforgeable] location`, but neither has an own `_nid`.
                const plainNodes = [div, sel, txt, com, frag, svg, math, img, opt, aud];
                const nonEmptyOwn = plainNodes
                    .map((n, i) => [i, n.nodeName, Object.getOwnPropertyNames(n)])
                    .filter(([, , ks]) => ks.length > 0);
                const noOwnNid = [div, frm, sel, txt, com, frag, doc2, svg, math, img, opt, aud].every(
                    (n) => !Object.prototype.hasOwnProperty.call(n, '_nid')
                        && !('_nid' in n)
                        && n._nid === undefined
                        && typeof globalThis._nodeId(n) === 'number'
                        && globalThis._nodeId(n) >= 0
                );
                const ownNamesOk = nonEmptyOwn.length === 0 && noOwnNid;
                const ceOk = ce instanceof XNativeEl
                    && ce instanceof HTMLElement
                    && ce.flag === 7
                    && !Object.prototype.hasOwnProperty.call(ce, '_nid')
                    && ce._nid === undefined
                    && typeof globalThis._nodeId(ce) === 'number';
                const nodeProtoHidesNid = !Object.getOwnPropertyNames(Node.prototype).includes('_nid')
                    && !('_nid' in Node.prototype);
                const attrNoNid = attr._nid === undefined
                    && !Object.prototype.hasOwnProperty.call(attr, '_nid')
                    && globalThis._nodeId(attr) === undefined;

                const illegalCtors = [
                    'HTMLDivElement', 'HTMLElement', 'Node', 'Element',
                    'CharacterData', 'CDATASection', 'ProcessingInstruction',
                    'DocumentType', 'ShadowRoot', 'HTMLDocument', 'XMLDocument',
                    'SVGElement', 'SVGSVGElement', 'MathMLElement',
                    'Attr', 'NodeList', 'ImageBitmap', 'Selection',
                ];
                const illegalResults = {};
                for (const name of illegalCtors) {
                    const C = globalThis[name];
                    let zeroOk = false;
                    let argOk = false;
                    try { new C(); } catch (e) {
                        zeroOk = e instanceof TypeError && /Illegal constructor/.test(e.message);
                    }
                    try { new C(Symbol('fake'), 1); } catch (e) {
                        argOk = e instanceof TypeError && /Illegal constructor/.test(e.message);
                    }
                    if (!zeroOk || !argOk) illegalResults[name] = { zeroOk, argOk };
                }

                const legacyGone = typeof globalThis['__diting_' + 'ctorMint'] === 'undefined'
                    && typeof globalThis['_cache' + 'Ref'] === 'undefined'
                    && typeof globalThis['_wrap' + 'Birth'] === 'undefined'
                    && typeof globalThis['_wrap' + 'Promote'] === 'undefined'
                    && typeof globalThis['_wrap' + 'Demote'] === 'undefined'
                    && typeof globalThis._wrap === 'undefined'
                    && typeof globalThis._wrapEl === 'undefined'
                    && typeof globalThis._elementClassFor === 'undefined'
                    && typeof globalThis._tagInterfaces === 'undefined';

                return {
                    ownNamesOk,
                    nonEmptyOwn,
                    ceOk,
                    nodeProtoHidesNid,
                    attrNoNid,
                    textData: txt.data,
                    commentData: com.data,
                    optVal: opt.value,
                    illegalFailed: Object.keys(illegalResults),
                    legacyGone,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        js_res,
        serde_json::json!({
            "ownNamesOk": true,
            "nonEmptyOwn": [],
            "ceOk": true,
            "nodeProtoHidesNid": true,
            "attrNoNid": true,
            "textData": "a",
            "commentData": "b",
            "optVal": "val",
            "illegalFailed": [],
            "legacyGone": true,
        })
    );

    // Inspect V8 internal fields directly from Rust.
    rt.runtime.with_scope(|scope| {
        let global = scope.get_current_context().global(scope);
        let pk = v8::String::new(scope, "__probeNodes").unwrap();
        let arr: v8::Local<v8::Array> = global.get(scope, pk.into()).unwrap().try_into().unwrap();
        let nk = v8::String::new(scope, "_nid").unwrap();
        let nid_fn_k = v8::String::new(scope, "_nodeId").unwrap();
        let nid_fn: v8::Local<v8::Function> = global
            .get(scope, nid_fn_k.into())
            .unwrap()
            .try_into()
            .unwrap();
        for i in 0..arr.length() {
            let obj: v8::Local<v8::Object> = arr.get_index(scope, i).unwrap().try_into().unwrap();
            let raw_target = if obj.is_proxy() {
                v8::Local::<v8::Proxy>::try_from(obj)
                    .unwrap()
                    .get_target(scope)
                    .try_into()
                    .unwrap()
            } else {
                obj
            };
            assert!(
                raw_target.internal_field_count() >= 2,
                "probe node {i} must have >= 2 internal fields"
            );
            assert!(
                diting_webidl::dom_wrapper::is_dom_wrapper_unwrapped(scope, raw_target),
                "probe node {i} must carry native DOM brand in InternalField(1)"
            );
            assert!(
                obj.get(scope, nk.into()).unwrap().is_undefined(),
                "probe node {i} must NOT expose JS _nid property"
            );
            let field_nid = diting_webidl::dom_wrapper::dom_node_nid(scope, obj).unwrap();
            let helper_nid = nid_fn
                .call(scope, global.into(), &[obj.into()])
                .unwrap()
                .int32_value(scope)
                .unwrap();
            assert_eq!(
                field_nid, helper_nid,
                "InternalField(0) must match internal _nodeId helper"
            );
        }
        let ak = v8::String::new(scope, "__probeAttr").unwrap();
        let attr: v8::Local<v8::Object> = global.get(scope, ak.into()).unwrap().try_into().unwrap();
        assert!(attr.internal_field_count() >= 2);
        assert!(diting_webidl::dom_wrapper::is_dom_wrapper_unwrapped(
            scope, attr
        ));
        assert_eq!(diting_webidl::dom_wrapper::dom_node_nid(scope, attr), None);
    });
}

#[test]
fn native_dom_wrapper_identity_and_detached_subtree_gc() {
    let mut rt = setup_runtime(r#"<html><body><div id="box"></div></body></html>"#);
    let setup = rt
        .evaluate(
            r#"(() => {
                const a = document.getElementById('box');
                const b = document.querySelector('#box');
                a.expando = 42;
                const sameIdentity = a === b && b.expando === 42;

                // Detach + re-attach preserves wrapper identity and expando.
                a.remove();
                document.body.appendChild(a);
                const survivedReattach = document.querySelector('#box') === a && a.expando === 42;

                // Create a connected subtree, remove it, and drop all JS refs.
                const sub = document.createElement('div');
                const leaf = document.createElement('span');
                sub.appendChild(leaf);
                document.body.appendChild(sub);
                const subNid = globalThis._nodeId(sub);
                const leafNid = globalThis._nodeId(leaf);
                sub.remove();
                return { sameIdentity, survivedReattach, subNid, leafNid };
            })()"#,
        )
        .unwrap();
    assert_eq!(setup["sameIdentity"], serde_json::json!(true));
    assert_eq!(setup["survivedReattach"], serde_json::json!(true));
    let sub_nid = setup["subNid"].as_u64().unwrap() as u32;
    let leaf_nid = setup["leafNid"].as_u64().unwrap() as u32;

    // Drain end-of-turn microtasks (context MicrotaskQueue, e.g. animation
    // insertion pending queue) before triggering V8 GC + DomWrapperTable
    // weak-finalizer drain (no JS FinalizationRegistry!).
    rt.runtime.with_scope(|scope| {
        let ctx = scope.get_current_context();
        if let Some(mq) = ctx.get_microtask_queue() {
            mq.perform_checkpoint(scope);
        } else {
            scope.perform_microtask_checkpoint();
        }
        scope.clear_kept_objects();
    });
    let mut freed = false;
    for _ in 0..4 {
        rt.shrink_heap();
        let is_freed = {
            let st = rt.state.borrow();
            let dom = st.dom.as_ref().expect("dom attached");
            dom.get_node(diting_dom::NodeId::new(sub_nid)).is_none()
                && dom.get_node(diting_dom::NodeId::new(leaf_nid)).is_none()
        };
        if is_freed {
            freed = true;
            break;
        }
    }
    assert!(
        freed,
        "detached subtree ({sub_nid}, {leaf_nid}) should be freed via v8::Weak finalizer"
    );

    // Confirm generational slot recycling: allocating a fresh element reuses
    // a freed 24-bit slot with an incremented 7-bit generation, and our
    // DomWrapperTable keeps the new wrapper distinct from the freed nid.
    let next_nid = rt
        .evaluate("({ nid: globalThis._nodeId(document.createElement('div')) })")
        .unwrap()["nid"]
        .as_u64()
        .unwrap() as u32;
    assert_ne!(next_nid, sub_nid);
    assert_ne!(next_nid, leaf_nid);
    let slot_recycled_gen = (next_nid >> 24) > 0;
    assert!(
        slot_recycled_gen,
        "expected fresh element nid ({next_nid:#x}) to recycle a freed DomTree slot with bumped generation"
    );
}
