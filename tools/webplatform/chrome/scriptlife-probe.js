// script/stylesheet lifecycle probe — Phase 3 truth capture.
// Isolation law: every scenario records into a LOCAL array captured by its
// listeners/closures — never a shared global — so late-settling events from
// one scenario can never contaminate the next. Script bodies under test
// write to per-scenario uniquely-named globals.
(async function () {
  const out = {};
  const tick = () => new Promise(r => setTimeout(r, 0));
  const ticks = async (n) => { for (let i = 0; i < n; i++) await tick(); };

  out['innerhtml-noexec'] = await (async () => {
    window.__slA = [];
    const d = document.createElement('div');
    d.innerHTML = '<script>window.__slA.push("i")<' + '/script>';
    document.body.appendChild(d);
    await ticks(3);
    return window.__slA.length;
  })();

  out['detached-then-insert'] = await (async () => {
    window.__slB = [];
    const s = document.createElement('script');
    s.textContent = 'window.__slB.push("d")';
    const before = window.__slB.length;
    document.body.appendChild(s);
    const afterInsert = window.__slB.length;
    await ticks(2);
    return [before, afterInsert, window.__slB.length];
  })();

  out['inline-order-sync'] = await (async () => {
    window.__slC = [];
    const mk = (t) => { const s = document.createElement('script'); s.textContent = 'window.__slC.push("' + t + '")'; return s; };
    document.body.appendChild(mk('a'));
    document.body.appendChild(mk('b'));
    return window.__slC.join(',') + '|len' + window.__slC.length;
  })();

  out['move-no-rerun'] = await (async () => {
    window.__slD = [];
    const s = document.createElement('script');
    s.textContent = 'window.__slD.push("m")';
    document.body.appendChild(s);
    const d = document.createElement('div');
    document.body.appendChild(d);
    d.appendChild(s);
    await ticks(2);
    return window.__slD.length;
  })();

  out['clone-no-run'] = await (async () => {
    window.__slE = [];
    const s = document.createElement('script');
    s.textContent = 'window.__slE.push("c")';
    document.body.appendChild(s);
    const cl = s.cloneNode(true);
    document.body.appendChild(cl);
    await ticks(2);
    return window.__slE.length;
  })();

  out['empty-then-src'] = await (async () => {
    window.__slF = [];
    const s = document.createElement('script');
    document.body.appendChild(s);
    s.src = 'data:text/javascript,window.__slF.push("e")';
    await ticks(15);
    return window.__slF.length;
  })();

  out['order-data-urls'] = await (async () => {
    window.__slG = [];
    const mk = (t, asyncVal) => {
      const s = document.createElement('script');
      if (asyncVal !== null) s.async = asyncVal;
      s.src = 'data:text/javascript,window.__slG.push("' + t + '")';
      return s;
    };
    document.body.appendChild(mk('a1', false));
    document.body.appendChild(mk('a2', false));
    document.body.appendChild(mk('d1', null));
    document.body.appendChild(mk('d2', null));
    await ticks(15);
    return window.__slG.join(',');
  })();

  out['async-idl-default'] = await (async () => {
    const s = document.createElement('script');
    const fresh = s.async;
    s.async = false;
    const afterFalse = s.async;
    return [fresh, afterFalse];
  })();

  out['type-plain-noexec'] = await (async () => {
    window.__slH = [];
    const s = document.createElement('script');
    s.type = 'text/plain';
    s.textContent = 'window.__slH.push("p")';
    document.body.appendChild(s);
    await ticks(2);
    return window.__slH.length;
  })();

  out['currentscript-dynamic'] = await (async () => {
    window.__slI = [];
    const s = document.createElement('script');
    s.textContent = 'window.__slI.push(document.currentScript === null ? "null" : document.currentScript.tagName)';
    document.body.appendChild(s);
    await ticks(1);
    return window.__slI[0] || '#none';
  })();

  out['script-load-event'] = await (async () => {
    const log = [];
    const s = document.createElement('script');
    s.src = 'data:text/javascript,window.__slJ=1';
    s.addEventListener('load', () => log.push('load'));
    s.addEventListener('error', () => log.push('error'));
    document.body.appendChild(s);
    const execSeen = [];
    for (let i = 0; i < 15 && !window.__slJ; i++) { execSeen.push(0); await tick(); }
    const order = (window.__slJ ? 'exec,' : '') + log.join(',');
    await ticks(5);
    return (window.__slJ ? 'exec' : 'noexec') + '|' + log.join(',');
  })();

  // failing fetches need a long settle window: the engine's retry/backoff
  // and the single-threaded probe server both add latency. 40 ticks.
  out['script-error-event'] = await (async () => {
    const log = [];
    const s = document.createElement('script');
    s.src = 'no-such-file-' + Math.random() + '.js';
    s.addEventListener('load', () => log.push('load'));
    s.addEventListener('error', () => log.push('error'));
    document.body.appendChild(s);
    for (let i = 0; i < 40 && !log.length; i++) await tick();
    return log.join(',');
  })();

  out['style-load-event'] = await (async () => {
    const log = [];
    const st = document.createElement('style');
    st.textContent = 'body{}';
    st.addEventListener('load', () => log.push('load'));
    st.addEventListener('error', () => log.push('error'));
    document.body.appendChild(st);
    await ticks(6);
    return log.join(',') || '#none';
  })();

  out['link-data-load'] = await (async () => {
    const log = [];
    const l = document.createElement('link');
    l.rel = 'stylesheet';
    l.href = 'data:text/css,body{}';
    l.addEventListener('load', () => log.push('load'));
    l.addEventListener('error', () => log.push('error'));
    document.head.appendChild(l);
    await ticks(10);
    return log.join(',') || '#none';
  })();

  out['link-404-error'] = await (async () => {
    const log = [];
    const l = document.createElement('link');
    l.rel = 'stylesheet';
    l.href = 'no-such-' + Math.random() + '.css';
    l.addEventListener('load', () => log.push('load'));
    l.addEventListener('error', () => log.push('error'));
    document.head.appendChild(l);
    for (let i = 0; i < 40 && !log.length; i++) await tick();
    return log.join(',') || '#none';
  })();

  out['link-load-timing'] = await (async () => {
    const log = [];
    const l = document.createElement('link');
    l.rel = 'stylesheet';
    l.href = 'data:text/css,body{}';
    l.addEventListener('load', () => log.push('load'));
    document.head.appendChild(l);
    Promise.resolve().then(() => log.push('micro'));
    setTimeout(() => log.push('task0'), 0);
    await ticks(6);
    return log.join(',');
  })();

  out['link-reinsert-refire'] = await (async () => {
    const log = [];
    const l = document.createElement('link');
    l.rel = 'stylesheet';
    l.href = 'data:text/css,body{}';
    l.addEventListener('load', () => log.push('load'));
    document.head.appendChild(l);
    await ticks(8);
    const afterFirst = log.length;
    l.remove();
    document.head.appendChild(l);
    await ticks(8);
    return [afterFirst, log.length];
  })();

  out['fragment-script-exec'] = await (async () => {
    window.__slK = [];
    const f = document.createDocumentFragment();
    const s = document.createElement('script');
    s.textContent = 'window.__slK.push("f")';
    f.appendChild(s);
    const beforeFrag = window.__slK.length;
    document.body.appendChild(f);
    const afterFrag = window.__slK.length;
    return [beforeFrag, afterFrag];
  })();

  // In-order execution queue (the async=false lazy-loader idiom): the http
  // script inserted FIRST settles later than the data: script inserted
  // second — a loopback round trip is genuinely slower than a data: decode —
  // yet insertion order must win. pj.js is served by probe_run.py and pushes
  // 'http' into window.__ord. Each scenario resets __ord and waits for BOTH
  // members to settle before yielding, so no straggler can cross into the
  // next scenario's window (the probe's isolation law holds by draining).
  out['inorder-http-vs-data'] = await (async () => {
    window.__ord = [];
    const s1 = document.createElement('script');
    s1.async = false;
    s1.src = 'pj.js';
    document.body.appendChild(s1);
    const s2 = document.createElement('script');
    s2.async = false;
    s2.src = 'data:text/javascript,window.__ord.push("data")';
    document.body.appendChild(s2);
    for (let i = 0; i < 40 && window.__ord.length < 2; i++) await tick();
    return window.__ord.join(',');
  })();

  out['inorder-control-data-first'] = await (async () => {
    window.__ord = [];
    const s1 = document.createElement('script');
    s1.async = false;
    s1.src = 'data:text/javascript,window.__ord.push("data")';
    document.body.appendChild(s1);
    const s2 = document.createElement('script');
    s2.async = false;
    s2.src = 'pj.js';
    document.body.appendChild(s2);
    for (let i = 0; i < 40 && window.__ord.length < 2; i++) await tick();
    return window.__ord.join(',');
  })();

  // Control: async never set means force-async survives, so the scripts are
  // NOT queue members — the fast data: script executes first.
  out['inorder-default-async-unordered'] = await (async () => {
    window.__ord = [];
    const s1 = document.createElement('script');
    s1.src = 'pj.js';
    document.body.appendChild(s1);
    const s2 = document.createElement('script');
    s2.src = 'data:text/javascript,window.__ord.push("data")';
    document.body.appendChild(s2);
    for (let i = 0; i < 40 && window.__ord.length < 2; i++) await tick();
    return window.__ord.join(',');
  })();

  // Importmap already-started slot suspense, decisive form: registration
  // snapshots the text at insertion, so insert with key zz1, rewrite the
  // text to key zz2, then MOVE the element. If the move re-prepares the
  // importmap, zz2 registers and resolves; if the already-started slot was
  // consumed at first insertion, zz2 never registers. zz1 resolves either
  // way — the pair [zz1, zz2] is [1,1] for re-registration, [1,0] for
  // slot-consumed.
  out['importmap-move-reregister'] = await (async () => {
    const s = document.createElement('script');
    s.type = 'importmap';
    s.textContent = JSON.stringify({ imports: { zz1: 'data:text/javascript,export default 1' } });
    document.body.appendChild(s);
    await ticks(4);
    s.textContent = JSON.stringify({ imports: { zz2: 'data:text/javascript,export default 1' } });
    const d = document.createElement('div');
    document.body.appendChild(d);
    d.appendChild(s);
    await ticks(6);
    const probe = async (key) => { try { await import(key); return 1; } catch (e) { return 0; } };
    return [await probe('zz1'), await probe('zz2')];
  })();

  // Edge of the same question: an EMPTY importmap inserted, then filled and
  // moved — does the empty first preparation consume the slot? Resolves zz3
  // means empty consumed nothing (the move re-prepares), fails means the
  // empty insertion already claimed it.
  out['importmap-empty-then-fill-move'] = await (async () => {
    const s = document.createElement('script');
    s.type = 'importmap';
    document.body.appendChild(s);
    await ticks(3);
    s.textContent = JSON.stringify({ imports: { zz3: 'data:text/javascript,export default 1' } });
    const d = document.createElement('div');
    document.body.appendChild(d);
    d.appendChild(s);
    await ticks(6);
    try { await import('zz3'); return 1; } catch (e) { return 0; }
  })();

  // document.currentScript edge semantics. cs1: inside a script's own load
  // event the script has finished executing, so currentScript is null.
  out['cs-null-in-load-event'] = await (async () => {
    const log = [];
    const s = document.createElement('script');
    s.src = 'data:text/javascript,void 0';
    s.addEventListener('load', () => log.push(document.currentScript === null ? 'null' : 'script'));
    document.body.appendChild(s);
    for (let i = 0; i < 30 && !log.length; i++) await tick();
    return log.join(',');
  })();

  // cs2: nesting restore — inline script A synchronously appends inline
  // script B mid-execution; inside B the answer is B, and back in A the
  // answer is A again (the spec's restore-to-previous step). Bodies are
  // composed with JSON.stringify so the nesting quotes can never corrupt
  // the generated source.
  out['cs-inline-nesting-restore'] = await (async () => {
    window.__csN = [];
    window.__csProbe = (tag) => {
      const cs = document.currentScript;
      window.__csN.push(tag + ':' + (cs && cs.dataset ? (cs.dataset.x || 'nox') : 'null'));
    };
    const bBody = 'window.__csProbe("b1")';
    const a = document.createElement('script');
    a.dataset.x = 'A';
    a.textContent = 'window.__csProbe("a1");' +
      'var b=document.createElement("script");b.dataset.x="B";' +
      'b.textContent=' + JSON.stringify(bBody) + ';' +
      'document.body.appendChild(b);' +
      'window.__csProbe("a2")';
    document.body.appendChild(a);
    await ticks(3);
    return window.__csN.join(',');
  })();

  // cs3: module scripts never expose themselves — spec keeps currentScript
  // null for modules.
  out['cs-module-null'] = await (async () => {
    window.__csM = 'unset';
    const s = document.createElement('script');
    s.type = 'module';
    s.textContent = 'window.__csM = document.currentScript === null ? "null" : "script";';
    document.body.appendChild(s);
    for (let i = 0; i < 40 && window.__csM === 'unset'; i++) await tick();
    return window.__csM;
  })();

  // cs4: an in-order (async=false) src script executing out of the queue
  // drain still counts as "executing" — currentScript is itself.
  out['cs-inorder-drained'] = await (async () => {
    window.__csI = 'unset';
    const s1 = document.createElement('script');
    s1.async = false;
    s1.src = 'pj.js';
    document.body.appendChild(s1);
    const s2 = document.createElement('script');
    s2.async = false;
    s2.dataset.x = 'second';
    s2.src = 'data:text/javascript,window.__csI = document.currentScript && document.currentScript.dataset ? document.currentScript.dataset.x : "null"';
    document.body.appendChild(s2);
    for (let i = 0; i < 40 && window.__csI === 'unset'; i++) await tick();
    return window.__csI;
  })();

  return JSON.stringify(out);
})()
