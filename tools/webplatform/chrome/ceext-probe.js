(async function () {
  var R = {};
  function conv(v) { return JSON.parse(JSON.stringify(v, function (k, x) { return x === undefined ? '#undef' : x; })); }
  function t(n, f) { try { R[n] = conv(f()); } catch (e) { R[n] = 'THROW ' + e.name + ': ' + String(e.message).slice(0, 160); } }
  var SFX = '_' + Math.random().toString(36).slice(2, 7);
  function nx(base) { return base + SFX.replace(/[^a-z0-9]/g, 'x') + '_x'; }

  t('ce.clone-upgrade-state', function () {
    // cloneNode 的升级态:已升级元素克隆后是升级还是重走 ctor
    var log = [];
    customElements.define(nx('x-cl'), class extends HTMLElement {
      constructor() { super(); log.push('ctor'); }
      connectedCallback() { log.push('conn'); }
    });
    var el = document.createElement(nx('x-cl'));
    document.body.appendChild(el);
    log.length = 0;
    var c = el.cloneNode(true);
    var state1 = log.join(',');
    document.body.appendChild(c);
    return state1 + '|' + log.join(',');
  });
  t('ce.adopt-document', function () {
    // 跨文档 adopt:另一个 document 创建的元素迁入本档
    var log = [];
    customElements.define(nx('x-ad'), class extends HTMLElement {
      constructor() { super(); log.push('ctor'); }
      connectedCallback() { log.push('conn'); }
      disconnectedCallback() { log.push('dis'); }
    });
    var d2 = document.implementation.createHTMLDocument('x');
    var el = d2.createElement(nx('x-ad'));
    d2.body.appendChild(el);
    var state1 = log.join(',');
    document.body.appendChild(el);
    return state1 + '|' + log.join(',');
  });
  t('ce.shadow-connect', function () {
    // shadow 树内 CE 的 connect/disconnect:host 进出文档时
    var log = [];
    customElements.define(nx('x-sh'), class extends HTMLElement {
      connectedCallback() { log.push('conn'); }
      disconnectedCallback() { log.push('dis'); }
    });
    var host = document.createElement('div');
    var sh = host.attachShadow({ mode: 'open' });
    sh.innerHTML = '<' + nx('x-sh') + '></' + nx('x-sh') + '>';
    document.body.appendChild(host);
    var state1 = log.join(',');
    host.remove();
    return state1 + '|' + log.join(',');
  });
  t('ce.attrchanged-not-observed', function () {
    // 未观察属性不 fire
    var log = [];
    customElements.define(nx('x-no'), class extends HTMLElement {
      static get observedAttributes() { return ['data-y']; }
      attributeChangedCallback(n) { log.push('ac:' + n); }
    });
    var el = document.createElement(nx('x-no'));
    document.body.appendChild(el);
    el.setAttribute('data-z', '1');
    el.setAttribute('data-y', '1');
    return log.join(',');
  });
  return JSON.stringify(R);
})()
