//! Shadow DOM/slot/custom elements/命名访问阴影
use super::common::setup_runtime;

/// obscura #930 family: slot assignment APIs exist. A slot OUTSIDE any
/// shadow tree has no assignment and no fallback — the spec-correct
/// answer is empty, which keeps feature-detect code on its slot-aware
/// path instead of crashing on `undefined`. `assignedSlots` itself is
/// NOT a member anywhere on Chrome 145's surface (shape audit: the
/// engine's Element-level ghost left with the 刀55 kitchen sink), so a
/// light child answers undefined there.
#[test]
fn slot_assignment_apis_are_present_and_empty() {
    let mut rt = setup_runtime(r#"<slot id="s"><span id="c"></span></slot>"#);
    let assigned = rt
        .evaluate(
            "const s = document.getElementById('s'); \
                 [typeof s.assignedElements, s.assignedElements().length, \
                  typeof s.assignedNodes, s.assignedNodes().length, \
                  String(document.getElementById('c').assignedSlots)].join('|')",
        )
        .unwrap();
    assert_eq!(
        assigned,
        serde_json::json!("function|0|function|0|undefined")
    );
    let is_slot = rt
        .evaluate("document.getElementById('s') instanceof HTMLSlotElement")
        .unwrap();
    assert_eq!(is_slot, serde_json::json!(true));
}

/// Native shadow trees: attachShadow registers a real arena root with
/// its own child list, so the ordinary nid-based Node methods operate on
/// the shadow tree — while the light tree, document queries, and shadow
/// queries each stay inside their own scope.
#[test]
fn attach_shadow_builds_a_real_scoped_tree() {
    let mut rt = setup_runtime(r#"<div id="host"><span id="light">L</span></div>"#);
    let out = rt
        .evaluate(
            "const host = document.getElementById('host'); \
                 const sr = host.attachShadow({ mode: 'open' }); \
                 sr.innerHTML = '<p id=\"shadow-p\">S</p>'; \
                 [ \
                   sr instanceof ShadowRoot, \
                   sr instanceof DocumentFragment, \
                   sr.nodeType, \
                   sr.nodeName, \
                   sr.host === host, \
                   host.shadowRoot === sr, \
                   sr.querySelector('#shadow-p').textContent, \
                   document.querySelector('#shadow-p') === null, \
                   document.getElementById('shadow-p') === null, \
                   host.querySelector('#light') !== null, \
                   sr.querySelector('#light') === null, \
                   sr.firstChild.nodeType, \
                   sr.textContent \
                 ].join('|')",
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("true|true|11|#document-fragment|true|true|S|true|true|true|true|1|S")
    );
}

/// The declarative face of the same contract (#87): a
/// `<template shadowrootmode>` parsed straight from HTML upgrades into
/// the native shadow root the platform builds at parse time — the
/// shell is gone, the host's light tree keeps only real children, and
/// JS sees the root exactly as if attachShadow had run.
#[test]
fn declarative_shadow_template_upgrades_at_parse() {
    let mut rt = setup_runtime(
        r#"<div id="host"><template shadowrootmode="open"><p id="shadow-p">S</p></template><span id="light">L</span></div>"#,
    );
    let out = rt
        .evaluate(
            "const host = document.getElementById('host'); \
                 const sr = host.shadowRoot; \
                 [ \
                   sr instanceof ShadowRoot, \
                   sr.host === host, \
                   sr.querySelector('#shadow-p').textContent, \
                   document.querySelector('#shadow-p') === null, \
                   host.querySelector('#light') !== null, \
                   host.children.length, \
                   document.querySelector('template') === null \
                 ].join('|')",
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("true|true|S|true|true|1|true"));
}

/// Custom elements inside a shadow tree connect and disconnect with their
/// host. The insertion/removal scans must carry shadow-including element
/// candidates; light-tree-only scans never see the CE at all.
#[test]
fn custom_elements_inside_shadow_connect_and_disconnect_with_host() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            globalThis.__log = [];
            customElements.define('x-sh-ce', class extends HTMLElement {
              connectedCallback() { globalThis.__log.push('conn'); }
              disconnectedCallback() { globalThis.__log.push('dis'); }
            });
            const host = document.createElement('div');
            const sr = host.attachShadow({ mode: 'open' });
            sr.innerHTML = '<x-sh-ce></x-sh-ce>';
            document.body.appendChild(host);
            const attached = globalThis.__log.join(',');
            host.remove();
            attached + '|' + globalThis.__log.join(',')
            "#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("conn|conn,dis"));
}

/// A document without a browsing context does not use the window registry.
/// Elements created there upgrade only after adoption into the live
/// document — Chrome truth for createHTMLDocument is `|ctor,conn`.
#[test]
fn custom_elements_created_in_detached_document_upgrade_after_adoption() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            globalThis.__log = [];
            customElements.define('x-ad-ce', class extends HTMLElement {
              constructor() { super(); globalThis.__log.push('ctor'); }
              connectedCallback() { globalThis.__log.push('conn'); }
              disconnectedCallback() { globalThis.__log.push('dis'); }
            });
            const d2 = document.implementation.createHTMLDocument('x');
            const el = d2.createElement('x-ad-ce');
            d2.body.appendChild(el);
            const before = globalThis.__log.join(',');
            document.body.appendChild(el);
            before + '|' + globalThis.__log.join(',')
            "#,
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("|ctor,conn"));
}

/// Shadow-root identity contract: closed mode hides the root from the
/// host property, getRootNode answers per scope (default stops at the
/// ShadowRoot, composed crosses the host edge), connectivity follows the
/// host, re-attachment throws, and there is no public constructor.
#[test]
fn shadow_root_identity_get_root_and_connectivity() {
    let mut rt = setup_runtime(r#"<div id="host"></div>"#);
    let out = rt
        .evaluate(
            "const host = document.getElementById('host'); \
                 const sr = host.attachShadow({ mode: 'closed' }); \
                 sr.innerHTML = '<span id=\"in-shadow\"></span>'; \
                 const inner = sr.querySelector('#in-shadow'); \
                 const results = [ \
                   host.shadowRoot === null, \
                   inner.getRootNode() === sr, \
                   inner.getRootNode({ composed: true }) === document, \
                   inner.isConnected === true, \
                   sr.isConnected === true \
                 ]; \
                 try { host.attachShadow({ mode: 'open' }); results.push(false); } \
                 catch (e) { results.push(e.name === 'NotSupportedError'); } \
                 try { new ShadowRoot(); results.push(false); } \
                 catch (e) { results.push(e instanceof TypeError); } \
                 results.join('|')",
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("true|true|true|true|true|true|true"));
}

/// Per WHATWG DOM §4.2.4 ("pre-insert") and Chrome, `ShadowRoot` inherits from
/// `DocumentFragment`: inserting a `ShadowRoot` into one of its own shadow
/// descendants (or inserting a shadow host into its own `ShadowRoot`) throws
/// `HierarchyRequestError` and leaves the shadow tree intact, while inserting
/// a `ShadowRoot` into a non-descendant node unwraps its children. Detached
/// hosts: content is connected exactly when the host is.
#[test]
fn shadow_content_is_never_unwrapped_and_follows_host_connectivity() {
    let mut rt = setup_runtime(r#"<div id="host"></div>"#);
    let out = rt
        .evaluate(
            "const host = document.getElementById('host'); \
                 const sr = host.attachShadow({ mode: 'open' }); \
                 sr.innerHTML = '<b>one</b>'; \
                 const b = sr.firstChild; \
                 let childErr = ''; \
                 try { b.appendChild(sr); } catch (e) { childErr = e.name; } \
                 let hostInSrErr = ''; \
                 try { sr.appendChild(host); } catch (e) { hostInSrErr = e.name; } \
                 const guardHeld = childErr === 'HierarchyRequestError' \
                   && hostInSrErr === 'HierarchyRequestError' \
                   && sr.innerHTML === '<b>one</b>'; \
                 document.body.appendChild(sr); \
                 const bodyUnwrapped = sr.innerHTML === '' \
                   && document.body.querySelector('b')?.textContent === 'one'; \
                 const detached = document.createElement('div'); \
                 const sr2 = detached.attachShadow({ mode: 'open' }); \
                 sr2.innerHTML = '<i>x</i>'; \
                 const inner = sr2.querySelector('i'); \
                 const whileDetached = inner.isConnected === false; \
                 document.body.appendChild(detached); \
                 [guardHeld, bodyUnwrapped, whileDetached, inner.isConnected === true].join('|')",
        )
        .unwrap();
    assert_eq!(out, serde_json::json!("true|true|true|true"));
}

/// Slot assignment real values over a native shadow tree: exact name
/// matching (slot attr ↔ slot name), first unnamed slot absorbs
/// nameless light children, an unreferenced name leaves assignedSlots
/// empty, and an unassigned slot serves its fallback children.
#[test]
fn slot_assignment_serves_light_children_through_the_shadow() {
    let mut rt = setup_runtime(
        r#"<my-host id="h"><span slot="a" id="sa">A</span><span id="anon">B</span><span slot="nobody" id="nb"></span></my-host>"#,
    );
    let out = rt
            .evaluate(
                "const host = document.getElementById('h'); \
                 const sr = host.attachShadow({ mode: 'open' }); \
                 sr.innerHTML = '<slot name=\"a\"></slot><slot id=\"def\"></slot><slot name=\"ghost\">fallback</slot>'; \
                 const named = sr.querySelector('slot[name=\"a\"]'); \
                 const def = sr.getElementById('def'); \
                 const ghost = sr.querySelector('slot[name=\"ghost\"]'); \
                 const sa = document.getElementById('sa'); \
                 const anon = document.getElementById('anon'); \
                 const nb = document.getElementById('nb'); \
                 [ \
                   named.assignedNodes().length, \
                   named.assignedNodes()[0] === sa, \
                   named.assignedElements().length, \
                   typeof sa.assignedSlots, \
                   sa.assignedSlot === named, \
                   def.assignedNodes().length, \
                   def.assignedNodes()[0] === anon, \
                   def.assignedElements().length, \
                   ghost.assignedNodes().length, \
                   ghost.assignedNodes({ flatten: true })[0].textContent, \
                   ghost.assignedElements().length \
                 ].join('|')",
            )
            .unwrap();
    assert_eq!(
        out,
        serde_json::json!("1|true|1|undefined|true|1|true|1|0|fallback|0")
    );
}

/// Shadow layout phase 2, composition: a shadow host's box contains its
/// shadow tree, not its light children — gBCR on shadow content reports
/// real composed-tree geometry, while unassigned light children report
/// nothing (no box, per spec).
#[cfg(feature = "screenshot")]
#[test]
fn shadow_content_renders_unassigned_light_children_do_not() {
    let mut rt = setup_runtime(r#"<div id="host"><span id="orphan">hidden</span></div>"#);
    let result = rt
        .evaluate(
            r#"
            const host = document.getElementById('host');
            const sr = host.attachShadow({ mode: 'open' });
            sr.innerHTML = '<div id="in-shadow" style="width:60px;height:30px"></div>';
            const inner = sr.getElementById('in-shadow');
            const r = inner.getBoundingClientRect();
            const orphan = document.getElementById('orphan').getBoundingClientRect();
            const hostR = host.getBoundingClientRect();
            return [r.width, r.height, orphan.width, orphan.height,
                    hostR.width >= r.width - 0.5, hostR.height >= r.height - 0.5];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(parts[0], serde_json::json!(60), "shadow box has real width");
    assert_eq!(
        parts[1],
        serde_json::json!(30),
        "shadow box has real height"
    );
    assert_eq!(
        parts[2],
        serde_json::json!(0),
        "unassigned light child renders nothing"
    );
    assert_eq!(parts[3], serde_json::json!(0), "no height either");
    assert_eq!(
        parts[4],
        serde_json::json!(true),
        "host wraps the shadow box"
    );
    assert_eq!(
        parts[5],
        serde_json::json!(true),
        "host height tracks shadow content"
    );
}

/// Slot composition: slotted light children render AT their slot's
/// position inside the shadow tree, and a slot with no assignment serves
/// its fallback children in place.
#[cfg(feature = "screenshot")]
#[test]
fn slotted_light_children_render_at_the_slot_position() {
    let mut rt = setup_runtime(
        r#"<my-el id="h"><b slot="t" id="slotted" style="display:block;width:44px;height:11px">S</b></my-el>"#,
    );
    let result = rt.evaluate(r#"
            const host = document.getElementById('h');
            const sr = host.attachShadow({ mode: 'open' });
            sr.innerHTML = '<div style="height:10px" id="pad"></div><slot name="t" id="sl"></slot><slot name="none" id="fb"><i id="fi" style="display:block;width:22px;height:7px"></i></slot>';
            const slotted = document.getElementById('slotted').getBoundingClientRect();
            const pad = sr.getElementById('pad').getBoundingClientRect();
            const fb = sr.getElementById('fi').getBoundingClientRect();
            const slotBox = sr.getElementById('sl').getBoundingClientRect();
            return [slotted.width, slotted.height,
                    Math.abs(slotted.y - (pad.y + pad.height)) < 0.5,
                    fb.width, slotBox.width];
        "#).unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(44),
        "slotted child keeps its own size"
    );
    assert_eq!(parts[1], serde_json::json!(11), "slotted child height");
    assert_eq!(
        parts[2],
        serde_json::json!(true),
        "slotted child sits at the slot's position (after the pad div)"
    );
    assert_eq!(
        parts[3],
        serde_json::json!(22),
        "fallback child renders in the empty slot"
    );
    assert_eq!(
        parts[4],
        serde_json::json!(0),
        "the slot element itself never boxes"
    );
}

/// Flat-tree inheritance through the slot, pinned to local Chrome
/// (2026-09-16, headless 152): inherited properties reach a slotted
/// light child FROM THE SLOT — `color` declared on the slot colors the
/// slotted span, and with it undeclared the host's value walks through.
/// (The classic "slotted content only takes ::slotted rules" gotcha is
/// about selector matching crossing the boundary, not inheritance.)
#[cfg(feature = "screenshot")]
#[test]
fn slotted_content_inherits_through_the_slot() {
    let mut rt = setup_runtime(
        r#"<div id="outer" style="color:rgb(0,0,255)"><my-el id="h1"><span id="s1">a</span></my-el><my-el id="h2"><span id="s2">b</span></my-el></div>"#,
    );
    let result = rt
        .evaluate(
            r#"
            const sr1 = document.getElementById('h1').attachShadow({ mode: 'open' });
            sr1.innerHTML = '<slot style="color:rgb(255,0,0)"></slot>';
            const sr2 = document.getElementById('h2').attachShadow({ mode: 'open' });
            sr2.innerHTML = '<slot></slot>';
            return [getComputedStyle(document.getElementById('s1')).color,
                    getComputedStyle(sr1.querySelector('slot')).color,
                    getComputedStyle(document.getElementById('s2')).color,
                    getComputedStyle(sr2.querySelector('slot')).color];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!("rgb(255, 0, 0)"),
        "color declared on the slot inherits into the slotted light child"
    );
    assert_eq!(
        parts[1],
        serde_json::json!("rgb(255, 0, 0)"),
        "the slot itself computes its inline color (not a JS-side fallback)"
    );
    assert_eq!(
        parts[2],
        serde_json::json!("rgb(0, 0, 255)"),
        "with the slot undeclared, blue walks outer -> host -> slot -> slotted"
    );
    assert_eq!(
        parts[3],
        serde_json::json!("rgb(0, 0, 255)"),
        "shadow content itself inherits from the host"
    );
}

/// Shadow `<style>` joins the CSS pool and styles shadow content; rules
/// match by class across the tree scopes (global-pool approximation).
#[cfg(feature = "screenshot")]
#[test]
fn shadow_style_sheets_style_shadow_content() {
    let mut rt = setup_runtime(r#"<div id="host"></div>"#);
    let result = rt.evaluate(r#"
            const host = document.getElementById('host');
            const sr = host.attachShadow({ mode: 'open' });
            sr.innerHTML = '<style>.card { width: 120px; height: 55px; }</style><div class="card" id="c"></div>';
            const c = sr.getElementById('c');
            const r = c.getBoundingClientRect();
            const cs = getComputedStyle(c);
            return [r.width, r.height, cs.width];
        "#).unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(120),
        "shadow style sizes the card"
    );
    assert_eq!(
        parts[1],
        serde_json::json!(55),
        "height from the shadow sheet"
    );
    assert_eq!(
        parts[2],
        serde_json::json!("120px"),
        "getComputedStyle sees the shadow rule"
    );
}

/// obscura#993 lineage: custom elements created AFTER define() must upgrade.
/// craigslist's search shell defines <cl-search-result> at boot, then
/// document.createElement's one per result inside the fetch callback — the
/// parse-time sweep in define() never sees those, so the shell rendered an
/// empty list. createElement must hand back an already-upgraded element
/// (methods attached, connectedCallback held while detached) and appendChild
/// must fire the callback so the element can render its own children.
#[test]
fn custom_elements_created_after_define_upgrade_on_insert() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let js = r#"
        globalThis.__log = [];
        customElements.define('ce-after', class extends HTMLElement {
          connectedCallback() {
            globalThis.__log.push('ccb');
            const a = document.createElement('a');
            a.className = 'hit'; a.textContent = 'go';
            this.appendChild(a);
          }
        });
        const el = document.createElement('ce-after');
        const bornUpgraded = typeof el.connectedCallback === 'function';
        const silentWhileDetached = globalThis.__log.join('') === '';
        document.body.appendChild(el);
        const out = {
          bornUpgraded: bornUpgraded,
          silentWhileDetached: silentWhileDetached,
          firedOnInsert: globalThis.__log.join('') === 'ccb',
          rendered: document.querySelectorAll('ce-after a.hit').length === 1,
          text: document.querySelector('ce-after a.hit').textContent
        };
        out
    "#;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "bornUpgraded": true,
            "silentWhileDetached": true,
            "firedOnInsert": true,
            "rendered": true,
            "text": "go"
        })
    );
}

/// The markup half of the same hole: elements entering through innerHTML
/// markup (never seen by createElement) must upgrade on the connected
/// container. Scripts inside innerHTML stay inert per spec — elements do not.
#[test]
fn custom_elements_in_innerhtml_markup_upgrade_when_connected() {
    let mut rt = setup_runtime("<html><body><div id='host'></div></body></html>");
    let js = r#"
        globalThis.__n = 0;
        customElements.define('ce-markup', class extends HTMLElement {
          connectedCallback() { globalThis.__n++; this.setAttribute('data-seen', 'yes'); }
        });
        const host = document.getElementById('host');
        host.innerHTML = '<p>x</p><ce-markup></ce-markup>';
        const fired = globalThis.__n === 1;
        const seen = document.querySelector('ce-markup').getAttribute('data-seen');
        host.innerHTML = '<ce-markup id="two"></ce-markup>';
        ({ fired: fired, seen: seen, refire: globalThis.__n === 2 })
    "#;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(
        v,
        serde_json::json!({ "fired": true, "seen": "yes", "refire": true })
    );
}

/// Chrome's connect/disconnect cycle: an upgraded element leaving the
/// document fires disconnectedCallback, and a later re-insertion fires
/// connectedCallback again — move/reshuffle logic in lit-style frameworks
/// depends on the pairing.
#[test]
fn custom_elements_reconnect_refires_connected_callback() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let js = r#"
        globalThis.__log = [];
        customElements.define('ce-cycle', class extends HTMLElement {
          connectedCallback() { globalThis.__log.push('c'); }
          disconnectedCallback() { globalThis.__log.push('d'); }
        });
        const el = document.createElement('ce-cycle');
        document.body.appendChild(el);
        document.body.removeChild(el);
        document.body.appendChild(el);
        globalThis.__log.join('')
    "#;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(v, serde_json::json!("cdc"));
}

/// #55: upgrades never ran the author's constructor. The old code called
/// `cls.call(el)`, which throws for any real class — ES classes refuse a
/// plain .call, Babel's _classCallCheck refuses a foreign `this` — and the
/// registry's inner catch swallowed the throw, so constructor field
/// initialization (shadow roots, reactive stores) never landed and every
/// custom element stayed a dead shell. Upgrade must drive the real
/// [[Construct]] path with `this` rebound to the live element, on all three
/// upgrade routes: define-sweep of pre-existing markup, createElement
/// born-upgrade, and innerHTML insertion.
#[test]
fn custom_elements_upgrade_runs_constructor_field_init() {
    let mut rt = setup_runtime("<html><body><ce-field></ce-field></body></html>");
    let js = r#"
        globalThis.__ran = 0;
        class FieldEl extends HTMLElement {
          constructor() {
            super();
            globalThis.__ran++;
            this._store = { n: 7 };
            this.attachShadow({ mode: 'open' });
          }
          get storeN() { return this._store.n; }
        }
        customElements.define('ce-field', FieldEl);
        const swept = document.querySelector('ce-field');
        const made = document.createElement('ce-field');
        document.body.appendChild(made);
        const host = document.createElement('div');
        host.innerHTML = '<ce-field></ce-field>';
        document.body.appendChild(host);
        const markup = host.querySelector('ce-field');
        ({
          sweepFields: swept._store !== undefined && swept._store.n === 7,
          sweepShadow: !!swept.shadowRoot,
          sweepInstanceOf: swept instanceof FieldEl,
          sweepMethod: swept.storeN === 7,
          madeFields: made._store !== undefined && made._store.n === 7,
          madeShadow: !!made.shadowRoot,
          markupFields: markup._store !== undefined,
          ctorRanOnAllRoutes: globalThis.__ran === 3,
          identityHoldsAfterUpgrade: document.querySelector('ce-field') === swept
        })
    "#;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "sweepFields": true,
            "sweepShadow": true,
            "sweepInstanceOf": true,
            "sweepMethod": true,
            "madeFields": true,
            "madeShadow": true,
            "markupFields": true,
            "ctorRanOnAllRoutes": true,
            "identityHoldsAfterUpgrade": true
        })
    );
}

/// #55's dogfood shape: xhs's <xhs-publish-btn> is a Babel-compiled
/// function-class (not native class syntax) whose super-call goes through
/// Reflect.construct(HTMLElement, [], Derived) — Babel's _callSuper. The
/// upgrade path must land its field initialization exactly like a native
/// class: _possibleConstructorReturn adopts the object the base constructor
/// returned (the live element) and every `_classCallCheck`/field write that
/// follows targets it.
#[test]
fn custom_elements_babel_style_class_upgrades_with_fields() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let js = r#"
        globalThis.__log = [];
        function _check(self, t) {
          if (!(self instanceof t)) throw new TypeError('Cannot call a class as a function');
        }
        function _possible(self, call) {
          if (call && (typeof call === 'object' || typeof call === 'function')) return call;
          throw new TypeError('Super expression must either be null or a function');
        }
        // Babel ES5 shape: function class, prototype chain wired by hand,
        // super via Reflect.construct(HTMLElement, [], Derived).
        function BabelCE() {
          _check(this, BabelCE);
          var e = _possible(this, Reflect.construct(HTMLElement, [], BabelCE));
          e._sr = e.attachShadow({ mode: 'open' });
          e._props = { isPublish: 'yes' };
          e._listener = function (ev) { globalThis.__log.push('pub'); };
          e.addEventListener('publish', e._listener);
          return e;
        }
        Object.setPrototypeOf(BabelCE, HTMLElement);
        BabelCE.prototype = Object.create(HTMLElement.prototype);
        BabelCE.prototype.constructor = BabelCE;
        BabelCE.prototype.readBack = function () { return this._props.isPublish; };
        customElements.define('ce-babel', BabelCE);
        const el = document.createElement('ce-babel');
        document.body.appendChild(el);
        el.dispatchEvent(new CustomEvent('publish'));
        ({
          fieldsLanded: el._props !== undefined && el._props.isPublish === 'yes',
          shadowLanded: !!el.shadowRoot,
          instanceof: el instanceof BabelCE,
          methodWorks: el.readBack() === 'yes',
          listenerWired: globalThis.__log.join('') === 'pub'
        })
    "#;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "fieldsLanded": true,
            "shadowLanded": true,
            "instanceof": true,
            "methodWorks": true,
            "listenerWired": true
        })
    );
}

/// #55 second face: Chrome lets page code mint an element with
/// new (customElements.get(name))() — detached, constructor run,
/// connectedCallback waiting for insertion, identity equal to every later
/// lookup. Unregistered construction (new HTMLElement(), or a subclass
/// never passed to define) keeps throwing the Illegal constructor.
#[test]
fn custom_elements_construct_via_registry_new_is_authorized() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let js = r#"
        globalThis.__log = [];
        globalThis.__attrs = [];
        globalThis.__ctors = 0;
        const cls = class MintedEl extends HTMLElement {
          static observedAttributes = ['data-x'];
          constructor() { super(); globalThis.__ctors++; this._made = true; }
          attributeChangedCallback(n, o, v) { globalThis.__attrs.push(n + ':' + o + '>' + v); }
          connectedCallback() { globalThis.__log.push('c'); }
        };
        customElements.define('ce-mint', cls);
        const el = new (customElements.get('ce-mint'))();
        const detachedQuiet = globalThis.__log.join('') === '';
        const wasDetached = el.isConnected === false; // read before insertion
        el.setAttribute('data-x', '1');
        el.id = 'minted';
        document.body.appendChild(el);
        ({
          tagName: el.tagName,
          detached: wasDetached && detachedQuiet,
          fieldsRan: el._made === true,
          ctorOnce: globalThis.__ctors === 1,
          attrBeforeInsert: globalThis.__attrs.join(',') === 'data-x:null>1',
          instanceof: el instanceof cls,
          firedOnInsert: globalThis.__log.join('') === 'c',
          identityAfterInsert: document.getElementById('minted') === el
        })
    "#;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "tagName": "CE-MINT",
            "detached": true,
            "fieldsRan": true,
            "ctorOnce": true,
            "attrBeforeInsert": true,
            "instanceof": true,
            "firedOnInsert": true,
            "identityAfterInsert": true
        })
    );
}

/// The authorization gate's negative space (#55): direct construction of
/// the engine's interface classes stays illegal — `new HTMLElement()` and
/// unregistered subclasses throw the same Illegal constructor Chrome does,
/// so the nid gate can't be bypassed by page code that merely looks like a
/// registered definition.
#[test]
fn custom_elements_unregistered_construction_still_throws() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let js = r#"
        let direct = '', sub = '';
        try { new HTMLElement(); } catch (e) { direct = e.name; }
        const Unregistered = class extends HTMLElement {};
        try { new Unregistered(); } catch (e) { sub = e.name; }
        ({ direct: direct, sub: sub })
    "#;
    let v = rt.evaluate(js).unwrap();
    assert_eq!(
        v,
        serde_json::json!({ "direct": "TypeError", "sub": "TypeError" })
    );
}

/// attributeChangedCallback never fired (upgrade, parser-created, setAttribute
/// …), so micro-app's <micro-app name url> never learned its app name and the
/// WeChat store goods page stayed blank (2026-11-03). The expected log is the
/// real-Chrome answer (Chrome 156 headless, same script, line for line).
#[tokio::test(flavor = "current_thread")]
async fn custom_element_attribute_changed_like_chrome() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt.evaluate(r##"(function () {
        const log=[];class X extends HTMLElement{static get observedAttributes(){return ["name","url","class","id"]}constructor(){super();log.push("ctor:"+this.getAttribute("name"))}attributeChangedCallback(n,o,v,ns){log.push("acc:"+n+"="+o+">"+v+(ns?"@"+ns:""))}connectedCallback(){log.push("conn")}}
var d=document.createElement("div");d.innerHTML="<x-pre name=a url=b other=q></x-pre>";document.body.appendChild(d);customElements.define("x-pre",X);log.push("#define");
var d2=document.createElement("div");d2.innerHTML="<x-pre name=c></x-pre>";log.push("#innerHTML-detached");document.body.appendChild(d2);log.push("#append");
var e=document.createElement("x-pre");log.push("#create");e.setAttribute("name","z");e.setAttribute("name","z");e.setAttribute("other","1");e.removeAttribute("name");e.removeAttribute("name");e.toggleAttribute("url");e.id="i1";e.className="k";e.classList.add("k2");e.setAttributeNS("urn:x","name","ns");log.push("#attrs");
var a=document.createAttribute("url");a.value="v1";e.setAttributeNode(a);a.value="v2";log.push("#attrnode");
var c=e.cloneNode();log.push("#clone");
class Y extends HTMLElement{attributeChangedCallback(n){log.push("Y:"+n)}}Y.observedAttributes=["p"];customElements.define("y-el",Y);var y=document.createElement("y-el");y.setAttribute("p","1");
class Z extends HTMLElement{static get observedAttributes(){return ["p"]}}customElements.define("z-el",Z);Z.prototype.attributeChangedCallback=function(n){log.push("Z-late:"+n)};var z=document.createElement("z-el");z.setAttribute("p","1");
        return JSON.stringify(log);
    })()"##).unwrap();
    let got: Vec<String> = serde_json::from_str(v.as_str().unwrap()).unwrap();
    let want: Vec<&str> = vec![
        "ctor:a",
        "acc:name=null>a",
        "acc:url=null>b",
        "conn",
        "#define",
        "ctor:c",
        "acc:name=null>c",
        "#innerHTML-detached",
        "conn",
        "#append",
        "ctor:null",
        "#create",
        "acc:name=null>z",
        "acc:name=z>z",
        "acc:name=z>null",
        "acc:url=null>",
        "acc:id=null>i1",
        "acc:class=null>k",
        "acc:class=k>k k2",
        "acc:name=null>ns@urn:x",
        "#attrs",
        "acc:url=>v1",
        "acc:url=v1>v2",
        "#attrnode",
        "ctor:ns",
        "acc:url=null>v2",
        "acc:id=null>i1",
        "acc:class=null>k k2",
        "acc:name=null>ns@urn:x",
        "#clone",
        "Y:p",
    ];
    assert_eq!(got, want);
}

/// Chrome 157: Document, Element and ShadowRoot expose the registry the node
/// was created with. The window registry is the default; createElement and
/// attachShadow can pass another one, including null. initialize() fills
/// only the nulls and upgrades those elements against that registry.
#[test]
fn custom_element_registry_association_matches_chrome_157() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
        .evaluate(
            r#"
        const R = new CustomElementRegistry();
        class E extends HTMLElement {}
        R.define('x-cer-157', E);
        const div = document.createElement('div');
        const scoped = document.createElement('div', { customElementRegistry: R });
        const blank = document.createElement('span', { customElementRegistry: null });
        const host = document.createElement('div');
        const sr = host.attachShadow({ mode: 'open', customElementRegistry: R });
        const srNull = document.createElement('div').attachShadow({ mode: 'open', customElementRegistry: null });
        const raw = document.createElement('x-cer-157', { customElementRegistry: null });
        const born = raw instanceof E;
        R.initialize(raw);
        const innerHost = document.createElement('div');
        const innerSr = innerHost.attachShadow({ mode: 'open', customElementRegistry: null });
        const inner = document.createElement('b', { customElementRegistry: null });
        innerSr.appendChild(inner);
        R.initialize(innerSr);
        let bad = '';
        try { document.createElement('div', { customElementRegistry: {} }); }
        catch (e) { bad = e.name + ': ' + e.message; }
        let initNull = '';
        try { R.initialize(null); }
        catch (e) { initNull = e.name + ': ' + e.message; }
        const d = Object.getOwnPropertyDescriptor(Element.prototype, 'customElementRegistry');
        ({
          doc: document.customElementRegistry === customElements,
          div: div.customElementRegistry === customElements,
          scoped: scoped.customElementRegistry === R,
          blank: blank.customElementRegistry,
          sr: sr.customElementRegistry === R,
          srNull: srNull.customElementRegistry,
          plainSr: document.createElement('div').attachShadow({ mode: 'open' }).customElementRegistry === customElements,
          born, upgraded: raw instanceof E, rawReg: raw.customElementRegistry === R,
          inner: inner.customElementRegistry === R,
          shadowFilled: innerSr.customElementRegistry === R,
          bad, initNull,
          ro: !!(d && d.get && !d.set && d.enumerable && d.configurable),
          constructed: R instanceof CustomElementRegistry && R !== customElements,
        })
        "#,
        )
        .unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "doc": true,
            "div": true,
            "scoped": true,
            "blank": null,
            "sr": true,
            "srNull": null,
            "plainSr": true,
            "born": false,
            "upgraded": true,
            "rawReg": true,
            "inner": true,
            "shadowFilled": true,
            "bad": "TypeError: Failed to execute 'createElement' on 'Document': Failed to read the 'customElementRegistry' property from 'ElementCreationOptions': Failed to convert value to 'CustomElementRegistry'.",
            "initNull": "TypeError: Failed to execute 'initialize' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
            "ro": true,
            "constructed": true,
        })
    );
}

/// Chrome's custom-element reaction ordering contracts, now driven by the
/// Rust scan payload rather than JS re-walking the subtree: move is a
/// disconnect+connect pair, constructor reentrancy stays depth-first,
/// removal is preorder, and innerHTML upgrades parent before child.
#[test]
fn custom_element_scan_reaction_order_matches_chrome() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            const out = [];
            (() => {
              const log = [];
              customElements.define('x-rq-move', class extends HTMLElement {
                connectedCallback() { log.push('c'); }
                disconnectedCallback() { log.push('d'); }
              });
              const a = document.createElement('div'), b = document.createElement('div');
              document.body.appendChild(a); document.body.appendChild(b);
              const e = document.createElement('x-rq-move');
              a.appendChild(e);
              log.length = 0;
              b.appendChild(e);
              out.push(log.join(','));
              a.remove(); b.remove();
            })();
            (() => {
              const log = [];
              customElements.define('x-rq-h', class extends HTMLElement {
                connectedCallback() {
                  log.push('h+');
                  if (!this.querySelector('x-rq-l')) this.appendChild(document.createElement('x-rq-l'));
                  log.push('h-done');
                }
              });
              customElements.define('x-rq-l', class extends HTMLElement {
                connectedCallback() { log.push('l+'); }
              });
              const h = document.createElement('x-rq-h');
              document.body.appendChild(h);
              out.push(log.join(','));
              h.remove();
            })();
            (() => {
              const log = [];
              customElements.define('x-rq-dp', class extends HTMLElement {
                disconnectedCallback() { log.push('p-'); }
              });
              customElements.define('x-rq-dc', class extends HTMLElement {
                disconnectedCallback() { log.push('c-'); }
              });
              const w = document.createElement('div');
              w.innerHTML = '<x-rq-dp><x-rq-dc></x-rq-dc></x-rq-dp>';
              document.body.appendChild(w);
              log.length = 0;
              w.remove();
              out.push(log.join(','));
            })();
            (() => {
              const log = [];
              customElements.define('x-rq-up', class extends HTMLElement {
                constructor() { super(); log.push('p-ctor'); }
                connectedCallback() { log.push('p+'); }
              });
              customElements.define('x-rq-uc', class extends HTMLElement {
                constructor() { super(); log.push('c-ctor'); }
                connectedCallback() { log.push('c+'); }
              });
              const w = document.createElement('div');
              document.body.appendChild(w);
              w.innerHTML = '<x-rq-up><x-rq-uc></x-rq-uc></x-rq-up>';
              out.push(log.join(','));
            })();
            out.join('|')
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("d,c|h+,l+,h-done|p-,c-|p-ctor,p+,c-ctor,c+")
    );
}

/// Scoped registries can reuse the same custom-element name with different
/// observed-attribute lists. The attribute reaction must follow the registry
/// whose definition upgraded the element, not the window registry or the
/// element's tag name alone.
#[test]
fn custom_element_attribute_reaction_uses_upgrading_scoped_registry() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            const log = [];
            const R = new CustomElementRegistry();
            class S extends HTMLElement {
              static observedAttributes = ['data-s'];
              attributeChangedCallback(n, o, v) { log.push('s:' + n + ':' + o + '>' + v); }
            }
            class W extends HTMLElement {
              static observedAttributes = ['data-w'];
              attributeChangedCallback(n, o, v) { log.push('w:' + n + ':' + o + '>' + v); }
            }
            R.define('x-scoped-attr', S);
            customElements.define('x-scoped-attr', W);
            const el = document.createElement('x-scoped-attr', { customElementRegistry: R });
            el.setAttribute('data-s', '1');
            el.setAttribute('data-w', '2');
            el.removeAttribute('data-s');
            const win = document.createElement('x-scoped-attr');
            win.setAttribute('data-s', '3');
            win.setAttribute('data-w', '4');
            log.join(',')
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("s:data-s:null>1,s:data-s:1>null,w:data-w:null>4")
    );
}

/// Upgrade-time attribute reactions follow the element's attribute-list
/// order — not the observedAttributes declaration order — with null old
/// values, after the constructor and before connectedCallback. Rust owns
/// the enumeration (ce_upgrade_attrs); JS only invokes the callbacks.
#[test]
fn custom_element_upgrade_attribute_reactions_follow_attribute_order() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            const log = [];
            const el = document.createElement('x-up-attrs');
            el.setAttribute('data-a', '1');
            el.setAttribute('data-z', '9');
            el.setAttribute('data-b', '2');
            document.body.appendChild(el);
            class XUpAttrs extends HTMLElement {
              static observedAttributes = ['data-b', 'data-a'];
              constructor() { super(); log.push('ctor'); }
              attributeChangedCallback(n, o, v) { log.push('ac:' + n + ':' + o + '>' + v); }
              connectedCallback() { log.push('conn'); }
            }
            customElements.define('x-up-attrs', XUpAttrs);
            log.join(',')
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("ctor,ac:data-a:null>1,ac:data-b:null>2,conn")
    );
}

/// The upgrade-time enumeration is lazy — it runs after the constructor,
/// so constructor-authored mutations shape what fires. The element is
/// already upgraded while its constructor runs: a constructor write to an
/// observed attribute fires through the write path immediately, and the
/// post-construction enumeration then covers every observed attribute
/// still present (constructor-added ones included, always with a null
/// old value); a constructor-removed attribute is absent from the
/// enumeration entirely.
#[test]
fn custom_element_upgrade_attribute_enumeration_is_lazy() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            const log = [];
            const el = document.createElement('x-lazy-attrs');
            el.setAttribute('data-kept', '1');
            el.setAttribute('data-dropped', '1');
            document.body.appendChild(el);
            class XLazyAttrs extends HTMLElement {
              static observedAttributes = ['data-kept', 'data-dropped', 'data-added'];
              constructor() {
                super();
                this.setAttribute('data-added', 'x');
                this.removeAttribute('data-dropped');
                log.push('ctor');
              }
              attributeChangedCallback(n, o, v) { log.push('ac:' + n + ':' + o + '>' + v); }
              connectedCallback() { log.push('conn'); }
            }
            customElements.define('x-lazy-attrs', XLazyAttrs);
            log.join(',')
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!(
            "ac:data-added:null>x,ac:data-dropped:1>null,ctor,ac:data-kept:null>1,ac:data-added:null>x,conn"
        )
    );
}

/// Polyfills such as Polymer/ShadyDOM overwrite `window.ShadowRoot` with a
/// `DocumentFragment` subclass and then pass those fragments to
/// `appendChild` / `insertBefore` / `replaceChild`. Native insertion must
/// still unwrap any non-native `DocumentFragment` instead of inserting a
/// `#document-fragment` node into the tree, while real native `ShadowRoot`
/// instances remain protected from unwrapping.
#[test]
fn shadow_root_global_override_still_unwraps_document_fragments() {
    let mut rt = setup_runtime("<html><body><div id=\"host\"></div></body></html>");
    let out = rt
        .evaluate(
            r#"
            function FakeShadowRoot() {}
            FakeShadowRoot.prototype = Object.create(DocumentFragment.prototype);
            FakeShadowRoot.prototype.constructor = FakeShadowRoot;
            window.ShadowRoot = FakeShadowRoot;

            const host = document.getElementById('host');
            const frag = document.createDocumentFragment();
            Object.setPrototypeOf(frag, FakeShadowRoot.prototype);
            const span = document.createElement('span');
            span.textContent = 'unwrapped';
            frag.appendChild(span);
            host.appendChild(frag);

            const nativeHost = document.createElement('div');
            const realSr = nativeHost.attachShadow({ mode: 'open' });
            const p = document.createElement('p');
            p.textContent = 'stay';
            realSr.appendChild(p);
            let selfErr = '';
            try { p.appendChild(realSr); } catch (e) { selfErr = e.name; }

            [
              frag instanceof window.ShadowRoot,
              host.childNodes.length,
              host.children.length,
              host.firstChild.tagName,
              host.textContent,
              frag.childNodes.length,
              selfErr,
              realSr.childNodes.length
            ].join('|')
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("true|1|1|SPAN|unwrapped|0|HierarchyRequestError|1")
    );
}

/// Per WHATWG DOM §4.4, setting `Node.prototype.textContent` on a
/// `CharacterData` node (such as `Text`) replaces its data in place and
/// queues a `characterData` `MutationObserver` record — the mechanism
/// Polymer's `microTask` scheduler and text bindings rely on.
#[test]
fn text_node_text_content_updates_data_and_fires_character_data_observer() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            const t = document.createTextNode('init');
            const events = [];
            const mo = new MutationObserver((recs) => {
              for (const r of recs) events.push(r.type + ':' + r.oldValue + '>' + r.target.data);
            });
            mo.observe(t, { characterData: true, characterDataOldValue: true });
            t.textContent = '1';
            t.textContent = '2';
            const recs = mo.takeRecords();
            for (const r of recs) events.push(r.type + ':' + r.oldValue + '>' + r.target.data);
            [t.data, t.textContent, t.childNodes.length, events.join(',')].join('|')
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("2|2|0|characterData:init>2,characterData:1>2")
    );
}

/// A standalone `new Document()` allocates its own detached `Document` node
/// (whose shadow-including root is itself, so `d.isConnected === true` per
/// WHATWG DOM §4.4), while an unbacked `Node` prototype receiver (`_nid ===
/// undefined`) still returns empty/null/false without throwing `expected i32`.
#[test]
fn new_document_tree_getters_do_not_throw_expected_i32() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let out = rt
        .evaluate(
            r#"
            const d = new Document();
            const unbacked = Object.create(Node.prototype);
            [
              d.childNodes.length,
              d.firstChild === null,
              d.lastChild === null,
              d.parentNode === null,
              d.nextSibling === null,
              d.previousSibling === null,
              d.isConnected,
              unbacked.isConnected
            ].join('|')
            "#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("0|true|true|true|true|true|true|false")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round18_shadow_composed_events_slots_dsd_unsafe_mo_newlines_and_ce_upgrade() {
    let mut rt = setup_runtime("<html><body><div id=\"root\"></div></body></html>");
    rt.evaluate(
        r#"
            (async () => {
              const root = document.getElementById('root');

              // 1. Composed & non-composed Shadow DOM events, <slot> routing, retargeting, & closed composedPath()
              const host = document.createElement('div');
              root.appendChild(host);
              const lightBtn = document.createElement('span');
              lightBtn.slot = 'act';
              host.appendChild(lightBtn);
              const closedSr = host.attachShadow({ mode: 'closed' });
              closedSr.innerHTML = '<div id="wrap"><slot name="act"></slot><button id="inBtn"></button><i id="inOther"></i></div>';
              const inBtn = closedSr.querySelector('#inBtn');
              const inOther = closedSr.querySelector('#inOther');
              const sl = closedSr.querySelector('slot');

              const evLog = [];
              window.addEventListener('ping', (e) => evLog.push('win:' + (e.target === host) + ':' + e.composedPath().includes(closedSr)));
              host.addEventListener('ping', (e) => evLog.push('host:' + e.eventPhase + ':' + (e.target === host)));
              closedSr.addEventListener('ping', (e) => evLog.push('sr:' + (e.target === inBtn) + ':' + e.composedPath().includes(closedSr)));
              inBtn.dispatchEvent(new CustomEvent('ping', { bubbles: true, composed: true }));
              inBtn.dispatchEvent(new CustomEvent('ping', { bubbles: true, composed: false }));

              const slotRoute = [];
              sl.addEventListener('slotted-ev', (e) => slotRoute.push('slot:' + (e.target === lightBtn)));
              host.addEventListener('slotted-ev', (e) => slotRoute.push('host:' + (e.target === lightBtn)));
              lightBtn.dispatchEvent(new CustomEvent('slotted-ev', { bubbles: true, composed: false }));

              // Shadow-internal relatedTarget suppression + outer relatedTarget retargeting
              let outerOver = 0;
              let outerRelEqHost = false;
              host.addEventListener('mouseover', () => { outerOver++; });
              inBtn.dispatchEvent(new MouseEvent('mouseover', { bubbles: true, composed: true, relatedTarget: inOther }));
              root.addEventListener('mouseover', (e) => { outerRelEqHost = (e.relatedTarget === host && e.target === root); });
              root.dispatchEvent(new MouseEvent('mouseover', { bubbles: true, composed: true, relatedTarget: inBtn }));

              // 2. Manual slot.assign() + slotchange microtask + assignedSlot open vs closed
              const mHost = document.createElement('div');
              root.appendChild(mHost);
              const mChild = document.createElement('b');
              mHost.appendChild(mChild);
              const mSr = mHost.attachShadow({ mode: 'open', slotAssignment: 'manual' });
              mSr.innerHTML = '<slot id="ms">fb</slot>';
              const ms = mSr.querySelector('#ms');
              let slotChanges = 0;
              ms.addEventListener('slotchange', () => { slotChanges++; });
              const beforeAssign = ms.assignedNodes().length + ':' + ms.assignedNodes({ flatten: true }).length;
              ms.assign(mChild);
              await Promise.resolve();
              const afterAssign = ms.assignedNodes().length + ':' + (mChild.assignedSlot === ms) + ':' + (lightBtn.assignedSlot === null) + ':' + slotChanges;

              // 3. setHTMLUnsafe / parseHTMLUnsafe / getHTML / clonable vs innerHTML / DOMParser <noscript>
              const dsdBox = document.createElement('div');
              dsdBox.innerHTML = '<section><template shadowrootmode="open"><i>nope</i></template></section>';
              const innerKeptTemplate = dsdBox.querySelector('template') !== null && dsdBox.firstChild.shadowRoot === null;
              dsdBox.setHTMLUnsafe('<section id="sh"><template shadowrootmode="open" shadowrootserializable shadowrootclonable><i> unsafe-ok </i></template><p>L</p></section>');
              const sh = dsdBox.querySelector('#sh');
              const unsafeUpgraded = sh.shadowRoot !== null && sh.shadowRoot.textContent.trim() === 'unsafe-ok';
              const gotHtml = sh.getHTML({ serializableShadowRoots: true });
              const shClone = sh.cloneNode(true);
              const cloneOk = shClone.shadowRoot !== null && shClone.shadowRoot.textContent.trim() === 'unsafe-ok';

              const dpDoc = new DOMParser().parseFromString('<html lang="zh"><body><noscript><em id="nsEm">NS</em></noscript><div id="dpH"><template shadowrootmode="open"><b>t</b></template></div></body></html>', 'text/html');
              const dpOk = dpDoc.querySelector('html') === dpDoc.documentElement
                && dpDoc.documentElement.getAttribute('lang') === 'zh'
                && dpDoc.getElementById('nsEm') !== null
                && dpDoc.getElementById('dpH').shadowRoot === null;
              const unsafeDoc = Document.parseHTMLUnsafe('<!DOCTYPE html><html><body><div id="uh"><template shadowrootmode="open"><b>u</b></template></div></body></html>');
              const unsafeDocOk = unsafeDoc.doctype !== null && unsafeDoc.getElementById('uh').shadowRoot !== null;

              // 4. MutationObserver newline oldValue, attributeFilter: [], attributeNamespace, TypeError, & transient observer
              const moTarget = document.createElement('div');
              const moKid = document.createElement('span');
              moTarget.appendChild(moKid);
              moTarget.setAttribute('data-ml', 'line1\nline2\t"q"');
              let moRecs = [];
              const mo = new MutationObserver((recs) => { moRecs.push(...recs); });
              mo.observe(moTarget, { attributes: true, attributeOldValue: true, childList: true, subtree: true });
              moTarget.setAttribute('data-ml', 'next');
              moTarget.setAttributeNS('urn:test', 'p:nsattr', 'v');
              moTarget.removeChild(moKid);
              moKid.setAttribute('data-transient', 'after-detach');

              let emptyFilterHits = 0;
              const moEmpty = new MutationObserver((recs) => { emptyFilterHits += recs.length; });
              moEmpty.observe(moTarget, { attributeFilter: [] });
              moTarget.setAttribute('data-ignored', '1');

              let moBadOpt = false;
              try {
                moEmpty.observe(moTarget, { attributes: false, attributeOldValue: true });
              } catch (e) {
                moBadOpt = e instanceof TypeError;
              }
              await Promise.resolve();
              const mlRec = moRecs.find((r) => r.attributeName === 'data-ml');
              const nsRec = moRecs.find((r) => r.attributeName === 'nsattr');
              const trRec = moRecs.find((r) => r.attributeName === 'data-transient');
              const moOk = !!mlRec && mlRec.oldValue === 'line1\nline2\t"q"'
                && !!nsRec && nsRec.attributeNamespace === 'urn:test'
                && !!trRec && trRec.target === moKid
                && emptyFilterHits === 0
                && moBadOpt;

              // 5. Custom Elements: Shadow DOM define/upgrade, upgrade(self), astral name, & constructor failure
              const ceHost = document.createElement('div');
              root.appendChild(ceHost);
              const ceSr = ceHost.attachShadow({ mode: 'closed' });
              ceSr.innerHTML = '<x-in-closed></x-in-closed>';
              customElements.define('x-in-closed', class extends HTMLElement {
                connectedCallback() { this.dataset.up = '1'; }
              });
              const shadowCeOk = ceSr.firstChild.dataset.up === '1';

              class SelfUp extends HTMLElement {
                constructor() { super(); this.upgradedSelf = true; }
              }
              const rawSelf = document.createElement('x-self-🚀');
              customElements.define('x-self-🚀', SelfUp);
              const beforeSelfUp = rawSelf.upgradedSelf === undefined;
              customElements.upgrade(rawSelf);
              const selfUpOk = beforeSelfUp && rawSelf.upgradedSelf === true;

              let errReported = false;
              let failConnRan = false;
              const onErr = (ev) => {
                if (ev && ev.error && ev.error.message === 'boom-ce') {
                  errReported = true;
                  ev.preventDefault();
                }
              };
              window.addEventListener('error', onErr);
              const failEl = document.createElement('x-fail-ce');
              root.appendChild(failEl);
              customElements.define('x-fail-ce', class extends HTMLElement {
                constructor() { super(); throw new Error('boom-ce'); }
                connectedCallback() { failConnRan = true; }
              });
              window.removeEventListener('error', onErr);
              const failCeOk = errReported && !failConnRan && !failEl.matches(':defined');

              globalThis.__r18 = {
                ev: evLog.join(','),
                slotRoute: slotRoute.join(','),
                rel: outerOver === 0 && outerRelEqHost,
                beforeAssign,
                afterAssign,
                innerKeptTemplate,
                unsafeUpgraded,
                gotHtmlHasDsd: gotHtml.includes('<template shadowrootmode="open"'),
                cloneOk,
                dpOk,
                unsafeDocOk,
                moOk,
                shadowCeOk,
                selfUpOk,
                failCeOk,
              };
            })()
            "#,
    )
    .unwrap();
    rt.run_event_loop().await.unwrap();
    let out = rt.evaluate("globalThis.__r18").unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "ev": "sr:true:true,host:2:true,win:true:false,sr:true:true",
            "slotRoute": "slot:true,host:true",
            "rel": true,
            "beforeAssign": "0:1",
            "afterAssign": "1:true:true:1",
            "innerKeptTemplate": true,
            "unsafeUpgraded": true,
            "gotHtmlHasDsd": true,
            "cloneOk": true,
            "dpOk": true,
            "unsafeDocOk": true,
            "moOk": true,
            "shadowCeOk": true,
            "selfUpOk": true,
            "failCeOk": true,
        })
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn round19_shadow_dom_style_scoping_cascade_and_property_isolation() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><head><style>
            *, ::before, ::after, ::backdrop, ::placeholder { box-sizing: border-box; }
            .card { color: rgb(200, 0, 0); width: 333px; }
            x-widget { color: rgb(10, 20, 30); }
            x-widget.imp { background-color: rgb(1, 2, 3) !important; }
            x-widget::part(badge) { color: rgb(0, 128, 255); }
            .slotted-item { font-weight: 700; }
        </style></head>
        <body class="theme-dark">
            <x-widget id="w1" class="active imp">
                <span id="s1" class="slotted-item">item</span>
            </x-widget>
            <x-widget id="w2"></x-widget>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(() => {
                CSS.registerProperty({
                    name: '--r19-accent',
                    syntax: '<color>',
                    inherits: false,
                    initialValue: 'rgb(12, 34, 56)',
                });
                const makeShadow = (host) => {
                    const sr = host.attachShadow({ mode: 'open' });
                    sr.innerHTML = `
                        <style>
                            :host { display: block; color: rgb(40, 50, 60); background-color: rgb(9, 8, 7) !important; }
                            :host(.active) { border-top: 4px solid rgb(0, 0, 0); }
                            :host-context(.theme-dark) .inner-box { background-color: rgb(22, 33, 44); }
                            .card { color: rgb(0, 180, 0); width: 120px; }
                            ::slotted(.slotted-item) { color: rgb(90, 80, 70); }
                        </style>
                        <div class="card inner-box"><span id="b" part="badge">B</span><span id="reg">R</span><slot></slot></div>
                    `;
                    sr.querySelector('#reg').style.color = 'var(--r19-accent)';
                    return sr;
                };
                const w1 = document.getElementById('w1');
                const w2 = document.getElementById('w2');
                const s1 = document.getElementById('s1');
                const sr1 = makeShadow(w1);
                const sr2 = makeShadow(w2);
                const card1 = sr1.querySelector('.card');
                const badge1 = sr1.querySelector('#b');
                const reg1 = sr1.querySelector('#reg');
                return {
                    // Tailwind preflight `*, ::before, ::after, ::backdrop, ::placeholder` survives on light tree:
                    outerPreflightBoxSizing: getComputedStyle(w1).boxSizing,
                    // Outer `*` and `.card` must NOT leak into shadow `.card`:
                    innerCardColor: getComputedStyle(card1).color,
                    innerCardW: Math.round(card1.getBoundingClientRect().width),
                    innerCardBoxSizing: getComputedStyle(card1).boxSizing,
                    // Outer normal `x-widget` beats shadow normal `:host` (CSS Cascade L4 §6.1):
                    hostNormalOuterWins: getComputedStyle(w1).color,
                    // Shadow `!important` `:host` beats outer `!important` `x-widget.imp` (CSS Cascade L4 §6.1 inversion):
                    hostImportantShadowWins: getComputedStyle(w1).backgroundColor,
                    // `:host(.active)` matches w1 (clientTop == 4) and not w2 (clientTop == 0):
                    w1ClientTop: w1.clientTop,
                    w2ClientTop: w2.clientTop,
                    // `:host-context(.theme-dark)` matches inside shadow:
                    hostCtxBg: getComputedStyle(card1).backgroundColor,
                    // `::slotted(.slotted-item)` styles assigned light child while keeping outer `font-weight: 700`:
                    slottedColor: getComputedStyle(s1).color,
                    slottedWeight: getComputedStyle(s1).fontWeight,
                    // Outer `x-widget::part(badge)` styles exported shadow part:
                    partColor: getComputedStyle(badge1).color,
                    // Registered non-inheriting custom property uses initialValue:
                    regInitial: getComputedStyle(reg1).color,
                    unused2: !!sr2,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "outerPreflightBoxSizing": "border-box",
            "innerCardColor": "rgb(0, 180, 0)",
            "innerCardW": 120,
            "innerCardBoxSizing": "content-box",
            "hostNormalOuterWins": "rgb(10, 20, 30)",
            "hostImportantShadowWins": "rgb(9, 8, 7)",
            "w1ClientTop": 4,
            "w2ClientTop": 0,
            "hostCtxBg": "rgb(22, 33, 44)",
            "slottedColor": "rgb(90, 80, 70)",
            "slottedWeight": "700",
            "partColor": "rgb(0, 128, 255)",
            "regInitial": "rgb(12, 34, 56)",
            "unused2": true,
        })
    );

    // Fresh runtime on the same thread must NOT inherit `--r19-accent` from `rt`!
    let mut rt2 = setup_runtime(
        "<!DOCTYPE html><html><body><div id='probe' style='color: var(--r19-accent, rgb(7, 8, 9))'>x</div></body></html>",
    );
    let out2 = rt2
        .evaluate("getComputedStyle(document.getElementById('probe')).color")
        .unwrap();
    assert_eq!(out2, serde_json::json!("rgb(7, 8, 9)"));
}

#[test]
fn iframe_event_target_and_observable_subclassing() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    let out = rt
        .evaluate(
            r#"(() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                return f.contentWindow.eval(`(() => {
                    class Store extends EventTarget {
                        #items = ['a', 'b'];
                        get all() { return this.#items; }
                        bump() { this.dispatchEvent(new Event('change')); }
                    }
                    const s = new Store();
                    let fired = 0;
                    s.addEventListener('change', () => { fired++; });
                    s.bump();
                    class SubObs extends Observable {
                        tag() { return 42; }
                    }
                    const o = new SubObs(() => {});
                    return {
                        isStore: s instanceof Store,
                        isET: s instanceof EventTarget,
                        protoOk: Object.getPrototypeOf(s) === Store.prototype,
                        len: s.all.length,
                        fired,
                        obsIsSub: o instanceof SubObs,
                        obsIsObs: o instanceof Observable,
                        obsTag: o.tag(),
                    };
                })()`);
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "isStore": true,
            "isET": true,
            "protoOk": true,
            "len": 2,
            "fired": 1,
            "obsIsSub": true,
            "obsIsObs": true,
            "obsTag": 42,
        })
    );
}

#[test]
fn iframe_custom_elements_import_node_shadow_and_lifecycle() {
    let mut rt = setup_runtime("<!DOCTYPE html><html><body></body></html>");
    let out = rt
        .evaluate(
            r#"(() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                return f.contentWindow.eval(`(() => {
                    const log = [];
                    const tpl = document.createElement('template');
                    tpl.innerHTML = '<section><x-leaf></x-leaf></section>';

                    class XLeaf extends HTMLElement {
                        constructor() {
                            super();
                            this.attachShadow({ mode: 'open' }).innerHTML = '<span class="in">ok</span>';
                            log.push('leaf:ctor');
                        }
                        connectedCallback() { log.push('leaf:conn'); }
                        disconnectedCallback() { log.push('leaf:disc'); }
                    }
                    class XHost extends HTMLElement {
                        constructor() {
                            super();
                            const frag = document.importNode(tpl.content, true);
                            this.leaf = frag.querySelector('x-leaf');
                            this.attachShadow({ mode: 'open' }).append(frag);
                            log.push('host:ctor');
                        }
                        connectedCallback() { log.push('host:conn'); }
                        disconnectedCallback() { log.push('host:disc'); }
                    }
                    customElements.define('x-leaf', XLeaf);
                    customElements.define('x-host', XHost);

                    const host = document.createElement('x-host');
                    document.body.appendChild(host);
                    const leaf = host.shadowRoot.querySelector('x-leaf');
                    const leafOk = leaf instanceof XLeaf && !!leaf.shadowRoot && !!leaf.shadowRoot.querySelector('.in');
                    const leafConn = leaf.isConnected;
                    host.shadowRoot.querySelector('section').removeChild(leaf);

                    // Direct new CustomElement() inside an iframe must construct with the iframe's registry & ownerDocument.
                    const minted = new XLeaf();
                    const directNewOk = minted instanceof XLeaf
                        && minted.tagName === 'X-LEAF'
                        && minted.ownerDocument === document
                        && minted.customElementRegistry === customElements;

                    // Inert createHTMLDocument must NOT upgrade un-upgraded elements.
                    const inert = document.implementation.createHTMLDocument('inert');
                    const inertFrag = inert.importNode(tpl.content, true);
                    inert.body.appendChild(inertFrag);
                    const inertLeaf = inert.body.querySelector('x-leaf');
                    const inertNotUpgraded = !(inertLeaf instanceof XLeaf);

                    return { leafOk, leafConn, directNewOk, inertNotUpgraded, log };
                })()`);
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "leafOk": true,
            "leafConn": true,
            "directNewOk": true,
            "inertNotUpgraded": true,
            "log": ["leaf:ctor", "host:ctor", "host:conn", "leaf:conn", "leaf:disc", "leaf:ctor"],
        })
    );
}

#[test]
fn svg_get_screen_ctm_and_get_ctm_transforms_and_viewbox() {
    let mut rt = setup_runtime(
        r#"<!DOCTYPE html><html><body style="margin:0;padding:0">
            <svg id="s" width="200" height="100" viewBox="0 0 100 50">
                <g transform="translate(10, 5) scale(2)">
                    <rect id="r" width="10" height="10" style="opacity:0"></rect>
                </g>
                <rect id="hid" width="10" height="10" style="display:none"></rect>
            </svg>
        </body></html>"#,
    );
    let out = rt
        .evaluate(
            r#"(() => {
                const svg = document.getElementById('s');
                const r = document.getElementById('r');
                const hid = document.getElementById('hid');
                const det = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
                const ctm = r.getCTM();
                const sctm = r.getScreenCTM();
                const inv = sctm.inverse();
                const pt = svg.createSVGPoint();
                pt.x = sctm.e + 40;
                pt.y = sctm.f + 20;
                const local = pt.matrixTransform(inv);
                return {
                    ctm: [ctm.a, ctm.b, ctm.c, ctm.d, ctm.e, ctm.f],
                    sctmScale: [sctm.a, sctm.d],
                    local: [Math.round(local.x * 100) / 100, Math.round(local.y * 100) / 100],
                    hidNull: hid.getScreenCTM() === null && hid.getCTM() === null,
                    detNull: det.getScreenCTM() === null && det.getCTM() === null,
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "ctm": [4, 0, 0, 4, 20, 10],
            "sctmScale": [4, 4],
            "local": [10, 5],
            "hidNull": true,
            "detNull": true,
        })
    );
}
