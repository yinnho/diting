(async function () {
  var R = {};
  function conv(v) { return JSON.parse(JSON.stringify(v, function (k, x) { return x === undefined ? '#undef' : x; })); }
  function tick() { return new Promise(function (r) { setTimeout(r, 0); }); }

  // helper: run fn with an observer on host, collect childList record shapes
  async function moRun(host, fn) {
    var recs = [];
    var mo = new MutationObserver(function (rs) {
      for (var r of rs) recs.push({
        type: r.type,
        added: r.addedNodes.length,
        removed: r.removedNodes.length,
        addedFirst: r.addedNodes[0] ? (r.addedNodes[0].nodeName) : null,
        removedNames: Array.from(r.removedNodes).map(function (n) { return n.nodeName; }),
      });
    });
    mo.observe(host, { childList: true, subtree: false });
    fn();
    await tick();
    mo.disconnect();
    return recs;
  }

  // 1. multi-child replacement with text
  var h1 = document.createElement('div');
  h1.innerHTML = '<span>a</span>text<b>b</b>';
  document.body.appendChild(h1);
  R['replace-multi-with-text'] = conv(await moRun(h1, function () { h1.textContent = 'new'; }));

  // 2. removal-only (empty string)
  var h2 = document.createElement('div');
  h2.innerHTML = '<span>a</span><b>b</b>';
  document.body.appendChild(h2);
  R['replace-with-empty'] = conv(await moRun(h2, function () { h2.textContent = ''; }));

  // 3. textContent on empty element (nothing to remove)
  var h3 = document.createElement('div');
  document.body.appendChild(h3);
  R['write-into-empty'] = conv(await moRun(h3, function () { h3.textContent = 'x'; }));

  // 4. setting identical text — still replaces?
  var h4 = document.createElement('div');
  h4.textContent = 'same';
  document.body.appendChild(h4);
  R['identical-rewrite'] = conv(await moRun(h4, function () { h4.textContent = 'same'; }));

  // 5. CE disconnect timing during textContent replacement
  var order = [];
  customElements.define('x-tc', class extends HTMLElement {
    disconnectedCallback() { order.push('disc:' + (this.textContent || '')); }
  });
  var h5 = document.createElement('div');
  h5.innerHTML = '<x-tc>ce1</x-tc><span>s</span>';
  document.body.appendChild(h5);
  await tick();
  order.push('before');
  h5.textContent = 'replaced';
  order.push('after-set');
  await tick();
  R['ce-disconnect-timing'] = conv(order);

  // 6. does the removed subtree CE still fire disconnect when textContent wipes it? (same as 5 but nested deeper)
  var order6 = [];
  customElements.define('x-tc2', class extends HTMLElement {
    disconnectedCallback() { order6.push('disc'); }
  });
  var h6 = document.createElement('div');
  h6.innerHTML = '<div><div><x-tc2></x-tc2></div></div>';
  document.body.appendChild(h6);
  await tick();
  h6.textContent = 'wipe';
  order6.push('after');
  await tick();
  R['ce-disconnect-deep'] = conv(order6);

  return JSON.stringify(R);
})()
