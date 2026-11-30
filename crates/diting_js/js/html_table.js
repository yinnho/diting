(function () { // @@SCOPE
// HTML Table DOM API family (WHATWG §4.9): interface classes and their
// prototype members live directly on their owning prototypes instead of
// bouncing through Element.prototype.
const _htmlInterface = globalThis.__diting_htmlInterface;

const HTMLTableElement = _htmlInterface('HTMLTableElement', ['table'], [
  'align', 'border', 'frame', 'rules', 'summary', 'width',
  { name: 'bgColor', nullEmpty: true },
  { name: 'cellPadding', nullEmpty: true },
  { name: 'cellSpacing', nullEmpty: true },
]);
const HTMLTableRowElement = _htmlInterface('HTMLTableRowElement', ['tr'], [
  'align', { name: 'ch', attr: 'char' }, { name: 'chOff', attr: 'charoff' },
  'vAlign', { name: 'bgColor', nullEmpty: true },
]);
const HTMLTableCellElement = _htmlInterface('HTMLTableCellElement', ['td', 'th'], [
  'align', 'axis', 'height', 'width', 'headers', 'abbr',
  { name: 'ch', attr: 'char' }, { name: 'chOff', attr: 'charoff' },
  { name: 'noWrap', boolean: true }, 'vAlign',
  { name: 'bgColor', nullEmpty: true },
  { name: 'colSpan', ulong: [1, 1000, 1] },
  { name: 'rowSpan', ulong: [0, 65534, 1] },
  { name: 'scope', keywords: ['row', 'col', 'rowgroup', 'colgroup'] },
]);
const HTMLTableSectionElement = _htmlInterface('HTMLTableSectionElement', ['thead', 'tbody', 'tfoot'], [
  'align', { name: 'ch', attr: 'char' }, { name: 'chOff', attr: 'charoff' }, 'vAlign',
]);
const HTMLTableColElement = _htmlInterface('HTMLTableColElement', ['col', 'colgroup'], [
  'align', { name: 'ch', attr: 'char' }, { name: 'chOff', attr: 'charoff' },
  'vAlign', 'width',
  { name: 'span', ulong: [1, 1000, 1] },
]);
const HTMLTableCaptionElement = _htmlInterface('HTMLTableCaptionElement', ['caption']);

globalThis.HTMLTableElement = HTMLTableElement;
globalThis.HTMLTableRowElement = HTMLTableRowElement;
globalThis.HTMLTableCellElement = HTMLTableCellElement;
globalThis.HTMLTableSectionElement = HTMLTableSectionElement;
globalThis.HTMLTableColElement = HTMLTableColElement;
globalThis.HTMLTableCaptionElement = HTMLTableCaptionElement;

function _insertTableRow(el, isTable, index) {
  const rows = Array.from(el.rows);
  index = index == null || Number.isNaN(+index) ? -1 : Math.trunc(+index);
  const owner = isTable ? 'HTMLTableElement' : 'HTMLTableSectionElement';
  if (index < -1 || index > rows.length) {
    throw new DOMException(
      "Failed to execute 'insertRow' on '" + owner + "': The index provided (" + index + ") is out of range.",
      'IndexSizeError'
    );
  }
  const tr = document.createElement('tr');
  if (index === -1 || index === rows.length) {
    if (isTable) {
      let body = null;
      for (const c of el.children) { if (c.localName === 'tbody') body = c; }
      if (!body) { body = document.createElement('tbody'); el.appendChild(body); }
      body.appendChild(tr);
    } else {
      el.appendChild(tr);
    }
  } else {
    const ref = rows[index];
    ref.parentNode.insertBefore(tr, ref);
  }
  return tr;
}

function _deleteTableRow(el, isTable, index) {
  index = index == null || Number.isNaN(+index) ? -1 : Math.trunc(+index);
  const rows = Array.from(el.rows);
  const row = index === -1 ? rows[rows.length - 1] : rows[index];
  const owner = isTable ? 'HTMLTableElement' : 'HTMLTableSectionElement';
  if (!row) {
    throw new DOMException(
      "Failed to execute 'deleteRow' on '" + owner + "': The index provided (" + index + ") is out of range.",
      'IndexSizeError'
    );
  }
  row.remove();
}

Object.defineProperties(HTMLTableElement.prototype, {
  caption: {
    configurable: true, enumerable: true,
    get() { return Array.from(this.children).find((c) => c.localName === 'caption') || null; },
    set(v) {
      if (v !== null && !(v && v.localName === 'caption')) {
        throw new TypeError("Failed to set the 'caption' property on 'HTMLTableElement': The provided value is not of type 'HTMLTableCaptionElement'.");
      }
      const old = this.caption; if (old) old.remove();
      if (v) this.insertBefore(v, this.firstChild);
    },
  },
  tHead: {
    configurable: true, enumerable: true,
    get() { return Array.from(this.children).find((c) => c.localName === 'thead') || null; },
    set(v) {
      if (v !== null && !(v && v.localName === 'thead')) {
        throw new DOMException("Failed to set the 'tHead' property on 'HTMLTableElement': Not a thead element.", 'HierarchyRequestError');
      }
      const old = this.tHead; if (old) old.remove();
      if (v) {
        const ref = Array.from(this.children).find((c) => c.localName !== 'caption' && c.localName !== 'colgroup');
        this.insertBefore(v, ref || null);
      }
    },
  },
  tFoot: {
    configurable: true, enumerable: true,
    get() { return Array.from(this.children).find((c) => c.localName === 'tfoot') || null; },
    set(v) {
      if (v !== null && !(v && v.localName === 'tfoot')) {
        throw new DOMException("Failed to set the 'tFoot' property on 'HTMLTableElement': Not a tfoot element.", 'HierarchyRequestError');
      }
      const old = this.tFoot; if (old) old.remove();
      if (v) this.appendChild(v);
    },
  },
  tBodies: {
    configurable: true, enumerable: true,
    get() { return __diting_mkCollection(Array.from(this.children).filter((c) => c.localName === 'tbody')); },
  },
  rows: {
    configurable: true, enumerable: true,
    get() {
      // Spec order: thead rows, then each tbody's rows in tree order, then tfoot rows.
      const out = [];
      for (const name of ['thead', 'tbody', 'tfoot']) {
        for (const s of Array.from(this.children)) {
          if (s.localName === name) out.push(...Array.from(s.children));
        }
      }
      return __diting_mkCollection(out);
    },
  },
  createTHead: {
    configurable: true, enumerable: true, writable: true,
    value: function createTHead() {
      const head = this.tHead;
      if (head) return head;
      const created = document.createElement('thead');
      const firstRowish = Array.from(this.children).find(
        (c) => c.localName !== 'caption' && c.localName !== 'colgroup'
      );
      this.insertBefore(created, firstRowish || null);
      return created;
    },
  },
  deleteTHead: {
    configurable: true, enumerable: true, writable: true,
    value: function deleteTHead() { const h = this.tHead; if (h) h.remove(); },
  },
  createTFoot: {
    configurable: true, enumerable: true, writable: true,
    value: function createTFoot() {
      const foot = this.tFoot;
      if (foot) return foot;
      const created = document.createElement('tfoot');
      this.appendChild(created);
      return created;
    },
  },
  deleteTFoot: {
    configurable: true, enumerable: true, writable: true,
    value: function deleteTFoot() { const f = this.tFoot; if (f) f.remove(); },
  },
  createTBody: {
    configurable: true, enumerable: true, writable: true,
    value: function createTBody() {
      const body = document.createElement('tbody');
      this.appendChild(body);
      return body;
    },
  },
  createCaption: {
    configurable: true, enumerable: true, writable: true,
    value: function createCaption() {
      const cap = this.caption;
      if (cap) return cap;
      const created = document.createElement('caption');
      this.insertBefore(created, this.firstChild);
      return created;
    },
  },
  deleteCaption: {
    configurable: true, enumerable: true, writable: true,
    value: function deleteCaption() { const c = this.caption; if (c) c.remove(); },
  },
  insertRow: {
    configurable: true, enumerable: true, writable: true,
    value: function insertRow(index) { return _insertTableRow(this, true, index); },
  },
  deleteRow: {
    configurable: true, enumerable: true, writable: true,
    value: function deleteRow(index) { _deleteTableRow(this, true, index); },
  },
});

Object.defineProperties(HTMLTableSectionElement.prototype, {
  rows: {
    configurable: true, enumerable: true,
    get() { return __diting_mkCollection(Array.from(this.children).filter((c) => c.localName === 'tr')); },
  },
  insertRow: {
    configurable: true, enumerable: true, writable: true,
    value: function insertRow(index) { return _insertTableRow(this, false, index); },
  },
  deleteRow: {
    configurable: true, enumerable: true, writable: true,
    value: function deleteRow(index) { _deleteTableRow(this, false, index); },
  },
});

Object.defineProperties(HTMLTableRowElement.prototype, {
  cells: {
    configurable: true, enumerable: true,
    get() { return __diting_mkCollection(Array.from(this.children).filter((c) => c.localName === 'td' || c.localName === 'th')); },
  },
  rowIndex: {
    configurable: true, enumerable: true,
    get() {
      const table = typeof this.closest === 'function' ? this.closest('table') : null;
      if (!table) return -1;
      return Array.from(table.rows).indexOf(this);
    },
  },
  sectionRowIndex: {
    configurable: true, enumerable: true,
    get() {
      if (!this.parentNode || !this.parentNode.children) return -1;
      return Array.from(this.parentNode.children).filter((c) => c.localName === 'tr').indexOf(this);
    },
  },
  insertCell: {
    configurable: true, enumerable: true, writable: true,
    value: function insertCell(index) {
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
    },
  },
  deleteCell: {
    configurable: true, enumerable: true, writable: true,
    value: function deleteCell(index) {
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
    },
  },
});

Object.defineProperty(HTMLTableCellElement.prototype, 'cellIndex', {
  configurable: true, enumerable: true,
  get() {
    if (!this.parentNode || !this.parentNode.cells) return -1;
    return Array.from(this.parentNode.cells).indexOf(this);
  },
});

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('_htmlInterface', _htmlInterface);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
