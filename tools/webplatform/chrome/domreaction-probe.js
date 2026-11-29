// DOM reaction/mutation/named-access 行为probe(三次搬家 Phase 0)。
// 捕获 Chrome 真值供 semantic 搬迁对照:CE reaction 时序、具名解析规则、
// mutation 记录形态。确定性构造:无墙钟、无随机、无布局依赖。
(async function () {
  var R = {};
  function conv(v) { return JSON.parse(JSON.stringify(v, function (k, x) { return x === undefined ? '#undef' : x; })); }
  function t(n, f) { try { R[n] = conv(f()); } catch (e) { R[n] = 'THROW ' + e.name + ': ' + String(e.message).slice(0, 160); } }
  async function ta(n, f) { try { R[n] = conv(await f()); } catch (e) { R[n] = 'THROW ' + e.name + ': ' + String(e.message).slice(0, 160); } }
  var SFX = '_' + Math.random().toString(36).slice(2, 7);
  function nx(base) { return base + SFX.replace(/[^a-z0-9]/g, 'x') + '_x'; }
  function tick() { return new Promise(function (r) { setTimeout(r, 0); }); }

  // ============ 具名访问 ============
  t('named.multi-id-same', function () {
    var w = document.createElement('div');
    w.innerHTML = '<div id="dupa"></div><div id="dupa"></div>';
    document.body.appendChild(w);
    var r = window.dupa;
    var out = r instanceof HTMLCollection ? 'collection:' + r.length
      : (r && r.nodeType === 1 ? 'element:' + (r === w.children[0] ? 'first' : 'second') : String(r));
    w.remove();
    return out;
  });
  t('named.multi-name-img', function () {
    var w = document.createElement('div');
    w.innerHTML = '<img name="dupn" src="x"><img name="dupn" src="x">';
    document.body.appendChild(w);
    var r = window.dupn;
    var out = r instanceof HTMLCollection ? 'collection:' + r.length
      : (r && r.nodeType === 1 ? 'element' : String(r));
    w.remove();
    return out;
  });
  t('named.tag-window-vs-doc', function () {
    // 哪些标签的 name 进 window 具名:form/iframe/embed/object/img/applet 经典集
    var tags = ['form', 'iframe', 'embed', 'object', 'img', 'a', 'div', 'input', 'select'];
    var out = {};
    tags.forEach(function (tag) {
      var el = document.createElement(tag);
      el.setAttribute('name', 'nw_' + tag);
      document.body.appendChild(el);
      out[tag] = typeof window['nw_' + tag] !== 'undefined' ? 'win' : '-';
      el.remove();
    });
    return out;
  });
  t('named.id-any-tag', function () {
    // id 具名是否任何元素都行(含 span/div)
    var d = document.createElement('div');
    d.id = 'nidtest';
    document.body.appendChild(d);
    var r = typeof window.nidtest;
    d.remove();
    return [r, typeof window.nidtest];
  });
  t('named.shadow-excluded', function () {
    var host = document.createElement('div');
    document.body.appendChild(host);
    var sr = host.attachShadow({ mode: 'open' });
    var inner = document.createElement('div');
    inner.id = 'shadowid';
    sr.appendChild(inner);
    var r = typeof window.shadowid;
    host.remove();
    return r;
  });
  t('named.move-out-document', function () {
    var d = document.createElement('div');
    d.id = 'mvprobe';
    document.body.appendChild(d);
    var before = typeof window.mvprobe;
    var det = document.createElement('div');
    det.appendChild(d);
    var after = typeof window.mvprobe;
    return [before, after];
  });
  t('named.doc-vs-win-form', function () {
    // document 具名(form/img)与 window 具名的差异面
    var f = document.createElement('form');
    f.setAttribute('name', 'nmform');
    document.body.appendChild(f);
    var r = [typeof window.nmform, document.nmform === f ? 'doc-hit' : 'doc-miss'];
    f.remove();
    return r;
  });

  // ============ custom element reactions ============
  t('ce.move-cycle', function () {
    var log = [];
    customElements.define(nx('x-mvprobe'), class extends HTMLElement {
      connectedCallback() { log.push('c'); }
      disconnectedCallback() { log.push('d'); }
    });
    var a = document.createElement('div'), b = document.createElement('div');
    document.body.appendChild(a); document.body.appendChild(b);
    var e = document.createElement(nx('x-mvprobe'));
    a.appendChild(e);
    log.length = 0;
    b.appendChild(e);
    var r = log.join(',');
    a.remove(); b.remove();
    return r;
  });
  t('ce.reentrancy-order', function () {
    var log = [];
    customElements.define(nx('x-re-h'), class extends HTMLElement {
      connectedCallback() {
        log.push('h+');
        if (!this.querySelector(nx('x-re-l'))) this.appendChild(document.createElement(nx('x-re-l')));
        log.push('h-done');
      }
    });
    customElements.define(nx('x-re-l'), class extends HTMLElement {
      connectedCallback() { log.push('l+'); }
    });
    var h = document.createElement(nx('x-re-h'));
    document.body.appendChild(h);
    var r = log.join(',');
    h.remove();
    return r;
  });
  t('ce.attrchanged-timing', function () {
    var log = [];
    customElements.define(nx('x-attr'), class extends HTMLElement {
      static observedAttributes = ['data-x'];
      attributeChangedCallback(n, o, v) { log.push('ac:' + n + ':' + o + '>' + v); }
    });
    var e = document.createElement(nx('x-attr'));
    document.body.appendChild(e);
    log.length = 0;
    e.setAttribute('data-x', '1');
    var syncLen = log.length;
    e.setAttribute('data-x', '2');
    e.removeAttribute('data-x');
    return [syncLen, log.join(',')];
  });
  t('ce.disconnect-order-subtree', function () {
    var log = [];
    customElements.define(nx('x-dc-p'), class extends HTMLElement {
      disconnectedCallback() { log.push('p-'); }
    });
    customElements.define(nx('x-dc-c'), class extends HTMLElement {
      disconnectedCallback() { log.push('c-'); }
    });
    var w = document.createElement('div');
    w.innerHTML = '<'+nx('x-dc-p')+'><'+nx('x-dc-c')+'></'+nx('x-dc-c')+'></'+nx('x-dc-p')+'>';
    document.body.appendChild(w);
    log.length = 0;
    w.remove();
    return log.join(',');
  });
  t('ce.upgrade-order-innerhtml', function () {
    var log = [];
    customElements.define(nx('x-u-p'), class extends HTMLElement {
      constructor() { super(); log.push('p-ctor'); }
      connectedCallback() { log.push('p+'); }
    });
    customElements.define(nx('x-u-c'), class extends HTMLElement {
      constructor() { super(); log.push('c-ctor'); }
      connectedCallback() { log.push('c+'); }
    });
    var w = document.createElement('div');
    document.body.appendChild(w);
    log.length = 0;
    w.innerHTML = '<'+nx('x-u-p')+'><'+nx('x-u-c')+'></'+nx('x-u-c')+'></'+nx('x-u-p')+'>';
    return log.join(',');
  });

  // ============ mutation records ============
  await ta('mo.replacechild-record', async function () {
    var p = document.createElement('div');
    document.body.appendChild(p);
    var a = document.createElement('span');
    p.appendChild(a);
    var recs = [];
    var mo = new MutationObserver(function (rs) { recs.push.apply(recs, rs); });
    mo.observe(p, { childList: true });
    p.replaceChild(document.createElement('em'), a);
    await tick();
    mo.disconnect();
    p.remove();
    return recs.map(function (r) { return [r.type, r.addedNodes.length, r.removedNodes.length]; });
  });
  await ta('mo.move-records', async function () {
    var a = document.createElement('div'), b = document.createElement('div');
    document.body.appendChild(a); document.body.appendChild(b);
    var p = document.body;
    var recs = [];
    var mo = new MutationObserver(function (rs) { recs.push.apply(recs, rs); });
    mo.observe(p, { childList: true, subtree: true });
    var e = document.createElement('span');
    a.appendChild(e);
    await tick();
    recs.length = 0;
    b.appendChild(e);
    await tick();
    mo.disconnect();
    var r = recs.map(function (x) { return [x.type, x.addedNodes.length, x.removedNodes.length]; });
    a.remove(); b.remove();
    return r;
  });
  await ta('mo.fragment-insert-records', async function () {
    var p = document.createElement('div');
    document.body.appendChild(p);
    var recs = [];
    var mo = new MutationObserver(function (rs) { recs.push.apply(recs, rs); });
    mo.observe(p, { childList: true });
    var f = document.createDocumentFragment();
    f.appendChild(document.createElement('b'));
    f.appendChild(document.createElement('u'));
    p.appendChild(f);
    await tick();
    mo.disconnect();
    p.remove();
    return recs.map(function (x) { return [x.type, x.addedNodes.length, x.removedNodes.length]; });
  });
  await ta('mo.attr-oldvalue', async function () {
    var d = document.createElement('div');
    document.body.appendChild(d);
    d.setAttribute('data-v', 'one');
    var recs = [];
    var mo = new MutationObserver(function (rs) { recs.push.apply(recs, rs); });
    mo.observe(d, { attributes: true, attributeOldValue: true });
    d.setAttribute('data-v', 'two');
    d.removeAttribute('data-v');
    await tick();
    mo.disconnect();
    d.remove();
    return recs.map(function (x) { return [x.type, x.attributeName, x.oldValue]; });
  });
  await ta('mo.innerhtml-records', async function () {
    var p = document.createElement('div');
    document.body.appendChild(p);
    p.innerHTML = '<span>a</span><span>b</span>';
    var recs = [];
    var mo = new MutationObserver(function (rs) { recs.push.apply(recs, rs); });
    mo.observe(p, { childList: true });
    p.innerHTML = '<em>c</em>';
    await tick();
    mo.disconnect();
    p.remove();
    return recs.map(function (x) { return [x.type, x.addedNodes.length, x.removedNodes.length]; });
  });

  return JSON.stringify(R);
})()
