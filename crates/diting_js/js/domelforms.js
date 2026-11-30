(function () { // @@SCOPE
"use strict";
// god-file split (Phase 7 E4): Element input/form/select/table implementation
// bodies. These are strict because class-method bodies are strict; domcore keeps
// one ordered shell per original Element member and forwards `this` exactly.
// This file patches no prototype and reads DOM/platform names only at call time.

function __ditingElGetValue() {
    const tag = this.localName;
    if (tag === 'select') {
      // Selected option wins; otherwise first option (HTML default).
      const opts = this.querySelectorAll('option');
      for (let i = 0; i < opts.length; i++) {
        if (opts[i].selected) {
          return opts[i].getAttribute('value') !== null ? opts[i].getAttribute('value') : opts[i].textContent;
        }
      }
      if (opts.length) return opts[0].getAttribute('value') !== null ? opts[0].getAttribute('value') : opts[0].textContent;
      return '';
    }
    // File inputs never read the dirty-value store: their DOM value is the
    // fakepath string Chrome synthesizes from the selected list.
    if (tag === 'input' && (this.getAttribute('type') || '').toLowerCase() === 'file') {
      const fs = _fileInputs[this._nid];
      return fs && fs.length ? 'C:\\fakepath\\' + fs[0].name : '';
    }
    if (_formValues[this._nid] !== undefined) return _formValues[this._nid];
    if (tag === 'textarea') return this.textContent;
    if (tag === 'option') {
      const attr = this.getAttribute('value');
      return attr !== null ? attr : this.textContent;
    }
    if (tag === 'input') {
      const itype = (this.getAttribute('type') || '').toLowerCase();
      if (itype === 'checkbox' || itype === 'radio') {
        // A checkbox/radio with no value attribute defaults to "on" in a real
        // browser, not the empty string.
        const attr = this.getAttribute('value');
        return attr !== null ? attr : 'on';
      }
      if (_NS_DATE_VALUE_TYPES.indexOf(itype) >= 0) {
        // The attribute default runs the same value sanitization: markup
        // like <input type=date value="not-a-date"> reads '' in Chrome.
        return _ns_sanitizeDateValue(itype, this.getAttribute("value") || "");
      }
    }
    return this.getAttribute("value") || "";
  }

function __ditingElSetValue(v) {
    const tag = this.localName;
    // Spec: a file input's value may only be cleared — setting a non-empty
    // string throws InvalidStateError in Chrome. The fakepath string is a
    // read-side synthesis, never stored.
    if (tag === 'input' && (this.getAttribute('type') || '').toLowerCase() === 'file') {
      if (String(v) === '') delete _fileInputs[this._nid];
      else throw new DOMException("Failed to set the 'value' property on 'HTMLInputElement': This input element accepts a filename, which may only be programmatically set to the empty string.", "InvalidStateError");
      return;
    }
    if (tag === 'option') {
      this.setAttribute('value', String(v));
      return;
    }
    if (tag === 'select') {
      // Set selected on matching option, clear on others. Puppeteer's
      // page.select(selector, value) round-trips through this setter and
      // dispatches its own input/change events in-page afterwards, like a
      // real browser: a programmatic value assignment never fires change
      // itself. Dispatching here fed pages that assign inside a change
      // handler back into that handler in an infinite loop.
      const wanted = String(v);
      const opts = this.querySelectorAll('option');
      for (let i = 0; i < opts.length; i++) {
        const attrV = opts[i].getAttribute('value');
        const optVal = attrV !== null ? attrV : opts[i].textContent;
        opts[i].selected = optVal === wanted;
      }
      // Each opts[i].selected write mirrors through the property setter;
      // this final walk pins the select's own state once (and covers an
      // empty option list, where no per-option write happens at all).
      _mirrorSelectLabel(this);
      return;
    }
    if (tag === 'input' && _NS_DATE_VALUE_TYPES.indexOf((this.getAttribute('type') || '').toLowerCase()) >= 0) {
      // Value sanitization: only a complete valid string is stored, everything
      // else stores '' (Chrome parity — and unlike Chrome's segmented editor,
      // the rejected partial keeps composing in the draft so typing works).
      const ty = (this.getAttribute('type') || '').toLowerCase();
      const clean = _ns_sanitizeDateValue(ty, String(v));
      if (clean === '') _ns_dateDraft.set(this, String(v)); else _ns_dateDraft.delete(this);
      _formValues[this._nid] = clean;
      // The control paints the sanitized text; the dirty store above means
      // the attribute default stops applying, same as Chrome's value flag.
      _domRaw("set_live_value", String(this._nid), clean);
      // Caret follows the RAW (draft) length so the typing funnels keep
      // appending at the composition end — this branch returns before the
      // generic text-entry reset below.
      const rawLen = String(v).length;
      _ns_selectionStart.set(this, rawLen);
      _ns_selectionEnd.set(this, rawLen);
      _ns_mirrorSelection(this);
      return;
    }
    const shown = v === null ? '' : String(v);
    _formValues[this._nid] = shown;
    // Dirty value stays off the value attribute. null stores ''.
    _domRaw("set_live_value", String(this._nid), shown);
    // Chrome: assigning value moves the selection to the end (any prior
    // range is dropped). insertText/Backspace write through here first and
    // then setSelectionRange their own caret, so the reset ordering works
    // out naturally.
    if (_ns_isTextEntry(this)) {
      const len = shown.length;
      _ns_selectionStart.set(this, len);
      _ns_selectionEnd.set(this, len);
      _ns_mirrorSelection(this);
    }
    // NOTE: no textarea textContent write here. Chrome's el.value=x never
    // touches the child text (defaultValue = child text; the dirty value
    // stays out of outerHTML/cloneNode), and paint now reads live_value.
    // Writing textContent also poisoned form.reset(): the "default" it
    // restored had become the dirty value itself.
  }

function __ditingElGetFiles() {
    if (this.localName !== 'input' || this._inputType() !== 'file') return null;
    return _makeFileList(_fileInputs[this._nid] || []);
  }

function __ditingElSetFiles(v) {
    const fileType = this.localName === 'input' && this._inputType() === 'file';
    // Text inputs throw unless null; file inputs keep the polyfill tolerance.
    if (!fileType) {
      if (v != null) throw new TypeError("Failed to set the 'files' property on 'HTMLInputElement': Failed to convert value to 'FileList'.");
      return;
    }
    if (v == null) { delete _fileInputs[this._nid]; return; }
    if (typeof File === 'function' && v instanceof File) { _fileInputs[this._nid] = [v]; return; }
    if (typeof v !== 'object' || typeof v.length !== 'number') return;
    const out = [];
    for (let i = 0; i < v.length; i++) {
      if (typeof File === 'function' && v[i] instanceof File) out.push(v[i]);
    }
    _fileInputs[this._nid] = out;
  }

function __ditingElGetValueAsNumber() {
    const t = this._inputType();
    if (!_INPUT_NUM_TYPES[t]) return NaN;
    if (t === 'range') {
      let minN = _inputParseNumber('range', this.getAttribute('min')); if (isNaN(minN)) minN = 0;
      let maxN = _inputParseNumber('range', this.getAttribute('max')); if (isNaN(maxN)) maxN = 100;
      if (maxN < minN) maxN = minN;
      const v = _inputParseNumber('range', this.value);
      let n = isNaN(v) ? (minN + (maxN - minN) / 2) : v;
      if (n < minN) n = minN; if (n > maxN) n = maxN;
      return n;
    }
    return _inputParseNumber(t, this.value);
  }

function __ditingElSetValueAsNumber(n) {
    const t = this._inputType();
    if (!_INPUT_NUM_TYPES[t]) throw new DOMException("Failed to set the 'valueAsNumber' property on 'HTMLInputElement': This input element does not support Number values.", 'InvalidStateError');
    n = Number(n);
    if (isNaN(n)) { this.value = ''; return; }
    if (!isFinite(n)) throw new TypeError("Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite.");
    this.value = _inputFormatNumber(t, n);
  }

function __ditingElGetValueAsDate() {
    const t = this._inputType();
    if (!_INPUT_DATE_TYPES[t]) return null;
    const n = _inputParseNumber(t, this.value);
    if (isNaN(n)) return null;
    if (t === 'month') { const y = 1970 + Math.floor(n / 12); const mo = ((n % 12) + 12) % 12; return new Date(Date.UTC(y, mo, 1)); }
    return new Date(n);
  }

function __ditingElSetValueAsDate(d) {
    if (d !== null && d !== undefined && !(d instanceof Date)) throw new TypeError("Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'.");
    const t = this._inputType();
    if (!_INPUT_DATE_TYPES[t]) throw new DOMException("Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.", 'InvalidStateError');
    if (d == null) { this.value = ''; return; }
    const ms = d.getTime();
    if (isNaN(ms)) { this.value = ''; return; }
    if (t === 'month') { this.value = _inputFormatNumber('month', (d.getUTCFullYear() - 1970) * 12 + d.getUTCMonth()); return; }
    this.value = _inputFormatNumber(t, ms);
  }

function __ditingElStepBy(delta) {
    const t = this._inputType();
    const stepAttr = this.getAttribute('step');
    if (!_INPUT_STEP_SCALE[t] || (stepAttr && stepAttr.trim().toLowerCase() === 'any')) {
      throw new DOMException("Failed to execute 'stepUp' on 'HTMLInputElement': This form element does not have allowed value steps.", 'InvalidStateError');
    }
    const scale = _INPUT_STEP_SCALE[t];
    let stepN = _INPUT_STEP_DEFAULT[t];
    if (stepAttr) { const s = Number(stepAttr); if (isFinite(s) && s > 0) stepN = s; }
    const allowed = stepN * scale;
    const minN = _inputParseNumber(t, this.getAttribute('min'));
    const maxN = _inputParseNumber(t, this.getAttribute('max'));
    const stepBase = isNaN(minN) ? 0 : minN;
    let value = this.valueAsNumber;
    if (isNaN(value)) value = isNaN(minN) ? 0 : minN;
    value += delta * allowed;
    value = stepBase + Math.round((value - stepBase) / allowed) * allowed;
    const effMin = (t === 'range' && isNaN(minN)) ? 0 : minN;
    const effMax = (t === 'range' && isNaN(maxN)) ? 100 : maxN;
    if (!isNaN(effMin) && value < effMin) value = effMin;
    if (!isNaN(effMax) && value > effMax) value = effMax;
    this.value = _inputFormatNumber(t, value);
  }

function __ditingElGetChecked() {
    if (_formChecked[this._nid] !== undefined) return _formChecked[this._nid];
    return this.hasAttribute("checked");
  }

function __ditingElSetChecked(v) {
    _formChecked[this._nid] = !!v;
    // Mirror the dirty checkedness into the Rust tree (NodeData::Element::
    // live_checked) so the widget paint draws the state. Same posture as
    // set_live_value: getAttribute/outerHTML keep showing only the parsed
    // `checked` attribute, like Chrome.
    _domRaw("set_live_checked", String(this._nid), v ? "1" : "0");
  }

function __ditingElGetSelected() {
    if (this._selected !== undefined) return this._selected;
    return this.hasAttribute("selected");
  }

function __ditingElSetSelected(v) {
    // Selecting an option deselects its siblings in the same select (Chrome:
    // option.selected = true moves select.value). glama.ai's admin form sets
    // selected on a freshly appended <option>; without sibling clearing the
    // old default-selected option kept winning every value/selectedIndex read.
    // Chrome's property setter never touches the `selected` ATTRIBUTE: the
    // attribute stays the parsed default (outerHTML keeps it, and reset()
    // restores from it); dirtiness lives only in _selected, which the getter
    // prefers. Stripping the attribute made reset() irreversible — the parsed
    // default was destroyed by the first assignment.
    v = !!v;
    const sa = _OPS.op_ancestor_local_name(this._nid, 'select');
    const p = sa >= 0 ? _wrap(sa) : null;
    if (v && p) {
      const siblings = p.querySelectorAll('option');
      for (let i = 0; i < siblings.length; i++) {
        if (siblings[i] !== this) siblings[i]._selected = false;
      }
    }
    __def(this, '_selected', v);
    // The displayed label may have moved — recompute the owning select's
    // mirror once, covering both this write and the sibling clears above.
    if (p) _mirrorSelectLabel(p);
  }

function __ditingElGetType() {
    // select and textarea report fixed IDL types, not the content attribute.
    // jQuery's select valHook branches on type === "select-one" to decide
    // scalar vs array .val(); "" here made every single select read as an
    // array, so value comparisons against strings never matched.
    if (this.localName === "select") return this.hasAttribute("multiple") ? "select-multiple" : "select-one";
    if (this.localName === "textarea") return "textarea";
    if (this.localName !== "input") return this.getAttribute("type") || "";
    const raw = (this.getAttribute("type") || "text").toLowerCase();
    return /^(hidden|text|search|tel|url|email|password|date|month|week|time|datetime-local|number|range|color|checkbox|radio|file|submit|image|reset|button)$/.test(raw) ? raw : "text";
  }

function __ditingElGetAction() {
    const action = this.getAttribute("action") || _docBase();
    try { return new URL(action, _docBase()).href; } catch(e) { return action; }
  }

function __ditingElGetForm() {
    const a = _OPS.op_ancestor_local_name(this._nid, 'form');
    return a >= 0 ? _wrap(a) : null;
  }

function __ditingElGetOptions() {
    if (this.localName !== 'select') return [];
    // HTMLOptionsCollection (platform/collections.impl.js): add/remove/selectedIndex/length on the prototype.
    return __diting_mkCollection(this.querySelectorAll('option'), 'options', this);
  }

function __ditingElSetOptions(v) {
    if (this.localName === 'select') return;
    Object.defineProperty(this, 'options', {
      value: v, writable: true, configurable: true, enumerable: true,
    });
  }

function __ditingElAdd(item, before = null) {
    if (this.localName !== 'select') {
      throw new TypeError("Illegal invocation");
    }
    if (!item || item.nodeType !== 1
        || (item.localName !== 'option' && item.localName !== 'optgroup')) {
      throw new TypeError("Failed to execute 'add' on 'HTMLSelectElement': parameter 1 is not of type 'HTMLOptionElement' or 'HTMLOptGroupElement'.");
    }
    if (typeof before === 'number') {
      const reference = this.options[before] || null;
      this.insertBefore(item, reference);
    } else if (before == null) {
      this.appendChild(item);
    } else {
      this.insertBefore(item, before);
    }
  }

function __ditingElGetSelectedIndex() {
    const opts = this.options;
    for (let i = 0; i < opts.length; i++) {
      // `.selected` already falls back to the parsed attribute when the option
      // was never dirtied; an explicit `_selected = false` must WIN over the
      // attribute (Chrome: dirtiness beats the parsed default), so no `||`
      // hasAttribute resurrection here — that arm undid deselection and kept
      // the old default winning selectedIndex after select.value moved it.
      if (opts[i].selected) return i;
    }
    // Only a single select implicitly selects its first option; a multiple
    // select with nothing chosen idles at -1 like a real browser.
    return opts.length && !this.hasAttribute('multiple') ? 0 : -1;
  }

function __ditingElSetSelectedIndex(v) {
    const opts = this.options;
    for (let i = 0; i < opts.length; i++) {
      // Direct _selected writes (not the property setter): the setter's
      // sibling-clearing walk is O(n) per option, and this loop IS the
      // batch form of that walk. The explicit mirror below covers the
      // whole assignment.
      opts[i]._selected = (i === v);
    }
    _mirrorSelectLabel(this);
  }

function __ditingElGetSelectedOptions() {
    if (this.localName !== 'select') return undefined;
    return __diting_mkCollection(Array.from(this.options).filter((o) => o.selected));
  }

function __ditingElGetMultiple() {
    if (this.localName !== 'select') return undefined;
    return this.hasAttribute('multiple');
  }

function __ditingElSetMultiple(v) {
    if (this.localName !== 'select') return;
    if (v) this.setAttribute('multiple', '');
    else this.removeAttribute('multiple');
  }

function __ditingElGetSize() {
    // input.size: reflected unsigned long limited to only positive numbers,
    // default 20 (Chrome 152 probed). Parse is the HTML non-negative
    // integer grammar (leading ws/+ tolerated, stops at the first
    // non-digit); 0, parse-fail and >= 2^31 all fall back to the default.
    if (this.localName === 'input') {
      const v = this.getAttribute('size');
      if (v !== null) {
        const m = /^\s*\+?(\d+)/.exec(v);
        if (m !== null) {
          const p = +m[1];
          if (p >= 1 && p <= 2147483647) return p;
        }
      }
      return 20;
    }
    if (this.localName !== 'select') return undefined;
    const n = parseInt(this.getAttribute('size'), 10);
    return Number.isFinite(n) && n > 0 ? n : (this.hasAttribute('multiple') ? 4 : 1);
  }

function __ditingElSetSize(v) {
    // Chrome's input.size setter THROWS IndexSizeError on a ToUint32 of 0
    // ("which is an invalid size") instead of writing; values above
    // 2^31-1 after the mod-2^32 wrap write the default string, smaller
    // wrapped values write verbatim (1e10 -> "1410065408").
    if (this.localName === 'input') {
      const n = Number(v) >>> 0;
      if (n === 0) {
        throw new DOMException(
          "Failed to set the 'size' property on 'HTMLInputElement': The value provided is 0, which is an invalid size.",
          'IndexSizeError');
      }
      this.setAttribute('size', String(n > 2147483647 ? 20 : n));
      return;
    }
    if (this.localName !== 'select') return;
    if (v != null && +v > 0) this.setAttribute('size', String(+v));
  }

function __ditingElGetMaxLength() {
    const t = this.localName;
    if (t !== 'input' && t !== 'textarea') return undefined;
    const v = this.getAttribute('maxlength');
    if (v !== null) {
      const m = /^\s*([+-]?\d+)/.exec(v);
      if (m !== null) {
        const p = +m[1];
        if (p >= 0 && p <= 2147483647) return p;
      }
    }
    return -1;
  }

function __ditingElSetMaxLength(v) {
    const t = this.localName;
    if (t !== 'input' && t !== 'textarea') return;
    const n = Number(v) | 0;
    if (n < 0) {
      throw new DOMException(
        "Failed to set the 'maxLength' property on '" + this.constructor.name + "': The value provided (" + n + ") is not positive or 0.",
        'IndexSizeError');
    }
    this.setAttribute('maxlength', String(n));
  }

function __ditingElGetMinLength() {
    const t = this.localName;
    if (t !== 'input' && t !== 'textarea') return undefined;
    const v = this.getAttribute('minlength');
    if (v !== null) {
      const m = /^\s*([+-]?\d+)/.exec(v);
      if (m !== null) {
        const p = +m[1];
        if (p >= 0 && p <= 2147483647) return p;
      }
    }
    return -1;
  }

function __ditingElSetMinLength(v) {
    const t = this.localName;
    if (t !== 'input' && t !== 'textarea') return;
    const n = Number(v) | 0;
    if (n < 0) {
      throw new DOMException(
        "Failed to set the 'minLength' property on '" + this.constructor.name + "': The value provided (" + n + ") is not positive or 0.",
        'IndexSizeError');
    }
    this.setAttribute('minlength', String(n));
  }

function __ditingElSetRows(v) {
    if (this.localName !== 'textarea') return;
    const n = Number(v) >>> 0;
    this.setAttribute('rows', String(n === 0 || n > 2147483647 ? 2 : n));
  }

function __ditingElGetCols() {
    if (this.localName !== 'textarea') return undefined;
    const v = this.getAttribute('cols');
    if (v !== null) {
      const m = /^\s*\+?(\d+)/.exec(v);
      if (m !== null) {
        const p = +m[1];
        if (p >= 1 && p <= 2147483647) return p;
      }
    }
    return 20;
  }

function __ditingElSetCols(v) {
    if (this.localName !== 'textarea') return;
    const n = Number(v) >>> 0;
    this.setAttribute('cols', String(n === 0 || n > 2147483647 ? 20 : n));
  }

function __ditingElGetWrap() {
    if (this.localName !== 'textarea') return undefined;
    return this.getAttribute('wrap') || '';
  }

function __ditingElSetWrap(v) {
    if (this.localName !== 'textarea') return;
    this.setAttribute('wrap', String(v));
  }

function __ditingElGetRows() {
    // (#36) textarea.rows is a reflected positive long (default 2) — it
    // shares this key with the table rows collection, so it dispatches
    // first; the setter next to the cols family above writes the default
    // string instead of throwing.
    if (this.localName === 'textarea') {
      const v = this.getAttribute('rows');
      if (v !== null) {
        const m = /^\s*\+?(\d+)/.exec(v);
        if (m !== null) {
          const p = +m[1];
          if (p >= 1 && p <= 2147483647) return p;
        }
      }
      return 2;
    }
    const t = this.localName;
    if (t === 'table') {
      const out = [];
      for (const name of ['thead', 'tbody', 'tfoot']) {
        for (const s of Array.from(this.children)) {
          if (s.localName === name) out.push(...Array.from(s.children));
        }
      }
      return __diting_mkCollection(out);
    }
    if (t === 'thead' || t === 'tbody' || t === 'tfoot') {
      return __diting_mkCollection(Array.from(this.children).filter((c) => c.localName === 'tr'));
    }
    return undefined;
  }

function __ditingElGetTBodies() {
    if (this.localName !== 'table') return undefined;
    return __diting_mkCollection(Array.from(this.children).filter((c) => c.localName === 'tbody'));
  }

function __ditingElGetTHead() {
    if (this.localName !== 'table') return undefined;
    return Array.from(this.children).find((c) => c.localName === 'thead') || null;
  }

function __ditingElGetTFoot() {
    if (this.localName !== 'table') return undefined;
    return Array.from(this.children).find((c) => c.localName === 'tfoot') || null;
  }

function __ditingElGetCaption() {
    if (this.localName !== 'table') return undefined;
    return Array.from(this.children).find((c) => c.localName === 'caption') || null;
  }

function __ditingElSetCaption(v) {
    if (this.localName !== 'table') return;
    if (v !== null && !(v && v.localName === 'caption')) throw new TypeError("Failed to set the 'caption' property on 'HTMLTableElement': The provided value is not of type 'HTMLTableCaptionElement'.");
    const old = this.caption; if (old) old.remove();
    if (v) this.insertBefore(v, this.firstChild);
  }

function __ditingElSetTHead(v) {
    if (this.localName !== 'table') return;
    if (v !== null && !(v && v.localName === 'thead')) throw new DOMException("Failed to set the 'tHead' property on 'HTMLTableElement': Not a thead element.", 'HierarchyRequestError');
    const old = this.tHead; if (old) old.remove();
    if (v) { const ref = Array.from(this.children).find((c) => c.localName !== 'caption' && c.localName !== 'colgroup'); this.insertBefore(v, ref || null); }
  }

function __ditingElSetTFoot(v) {
    if (this.localName !== 'table') return;
    if (v !== null && !(v && v.localName === 'tfoot')) throw new DOMException("Failed to set the 'tFoot' property on 'HTMLTableElement': Not a tfoot element.", 'HierarchyRequestError');
    const old = this.tFoot; if (old) old.remove();
    if (v) this.appendChild(v);
  }

function __ditingElCreateTHead() {
    if (this.localName !== 'table') return undefined;
    const head = this.tHead;
    if (head) return head;
    const created = document.createElement('thead');
    // caption/colgroup stay ahead of the thead, matching Chrome placement.
    const firstRowish = Array.from(this.children).find(
      (c) => c.localName !== 'caption' && c.localName !== 'colgroup'
    );
    this.insertBefore(created, firstRowish || null);
    return created;
  }

function __ditingElCreateTBody() {
    if (this.localName !== 'table') return undefined;
    const body = document.createElement('tbody');
    this.appendChild(body);
    return body;
  }

function __ditingElCreateTFoot() {
    if (this.localName !== 'table') return undefined;
    const foot = this.tFoot;
    if (foot) return foot;
    const created = document.createElement('tfoot');
    this.appendChild(created);
    return created;
  }

function __ditingElCreateCaption() {
    if (this.localName !== 'table') return undefined;
    const cap = this.caption;
    if (cap) return cap;
    const created = document.createElement('caption');
    this.insertBefore(created, this.firstChild);
    return created;
  }

function __ditingElInsertRow(index) {
    const t = this.localName;
    const rows = t === 'table' || t === 'thead' || t === 'tbody' || t === 'tfoot'
      ? Array.from(this.rows) : null;
    if (!rows) return undefined;
    index = index == null || Number.isNaN(+index) ? -1 : Math.trunc(+index);
    const owner = t === 'table' ? 'HTMLTableElement' : 'HTMLTableSectionElement';
    if (index < -1 || index > rows.length) {
      throw new DOMException(
        "Failed to execute 'insertRow' on '" + owner + "': The index provided (" + index + ") is out of range.",
        'IndexSizeError'
      );
    }
    const tr = document.createElement('tr');
    if (index === -1 || index === rows.length) {
      if (t === 'table') {
        // Append into the last tbody, creating one when the table has none.
        let body = null;
        for (const c of this.children) { if (c.localName === 'tbody') body = c; }
        if (!body) { body = document.createElement('tbody'); this.appendChild(body); }
        body.appendChild(tr);
      } else {
        this.appendChild(tr);
      }
    } else {
      const ref = rows[index];
      // Intermediate index: the new row belongs to the section OWNING that
      // row, never as a direct child of the table.
      ref.parentNode.insertBefore(tr, ref);
    }
    return tr;
  }

function __ditingElDeleteRow(index) {
    const t = this.localName;
    if (t !== 'table' && t !== 'thead' && t !== 'tbody' && t !== 'tfoot') return;
    index = index == null || Number.isNaN(+index) ? -1 : Math.trunc(+index);
    const rows = Array.from(this.rows);
    const row = index === -1 ? rows[rows.length - 1] : rows[index];
    const owner = t === 'table' ? 'HTMLTableElement' : 'HTMLTableSectionElement';
    if (!row) {
      throw new DOMException(
        "Failed to execute 'deleteRow' on '" + owner + "': The index provided (" + index + ") is out of range.",
        'IndexSizeError'
      );
    }
    row.remove();
  }

function __ditingElGetCells() {
    if (this.localName !== 'tr') return undefined;
    return __diting_mkCollection(Array.from(this.children).filter(
      (c) => c.localName === 'td' || c.localName === 'th'
    ));
  }

function __ditingElGetRowIndex() {
    if (this.localName !== 'tr') return -1;
    const table = typeof this.closest === 'function' ? this.closest('table') : null;
    if (!table) return -1;
    return Array.from(table.rows).indexOf(this);
  }

function __ditingElGetSectionRowIndex() {
    if (this.localName !== 'tr') return -1;
    if (!this.parentNode || !this.parentNode.children) return -1;
    return Array.from(this.parentNode.children)
      .filter((c) => c.localName === 'tr')
      .indexOf(this);
  }

function __ditingElInsertCell(index) {
    if (this.localName !== 'tr') return undefined;
    index = index == null || Number.isNaN(+index) ? -1 : Math.trunc(+index);
    const cells = Array.from(this.cells);
    if (index < -1 || index > cells.length) {
      throw new DOMException(
        "Failed to execute 'insertCell' on 'HTMLTableRowElement': The index provided (" + index + ") is out of range.",
        'IndexSizeError'
      );
    }
    const cell = document.createElement('td');
    if (index === -1 || index === cells.length) this.appendChild(cell);
    else this.insertBefore(cell, cells[index]);
    return cell;
  }

function __ditingElDeleteCell(index) {
    if (this.localName !== 'tr') return;
    index = index == null || Number.isNaN(+index) ? -1 : Math.trunc(+index);
    const cells = Array.from(this.cells);
    const cell = index === -1 ? cells[cells.length - 1] : cells[index];
    if (!cell) {
      throw new DOMException(
        "Failed to execute 'deleteCell' on 'HTMLTableRowElement': The index provided (" + index + ") is out of range.",
        'IndexSizeError'
      );
    }
    cell.remove();
  }

function __ditingElGetCellIndex() {
    if (this.localName !== 'td' && this.localName !== 'th') return -1;
    if (!this.parentNode || !this.parentNode.cells) return -1;
    return Array.from(this.parentNode.cells).indexOf(this);
  }

function __ditingElSubmit(submitter) {
    this._navigateSubmit(submitter);
  }

function __ditingElRequestSubmit(submitter) {
    // Per spec, a given submitter must be a submit button owned by this form;
    // both checks run before the submit event fires. A missing/null submitter
    // means "submit from the form itself".
    if (submitter !== undefined && submitter !== null) {
      if (!_isSubmitButton(submitter)) {
        throw new TypeError(
          "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not a submit button."
        );
      }
      if (submitter.form !== this) {
        throw new DOMException(
          "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not owned by this form element.",
          'NotFoundError'
        );
      }
    }
    if (!globalThis.__interactiveValidate(this, submitter)) return;
    // the platform SubmitEvent carries the submitter; UA-originated, so trusted
    const sev = new SubmitEvent('submit', { bubbles: true, cancelable: true, submitter: submitter === undefined ? null : submitter });
    _eventState(sev, 'isTrusted', true);
    const cancelled = !this.dispatchEvent(sev);
    if (cancelled) return;
    this._navigateSubmit(submitter);
  }

function __ditingElNavigateSubmit(submitter) {
    const pairs = [];
    const fields = this.querySelectorAll('input, select, textarea');
    for (let i = 0; i < fields.length; i++) {
      const f = fields[i];
      const name = f.getAttribute('name');
      if (!name) continue;
      if (f.getAttribute('disabled') !== null) continue;
      const tag = f.localName;
      const type = (f.getAttribute('type') || '').toLowerCase();
      if ((type === 'checkbox' || type === 'radio') && !f.checked) continue;
      if (type === 'file' || type === 'reset') continue;
      if (type === 'button') continue;
      if (type === 'submit' || tag === 'button') {
        if (submitter && f !== submitter) continue;
        if (!submitter) continue; // default submit: don't include submit button value
      }

      let val;
      if (tag === 'select') {
        const opt = f.querySelector('option[selected]') || f.querySelector('option');
        val = opt ? (opt.getAttribute('value') !== null ? opt.getAttribute('value') : opt.textContent) : '';
      } else if (tag === 'textarea') {
        val = f.value || f.textContent || '';
      } else {
        val = f.value !== undefined ? f.value : (f.getAttribute('value') || '');
      }
      const enc = (s) => encodeURIComponent(s).replace(/%20/g, '+').replace(/!/g, '%21');
      pairs.push(enc(name) + '=' + enc(val));
    }

    const action = this.getAttribute('action') || '';
    const method = (this.getAttribute('method') || 'GET').toUpperCase();
    const baseUrl = globalThis.location?.href || 'about:blank';
    let targetUrl;
    try { targetUrl = new URL(action, baseUrl).href; } catch(e) { targetUrl = action; }

    const encoded = pairs.join('&');
    if (method === 'POST') {
      _OPS.op_navigate(targetUrl, 'POST', encoded);
    } else {
      const sep = targetUrl.includes('?') ? '&' : '?';
      _OPS.op_navigate(targetUrl + (encoded ? sep + encoded : ''), 'GET', '');
    }
  }

function __ditingElReset() {
    this.dispatchEvent(new Event('reset', { bubbles: true }));
  }

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__ditingElAdd', __ditingElAdd);
  d('__ditingElCreateCaption', __ditingElCreateCaption);
  d('__ditingElCreateTBody', __ditingElCreateTBody);
  d('__ditingElCreateTFoot', __ditingElCreateTFoot);
  d('__ditingElCreateTHead', __ditingElCreateTHead);
  d('__ditingElDeleteCell', __ditingElDeleteCell);
  d('__ditingElDeleteRow', __ditingElDeleteRow);
  d('__ditingElGetAction', __ditingElGetAction);
  d('__ditingElGetCaption', __ditingElGetCaption);
  d('__ditingElGetCellIndex', __ditingElGetCellIndex);
  d('__ditingElGetCells', __ditingElGetCells);
  d('__ditingElGetChecked', __ditingElGetChecked);
  d('__ditingElGetCols', __ditingElGetCols);
  d('__ditingElGetFiles', __ditingElGetFiles);
  d('__ditingElGetForm', __ditingElGetForm);
  d('__ditingElGetMaxLength', __ditingElGetMaxLength);
  d('__ditingElGetMinLength', __ditingElGetMinLength);
  d('__ditingElGetMultiple', __ditingElGetMultiple);
  d('__ditingElGetOptions', __ditingElGetOptions);
  d('__ditingElGetRowIndex', __ditingElGetRowIndex);
  d('__ditingElGetRows', __ditingElGetRows);
  d('__ditingElGetSectionRowIndex', __ditingElGetSectionRowIndex);
  d('__ditingElGetSelected', __ditingElGetSelected);
  d('__ditingElGetSelectedIndex', __ditingElGetSelectedIndex);
  d('__ditingElGetSelectedOptions', __ditingElGetSelectedOptions);
  d('__ditingElGetSize', __ditingElGetSize);
  d('__ditingElGetTBodies', __ditingElGetTBodies);
  d('__ditingElGetTFoot', __ditingElGetTFoot);
  d('__ditingElGetTHead', __ditingElGetTHead);
  d('__ditingElGetType', __ditingElGetType);
  d('__ditingElGetValue', __ditingElGetValue);
  d('__ditingElGetValueAsDate', __ditingElGetValueAsDate);
  d('__ditingElGetValueAsNumber', __ditingElGetValueAsNumber);
  d('__ditingElGetWrap', __ditingElGetWrap);
  d('__ditingElInsertCell', __ditingElInsertCell);
  d('__ditingElInsertRow', __ditingElInsertRow);
  d('__ditingElNavigateSubmit', __ditingElNavigateSubmit);
  d('__ditingElRequestSubmit', __ditingElRequestSubmit);
  d('__ditingElReset', __ditingElReset);
  d('__ditingElSetCaption', __ditingElSetCaption);
  d('__ditingElSetChecked', __ditingElSetChecked);
  d('__ditingElSetCols', __ditingElSetCols);
  d('__ditingElSetFiles', __ditingElSetFiles);
  d('__ditingElSetMaxLength', __ditingElSetMaxLength);
  d('__ditingElSetMinLength', __ditingElSetMinLength);
  d('__ditingElSetMultiple', __ditingElSetMultiple);
  d('__ditingElSetOptions', __ditingElSetOptions);
  d('__ditingElSetRows', __ditingElSetRows);
  d('__ditingElSetSelected', __ditingElSetSelected);
  d('__ditingElSetSelectedIndex', __ditingElSetSelectedIndex);
  d('__ditingElSetSize', __ditingElSetSize);
  d('__ditingElSetTFoot', __ditingElSetTFoot);
  d('__ditingElSetTHead', __ditingElSetTHead);
  d('__ditingElSetValue', __ditingElSetValue);
  d('__ditingElSetValueAsDate', __ditingElSetValueAsDate);
  d('__ditingElSetValueAsNumber', __ditingElSetValueAsNumber);
  d('__ditingElSetWrap', __ditingElSetWrap);
  d('__ditingElStepBy', __ditingElStepBy);
  d('__ditingElSubmit', __ditingElSubmit);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
