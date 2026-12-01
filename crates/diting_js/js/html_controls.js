(function () { // @@SCOPE
// HTML Form Controls DOM API family (WHATWG §4.10): interface classes and
// their prototype members live directly on their owning prototypes instead
// of bouncing through Element.prototype.
const _htmlInterface = globalThis.__diting_htmlInterface;
const _markNative = globalThis.__diting_markNative;

const HTMLInputElement = _htmlInterface('HTMLInputElement', ['input']);
const HTMLSelectElement = _htmlInterface('HTMLSelectElement', ['select']);
const HTMLOptionElement = _htmlInterface('HTMLOptionElement', ['option']);
const HTMLTextAreaElement = _htmlInterface('HTMLTextAreaElement', ['textarea']);
const HTMLButtonElement = _htmlInterface('HTMLButtonElement', ['button']);
const HTMLLabelElement = _htmlInterface('HTMLLabelElement', ['label']);
const HTMLOptGroupElement = _htmlInterface('HTMLOptGroupElement', ['optgroup']);
const HTMLFieldSetElement = _htmlInterface('HTMLFieldSetElement', ['fieldset']);
const HTMLLegendElement = _htmlInterface('HTMLLegendElement', ['legend']);
const HTMLDataListElement = _htmlInterface('HTMLDataListElement', ['datalist']);
const HTMLProgressElement = _htmlInterface('HTMLProgressElement', ['progress']);

globalThis.HTMLInputElement = HTMLInputElement;
globalThis.HTMLSelectElement = HTMLSelectElement;
globalThis.HTMLOptionElement = HTMLOptionElement;
globalThis.HTMLTextAreaElement = HTMLTextAreaElement;
globalThis.HTMLButtonElement = HTMLButtonElement;
globalThis.HTMLLabelElement = HTMLLabelElement;
globalThis.HTMLOptGroupElement = HTMLOptGroupElement;
globalThis.HTMLFieldSetElement = HTMLFieldSetElement;
globalThis.HTMLLegendElement = HTMLLegendElement;
globalThis.HTMLDataListElement = HTMLDataListElement;
globalThis.HTMLProgressElement = HTMLProgressElement;

function _inputType(el) {
  return el.localName === 'input' ? (el.getAttribute('type') || 'text').toLowerCase() : '';
}

function _stepBy(el, delta) {
  const t = _inputType(el);
  const stepAttr = el.getAttribute('step');
  if (!_INPUT_STEP_SCALE[t] || (stepAttr && stepAttr.trim().toLowerCase() === 'any')) {
    throw new DOMException("Failed to execute 'stepUp' on 'HTMLInputElement': This form element does not have allowed value steps.", 'InvalidStateError');
  }
  const scale = _INPUT_STEP_SCALE[t];
  let stepN = _INPUT_STEP_DEFAULT[t];
  if (stepAttr) { const s = Number(stepAttr); if (isFinite(s) && s > 0) stepN = s; }
  const allowed = stepN * scale;
  const minN = _inputParseNumber(t, el.getAttribute('min'));
  const maxN = _inputParseNumber(t, el.getAttribute('max'));
  const stepBase = isNaN(minN) ? 0 : minN;
  let value = el.valueAsNumber;
  if (isNaN(value)) value = isNaN(minN) ? 0 : minN;
  value += delta * allowed;
  value = stepBase + Math.round((value - stepBase) / allowed) * allowed;
  const effMin = (t === 'range' && isNaN(minN)) ? 0 : minN;
  const effMax = (t === 'range' && isNaN(maxN)) ? 100 : maxN;
  if (!isNaN(effMin) && value < effMin) value = effMin;
  if (!isNaN(effMax) && value > effMax) value = effMax;
  el.value = _inputFormatNumber(t, value);
}

function _elemForm() {
  const a = _OPS.op_ancestor_local_name(this._nid, 'form');
  return a >= 0 ? _wrap(a) : null;
}

function _elemLabels() {
  if (!this.matches || !this.matches(_LABELABLE)) return _nodeList([]);
  const out = [];
  const doc = this.ownerDocument || globalThis.document;
  if (doc && doc.querySelectorAll) {
    const all = doc.querySelectorAll('label');
    for (let i = 0; i < all.length; i++) {
      if (_labeledControl(all[i]) === this) out.push(all[i]);
    }
  }
  // Detached trees: walk ancestor labels directly since document querySelectorAll
  // cannot see disconnected subtrees.
  for (let p = this.parentElement; p; p = p.parentElement) {
    if (p.tagName === 'LABEL' && _labeledControl(p) === this && out.indexOf(p) === -1) out.push(p);
  }
  return _nodeList(out);
}

// [ReflectNonNegative] long (maxLength / minLength): missing-value default -1;
// getter accepts [0, 2^31-1]; setter ToInt32s and throws IndexSizeError on < 0.
function _getNonNegLen(el, attr) {
  const v = el.getAttribute(attr);
  if (v !== null) {
    const m = /^\s*([+-]?\d+)/.exec(v);
    if (m !== null) {
      const p = +m[1];
      if (p >= 0 && p <= 2147483647) return p;
    }
  }
  return -1;
}
function _setNonNegLen(el, attr, prop, v) {
  const n = Number(v) | 0;
  if (n < 0) {
    throw new DOMException(
      "Failed to set the '" + prop + "' property on '" + el.constructor.name + "': The value provided (" + n + ") is not positive or 0.",
      'IndexSizeError');
  }
  el.setAttribute(attr, String(n));
}

const _formDesc = { configurable: true, enumerable: true, get: _elemForm };
const _labelsDesc = { configurable: true, enumerable: true, get: _elemLabels };
const _maxLengthDesc = {
  configurable: true, enumerable: true,
  get() { return _getNonNegLen(this, 'maxlength'); },
  set(v) { _setNonNegLen(this, 'maxlength', 'maxLength', v); },
};
const _minLengthDesc = {
  configurable: true, enumerable: true,
  get() { return _getNonNegLen(this, 'minlength'); },
  set(v) { _setNonNegLen(this, 'minlength', 'minLength', v); },
};

Object.defineProperties(HTMLInputElement.prototype, {
  form: _formDesc,
  labels: _labelsDesc,
  maxLength: _maxLengthDesc,
  minLength: _minLengthDesc,
  type: {
    configurable: true, enumerable: true,
    get() {
      const raw = (this.getAttribute('type') || 'text').toLowerCase();
      return /^(hidden|text|search|tel|url|email|password|date|month|week|time|datetime-local|number|range|color|checkbox|radio|file|submit|image|reset|button)$/.test(raw) ? raw : 'text';
    },
    set(v) { this.setAttribute('type', v); },
  },
  value: {
    configurable: true, enumerable: true,
    get() {
      const itype = (this.getAttribute('type') || '').toLowerCase();
      // File inputs never read the dirty-value store: their DOM value is the
      // fakepath string Chrome synthesizes from the selected list.
      if (itype === 'file') {
        const fs = _fileInputs[this._nid];
        return fs && fs.length ? 'C:\\fakepath\\' + fs[0].name : '';
      }
      const live = _OPS.op_get_live_value(this._nid);
      if (live !== null) return live;
      if (itype === 'checkbox' || itype === 'radio') {
        const attr = this.getAttribute('value');
        return attr !== null ? attr : 'on';
      }
      if (_NS_DATE_VALUE_TYPES.indexOf(itype) >= 0) {
        return _ns_sanitizeDateValue(itype, this.getAttribute('value') || '');
      }
      return this.getAttribute('value') || '';
    },
    set(v) {
      const itype = (this.getAttribute('type') || '').toLowerCase();
      if (itype === 'file') {
        if (String(v) === '') delete _fileInputs[this._nid];
        else throw new DOMException("Failed to set the 'value' property on 'HTMLInputElement': This input element accepts a filename, which may only be programmatically set to the empty string.", 'InvalidStateError');
        return;
      }
      if (_NS_DATE_VALUE_TYPES.indexOf(itype) >= 0) {
        const clean = _ns_sanitizeDateValue(itype, String(v));
        if (clean === '') _ns_dateDraft.set(this, String(v)); else _ns_dateDraft.delete(this);
        _ditingMutationEpoch++;
        _OPS.op_set_live_value(this._nid, clean);
        const rawLen = String(v).length;
        _ns_selectionStart.set(this, rawLen);
        _ns_selectionEnd.set(this, rawLen);
        _ns_mirrorSelection(this);
        return;
      }
      const shown = v === null ? '' : String(v);
      _ditingMutationEpoch++;
      _OPS.op_set_live_value(this._nid, shown);
      if (_ns_isTextEntry(this)) {
        const len = shown.length;
        _ns_selectionStart.set(this, len);
        _ns_selectionEnd.set(this, len);
        _ns_mirrorSelection(this);
      }
    },
  },
  files: {
    configurable: true, enumerable: true,
    get() {
      if (_inputType(this) !== 'file') return null;
      return _makeFileList(_fileInputs[this._nid] || []);
    },
    set(v) {
      if (_inputType(this) !== 'file') {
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
    },
  },
  valueAsNumber: {
    configurable: true, enumerable: true,
    get() {
      const t = _inputType(this);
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
    },
    set(n) {
      const t = _inputType(this);
      if (!_INPUT_NUM_TYPES[t]) throw new DOMException("Failed to set the 'valueAsNumber' property on 'HTMLInputElement': This input element does not support Number values.", 'InvalidStateError');
      n = Number(n);
      if (isNaN(n)) { this.value = ''; return; }
      if (!isFinite(n)) throw new TypeError("Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite.");
      this.value = _inputFormatNumber(t, n);
    },
  },
  valueAsDate: {
    configurable: true, enumerable: true,
    get() {
      const t = _inputType(this);
      if (!_INPUT_DATE_TYPES[t]) return null;
      const n = _inputParseNumber(t, this.value);
      if (isNaN(n)) return null;
      if (t === 'month') { const y = 1970 + Math.floor(n / 12); const mo = ((n % 12) + 12) % 12; return new Date(Date.UTC(y, mo, 1)); }
      return new Date(n);
    },
    set(d) {
      if (d !== null && d !== undefined && !(d instanceof Date)) throw new TypeError("Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'.");
      const t = _inputType(this);
      if (!_INPUT_DATE_TYPES[t]) throw new DOMException("Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.", 'InvalidStateError');
      if (d == null) { this.value = ''; return; }
      const ms = d.getTime();
      if (isNaN(ms)) { this.value = ''; return; }
      if (t === 'month') { this.value = _inputFormatNumber('month', (d.getUTCFullYear() - 1970) * 12 + d.getUTCMonth()); return; }
      this.value = _inputFormatNumber(t, ms);
    },
  },
  stepUp: {
    configurable: true, enumerable: true, writable: true,
    value: function stepUp(n) { _stepBy(this, n === undefined ? 1 : (n | 0)); },
  },
  stepDown: {
    configurable: true, enumerable: true, writable: true,
    value: function stepDown(n) { _stepBy(this, -(n === undefined ? 1 : (n | 0))); },
  },
  checked: {
    configurable: true, enumerable: true,
    get() {
      const c = _OPS.op_get_live_checked(this._nid);
      if (c >= 0) return c === 1;
      return this.hasAttribute('checked');
    },
    set(v) {
      _ditingMutationEpoch++;
      _OPS.op_set_live_checked(this._nid, !!v);
    },
  },
  indeterminate: {
    configurable: true, enumerable: true,
    get() { return _OPS.op_get_live_indeterminate(this._nid); },
    set(v) {
      _ditingMutationEpoch++;
      _OPS.op_set_live_indeterminate(this._nid, !!v);
    },
  },
  size: {
    configurable: true, enumerable: true,
    get() {
      const v = this.getAttribute('size');
      if (v !== null) {
        const m = /^\s*\+?(\d+)/.exec(v);
        if (m !== null) {
          const p = +m[1];
          if (p >= 1 && p <= 2147483647) return p;
        }
      }
      return 20;
    },
    set(v) {
      const n = Number(v) >>> 0;
      if (n === 0) {
        throw new DOMException(
          "Failed to set the 'size' property on 'HTMLInputElement': The value provided is 0, which is an invalid size.",
          'IndexSizeError');
      }
      this.setAttribute('size', String(n > 2147483647 ? 20 : n));
    },
  },
});
_markNative(HTMLInputElement.prototype.stepUp);
_markNative(HTMLInputElement.prototype.stepDown);

Object.defineProperties(HTMLSelectElement.prototype, {
  form: _formDesc,
  labels: _labelsDesc,
  options: {
    configurable: true, enumerable: true,
    get() {
      return __diting_mkCollection(this.querySelectorAll('option'), 'options', this);
    },
  },
  add: {
    configurable: true, enumerable: true, writable: true,
    value: function add(item, before = null) {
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
    },
  },
  selectedIndex: {
    configurable: true, enumerable: true,
    get() {
      const opts = this.options;
      for (let i = 0; i < opts.length; i++) {
        if (opts[i].selected) return i;
      }
      return opts.length && !this.hasAttribute('multiple') ? 0 : -1;
    },
    set(v) {
      const opts = this.options;
      for (let i = 0; i < opts.length; i++) {
        const sel = (i === v);
        opts[i]._selected = sel;
        _OPS.op_set_live_checked(opts[i]._nid, sel);
      }
      _mirrorSelectLabel(this);
    },
  },
  selectedOptions: {
    configurable: true, enumerable: true,
    get() {
      return __diting_mkCollection(Array.from(this.options).filter((o) => o.selected));
    },
  },
  value: {
    configurable: true, enumerable: true,
    get() {
      const opts = this.querySelectorAll('option');
      for (let i = 0; i < opts.length; i++) {
        if (opts[i].selected) {
          return opts[i].getAttribute('value') !== null ? opts[i].getAttribute('value') : opts[i].textContent;
        }
      }
      if (opts.length) return opts[0].getAttribute('value') !== null ? opts[0].getAttribute('value') : opts[0].textContent;
      return '';
    },
    set(v) {
      const wanted = String(v);
      const opts = this.querySelectorAll('option');
      for (let i = 0; i < opts.length; i++) {
        const attrV = opts[i].getAttribute('value');
        const optVal = attrV !== null ? attrV : opts[i].textContent;
        opts[i].selected = optVal === wanted;
      }
      _mirrorSelectLabel(this);
    },
  },
});
_markNative(HTMLSelectElement.prototype.add);

Object.defineProperties(HTMLOptionElement.prototype, {
  form: _formDesc,
  text: {
    configurable: true, enumerable: true,
    get() { return this.textContent; },
    set(v) { this.textContent = v; },
  },
  value: {
    configurable: true, enumerable: true,
    get() {
      const attr = this.getAttribute('value');
      return attr !== null ? attr : this.textContent;
    },
    set(v) { this.setAttribute('value', String(v)); },
  },
  selected: {
    configurable: true, enumerable: true,
    get() {
      if (this._selected !== undefined) return this._selected;
      return this.hasAttribute('selected');
    },
    set(v) {
      v = !!v;
      const sa = _OPS.op_ancestor_local_name(this._nid, 'select');
      const p = sa >= 0 ? _wrap(sa) : null;
      if (v && p && !p.hasAttribute('multiple')) {
        const siblings = p.querySelectorAll('option');
        for (let i = 0; i < siblings.length; i++) {
          if (siblings[i] !== this) {
            siblings[i]._selected = false;
            _OPS.op_set_live_checked(siblings[i]._nid, false);
          }
        }
      }
      __def(this, '_selected', v);
      _OPS.op_set_live_checked(this._nid, v);
      if (p) _mirrorSelectLabel(p);
    },
  },
});

Object.defineProperties(HTMLTextAreaElement.prototype, {
  form: _formDesc,
  labels: _labelsDesc,
  maxLength: _maxLengthDesc,
  minLength: _minLengthDesc,
  value: {
    configurable: true, enumerable: true,
    get() {
      const live = _OPS.op_get_live_value(this._nid);
      if (live !== null) return live;
      return this.textContent;
    },
    set(v) {
      const shown = v === null ? '' : String(v);
      _ditingMutationEpoch++;
      _OPS.op_set_live_value(this._nid, shown);
      const len = shown.length;
      _ns_selectionStart.set(this, len);
      _ns_selectionEnd.set(this, len);
      _ns_mirrorSelection(this);
    },
  },
});

Object.defineProperties(HTMLButtonElement.prototype, {
  form: _formDesc,
  labels: _labelsDesc,
});

Object.defineProperties(HTMLLabelElement.prototype, {
  form: _formDesc,
  htmlFor: {
    configurable: true, enumerable: true,
    get() { return this.getAttribute('for') || ''; },
    set(v) { this.setAttribute('for', String(v)); },
  },
  control: {
    configurable: true, enumerable: true,
    get() { return _labeledControl(this); },
  },
});

Object.defineProperty(HTMLFieldSetElement.prototype, 'form', _formDesc);

Object.defineProperty(HTMLDataListElement.prototype, 'options', {
  configurable: true, enumerable: true,
  get() { return __diting_mkCollection(this.querySelectorAll('option')); },
});

Object.defineProperty(HTMLProgressElement.prototype, 'labels', _labelsDesc);

// Text-entry selection APIs on HTMLInputElement & HTMLTextAreaElement.
const _ns_selTypeErr = function (el, method) {
  const ty = String(el.getAttribute && el.getAttribute('type') || 'text').toLowerCase();
  throw new DOMException(
    "Failed to execute '" + method + "' on 'HTMLInputElement': The input element's type ('" + ty + "') does not support selection.",
    'InvalidStateError');
};
for (const _C of [HTMLInputElement, HTMLTextAreaElement]) {
  Object.defineProperties(_C.prototype, {
    selectionStart: {
      configurable: true, enumerable: true,
      get() {
        if (!_ns_isTextEntry(this)) return null;
        return _ns_selectionStart.get(this) ?? 0;
      },
      set(v) {
        if (!_ns_isTextEntry(this)) _ns_selTypeErr(this, 'selectionStart');
        const len = String(this.value == null ? '' : this.value).length;
        const n = v == null ? 0 : Math.max(0, parseInt(v, 10) || 0);
        _ns_selectionStart.set(this, Math.min(n, len));
        _ns_mirrorSelection(this);
      },
    },
    selectionEnd: {
      configurable: true, enumerable: true,
      get() {
        if (!_ns_isTextEntry(this)) return null;
        return _ns_selectionEnd.get(this) ?? 0;
      },
      set(v) {
        if (!_ns_isTextEntry(this)) _ns_selTypeErr(this, 'selectionEnd');
        const len = String(this.value == null ? '' : this.value).length;
        const n = v == null ? 0 : Math.max(0, parseInt(v, 10) || 0);
        _ns_selectionEnd.set(this, Math.min(n, len));
        _ns_mirrorSelection(this);
      },
    },
    selectionDirection: {
      configurable: true, enumerable: true,
      get() { return _ns_selectionDir.get(this) ?? 'none'; },
      set(v) { _ns_selectionDir.set(this, v === 'forward' || v === 'backward' ? v : 'none'); },
    },
  });
  _C.prototype.setSelectionRange = function setSelectionRange(start, end) {
    if (!_ns_isTextEntry(this)) _ns_selTypeErr(this, 'setSelectionRange');
    let direction = arguments[2];
    start = Math.max(0, parseInt(start, 10) || 0);
    end = Math.max(0, parseInt(end, 10) || 0);
    direction = direction === 'forward' || direction === 'backward' ? direction : 'none';
    _ns_selectionStart.set(this, start);
    _ns_selectionEnd.set(this, end);
    _ns_selectionDir.set(this, direction);
    _ns_mirrorSelection(this);
  };
  _C.prototype.setRangeText = function setRangeText(replacement) {
    if (!_ns_isTextEntry(this)) _ns_selTypeErr(this, 'setRangeText');
    const strVal = String(this.value ?? '');
    const start = arguments[1] === undefined ? (this.selectionStart ?? 0) : Math.max(0, parseInt(arguments[1], 10) || 0);
    const end = arguments[2] === undefined ? (this.selectionEnd ?? 0) : Math.max(0, parseInt(arguments[2], 10) || 0);
    const repl = String(replacement);
    const oldStart = _ns_selectionStart.get(this) ?? start;
    const oldEnd = _ns_selectionEnd.get(this) ?? end;
    const newValue = strVal.slice(0, start) + repl + strVal.slice(end);
    this.value = newValue;
    const selectMode = arguments[3] || 'preserve';
    if (selectMode === 'select') {
      _ns_selectionStart.set(this, start);
      _ns_selectionEnd.set(this, start + repl.length);
      _ns_selectionDir.set(this, 'none');
    } else if (selectMode === 'start') {
      _ns_selectionStart.set(this, start);
      _ns_selectionEnd.set(this, start);
      _ns_selectionDir.set(this, 'none');
    } else if (selectMode === 'end') {
      _ns_selectionStart.set(this, start + repl.length);
      _ns_selectionEnd.set(this, start + repl.length);
      _ns_selectionDir.set(this, 'none');
    } else {
      if (oldStart < end && oldEnd > start) {
        _ns_selectionStart.set(this, start);
        _ns_selectionEnd.set(this, start + repl.length);
      } else {
        const shift = (p) => (p > end ? p + repl.length - (end - start) : p);
        _ns_selectionStart.set(this, Math.min(shift(oldStart), newValue.length));
        _ns_selectionEnd.set(this, Math.min(shift(oldEnd), newValue.length));
      }
    }
    _ns_mirrorSelection(this);
  };
  _C.prototype.select = function select() {
    const val = this.value;
    if (val === undefined || val === null) return;
    const len = String(val).length;
    _ns_selectionStart.set(this, 0);
    _ns_selectionEnd.set(this, len);
    _ns_selectionDir.set(this, 'none');
    _ns_mirrorSelection(this);
  };
  _markNative(_C.prototype.setSelectionRange);
  _markNative(_C.prototype.setRangeText);
  _markNative(_C.prototype.select);
}

// `new Option(text, value, defaultSelected, selected)` legacy factory.
if (typeof Option === 'undefined') {
  globalThis.Option = function Option(text, value, defaultSelected, selected) {
    const opt = document.createElement('option');
    if (text !== undefined && text !== null) opt.textContent = String(text);
    if (value !== undefined && value !== null) opt.setAttribute('value', String(value));
    if (defaultSelected) opt.setAttribute('selected', '');
    if (selected) opt.selected = true;
    return opt;
  };
  globalThis.Option.prototype = HTMLOptionElement.prototype;
}

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('HTMLButtonElement', HTMLButtonElement);
  d('HTMLInputElement', HTMLInputElement);
  d('HTMLSelectElement', HTMLSelectElement);
  d('HTMLTextAreaElement', HTMLTextAreaElement);
  d('_htmlInterface', _htmlInterface);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
