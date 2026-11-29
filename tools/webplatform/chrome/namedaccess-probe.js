// named access 解析规则细密度probe(Phase 1 实现规格书)。
// 覆盖:多匹配 collection 语义(liveness/tree order)、in 运算符、
// document 具名集差异、iframe 解封、attr 动态性、shadow 边界。
(async function () {
  var R = {};
  function conv(v) { return JSON.parse(JSON.stringify(v, function (k, x) { return x === undefined ? '#undef' : x; })); }
  function t(n, f) { try { R[n] = conv(f()); } catch (e) { R[n] = 'THROW ' + e.name + ': ' + String(e.message).slice(0, 160); } }

  t('multi.collection-type', function () {
    var w = document.createElement('div');
    w.innerHTML = '<div id="mc"></div><div id="mc"></div>';
    document.body.appendChild(w);
    var r = window.mc;
    var out = {
      ctor: r && r.constructor ? r.constructor.name : String(r),
      len: r && r.length,
      isHTMLColl: r instanceof HTMLCollection,
      item0tag: r && r[0] ? r[0].tagName : null
    };
    w.remove();
    return out;
  });
  t('multi.collection-treeorder', function () {
    // 乱序插入:collection 是否按 tree order 而非插入序
    var w = document.createElement('div');
    document.body.appendChild(w);
    var a = document.createElement('div'); a.id = 'mo'; a.textContent = 'A';
    var b = document.createElement('div'); b.id = 'mo'; b.textContent = 'B';
    w.appendChild(b); // B 先入树
    w.insertBefore(a, b); // A 后插到前面——tree order 是 A,B
    var r = window.mo;
    var out = r && r.length === 2 ? (r[0].textContent + r[1].textContent) : 'len:' + (r && r.length);
    w.remove();
    return out;
  });
  t('multi.collection-live', function () {
    // liveness:拿引用后改树,length 变吗
    var w = document.createElement('div');
    w.innerHTML = '<div id="ml"></div><div id="ml"></div>';
    document.body.appendChild(w);
    var r = window.ml;
    if (!(r instanceof HTMLCollection)) { w.remove(); return 'not-collection'; }
    var before = r.length;
    var c = document.createElement('div'); c.id = 'ml';
    w.appendChild(c);
    var afterAdd = r.length;
    c.remove();
    var afterRemove = r.length;
    w.remove();
    return [before, afterAdd, afterRemove];
  });
  t('in-operator', function () {
    var d = document.createElement('div');
    d.id = 'inprobe';
    document.body.appendChild(d);
    var present = 'inprobe' in window;
    d.remove();
    var gone = 'inprobe' in window;
    return [present, gone];
  });
  t('iframe-unbox', function () {
    var f = document.createElement('iframe');
    f.id = 'ifprobe';
    document.body.appendChild(f);
    var r = window.ifprobe;
    var out = r === f ? 'element' : (r === f.contentWindow ? 'windowproxy' : typeof r);
    f.remove();
    return out;
  });
  t('iframe-multi-collection', function () {
    // 多匹配含 iframe:collection 里是元素还是 windowproxy
    var w = document.createElement('div');
    w.innerHTML = '<iframe id="im"></iframe><iframe id="im"></iframe>';
    document.body.appendChild(w);
    var r = window.im;
    var out = r instanceof HTMLCollection
      ? (r[0] === w.children[0] ? 'elements' : 'proxies')
      : 'not-collection';
    w.remove();
    return out;
  });
  t('attr-dynamic-add', function () {
    // connected 元素后写 id——何时可解析
    var d = document.createElement('div');
    document.body.appendChild(d);
    var before = typeof window.attrdyn;
    d.id = 'attrdyn';
    var after = typeof window.attrdyn;
    d.remove();
    return [before, after];
  });
  t('attr-dynamic-remove', function () {
    var d = document.createElement('div');
    d.id = 'attrrm';
    document.body.appendChild(d);
    var before = typeof window.attrrm;
    d.removeAttribute('id');
    var after = typeof window.attrrm;
    d.remove();
    return [before, after];
  });
  t('doc-named-tags', function () {
    // document 具名的标签集(spec: applet/area/embed/form/iframe/img/object 的 name + 某些 id)
    var tags = ['applet', 'area', 'embed', 'form', 'iframe', 'img', 'object', 'div', 'input'];
    var out = {};
    tags.forEach(function (tag) {
      var el = document.createElement(tag);
      el.setAttribute('name', 'dn_' + tag);
      document.body.appendChild(el);
      out[tag] = document['dn_' + tag] === el ? 'doc' : '-';
      el.remove();
    });
    return out;
  });
  t('doc-id-only', function () {
    // document 具名的 id 规则:div id 不进 document 具名,img id 进吗
    var d = document.createElement('div'); d.id = 'didx';
    document.body.appendChild(d);
    var divR = document.didx === d ? 'hit' : 'miss';
    d.remove();
    var im = document.createElement('img'); im.id = 'imgx';
    document.body.appendChild(im);
    var imgR = document.imgx === im ? 'hit' : 'miss';
    im.remove();
    return { div: divR, img: imgR };
  });
  t('shadow-doc-named', function () {
    var host = document.createElement('div');
    document.body.appendChild(host);
    var sr = host.attachShadow({ mode: 'open' });
    var f = document.createElement('form');
    f.setAttribute('name', 'sdform');
    sr.appendChild(f);
    var r = document.sdform === f ? 'doc-hit' : typeof document.sdform;
    host.remove();
    return r;
  });
  t('detached-tree-no-register', function () {
    // 分离树中的元素不注册(未入文档)
    var w = document.createElement('div');
    var d = document.createElement('div'); d.id = 'detid';
    w.appendChild(d);
    var r = typeof window.detid;
    return r;
  });
  return JSON.stringify(R);
})()
