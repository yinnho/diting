(function () { // @@SCOPE
"use strict";
// god-file split (Phase 7 E1): Element activation/popover/dialog implementation
// bodies. These are strict because class-method bodies are strict; domcore keeps
// one ordered shell per original Element member and forwards `this` exactly.
// This file patches no prototype and reads DOM/platform names only at call time.

function __ditingElResolveInlineHandler(name) {
    // name = 'onclick' / 'onsubmit' / etc. Compile the content attribute
    // as a function body on first read and cache it on the instance.
    const cache = this.__inlineHandlerCache || __def(this, '__inlineHandlerCache', {});
    if (Object.prototype.hasOwnProperty.call(cache, name)) return cache[name];
    const src = this.getAttribute && this.getAttribute(name);
    if (!src) { cache[name] = null; return null; }
    try {
      cache[name] = new Function('event', src);
    } catch (e) {
      cache[name] = null;
    }
    return cache[name];
  }

function __ditingElClick() {
    // Disabled form controls have no activation behaviour and dispatch no
    // click event at all — own disabled attribute or disabled by an ancestor
    // <fieldset disabled> (first <legend> exempt).
    if (_isFormControlDisabled(this)) return;
    // File chooser interception (#239): a real browser opens the native
    // picker here and the page waits for the user's selection. The engine
    // has no picker UI — instead the input becomes the session's PENDING
    // CHOOSER: selector-less set_files feeds it (el.files + input/change
    // dispatch), so off-DOM inputs whose listeners attach only on widget
    // click (doudian's new upload bundle) become drivable. Latest click()
    // wins; the record is page-global state, so a navigation clears it.
    if (this.tagName === 'INPUT' && (this.getAttribute('type') || '').toLowerCase() === 'file') {
      const prev = globalThis.__ditingFileChooser;
      globalThis.__ditingFileChooser = { el: this, at: Date.now(), gen: prev ? prev.gen + 1 : 1 };
    }
    // "Click in progress" flag per spec, checked BEFORE any pre-activation
    // step: a nested .click() on an element whose click is still running must
    // be a full no-op, not a second state flip. This also stops a control's
    // handler clicking its own label from bouncing the click back.
    if (this._ditingClickInProgress) return;
    __def(this, '_ditingClickInProgress', true);
    try {
      // Pre-click activation steps (HTML spec): a checkbox/radio flips BEFORE
      // the click event dispatches, so listeners observe the new state, and
      // the flip reverts if the event is cancelled. Radio groups uncheck
      // same-name peers up front; a cancel restores every prior state.
      // Checkbox activation also clears `indeterminate`; a cancel restores it
      // along with `checked`. The rest of activation (label forwarding,
      // anchors, submit) runs after an uncanceled dispatch.
      const flip = _preClickFlip(this);
      const cancelled = !this.dispatchEvent(new MouseEvent("click", {bubbles: true, cancelable: true}));
      if (cancelled) {
        _cancelPreClickFlip(flip);
        return;
      }
      _commitPreClickFlip(flip);
      if (flip && flip.el.checked !== flip.oldChecked) return;
      _postClickActivation(this);
    } finally {
      this._ditingClickInProgress = false;
    }
  }

function __ditingElFocus(options) {
    if (_isFormControlDisabled(this)) return;
    if (globalThis.__diting_focused === this) return;
    if (globalThis.__diting_focused) _fireBlurFamily(globalThis.__diting_focused);
    globalThis.__diting_focused = this;
    globalThis.__diting_click_target = this;
    _domRaw("set_focused", String(this._nid), "1");
    // Chrome: script focus() puts the caret at the end of the value unless
    // the control already has a recorded selection (refocus restores it).
    if (_ns_isTextEntry(this) && _ns_selectionStart.get(this) == null) {
      const len = String(this.value ?? '').length;
      _ns_selectionStart.set(this, len);
      _ns_selectionEnd.set(this, len);
      _ns_mirrorSelection(this);
    }
    this.dispatchEvent(new FocusEvent("focus"));
    this.dispatchEvent(new FocusEvent("focusin", {bubbles: true}));
    // #215: focus() implies scrollIntoView nearest/nearest (CSSOM View
    // §3) — the login/form flows that focus an off-screen control expect
    // the viewport to follow. preventScroll opts out.
    if (!(options && options.preventScroll)) {
      try { this.scrollIntoView({block: 'nearest', inline: 'nearest'}); } catch (e) {}
    }
  }

function __ditingElBlur() {
    if (globalThis.__diting_focused !== this) return;
    _fireBlurFamily(this);
  }

function __ditingElPopoverAttrValue() {
    const v = this.getAttribute("popover");
    if (v !== null) return v;
    const names = _domParse("attribute_names", this._nid) || [];
    for (let i = 0; i < names.length; i++) {
      if (names[i].toLowerCase() === "popover") return this.getAttribute(names[i]);
    }
    return null;
  }

function __ditingElGetPopover() {
    const raw = this._popoverAttrValue();
    if (raw === null) return null;
    const v = String(raw).toLowerCase();
    if (v === "auto" || v === "hint" || v === "manual") return v;
    if (v === "") return "auto";
    return "manual";
  }

function __ditingElPopoverRemoveAttr() {
    if (this.getAttribute("popover") !== null) { this.removeAttribute("popover"); return; }
    const names = _domParse("attribute_names", this._nid) || [];
    for (let i = 0; i < names.length; i++) {
      if (names[i].toLowerCase() === "popover") { this.removeAttribute(names[i]); return; }
    }
  }

function __ditingElCheckPopoverValidity(expectedToBeShowing) {
    if (this.popover === null) throw new DOMException("Not supported on elements that don't have a valid value for the popover attribute", "NotSupportedError");
    const showing = this._popoverState === "showing";
    if ((expectedToBeShowing && !showing) || (!expectedToBeShowing && showing)) return false;
    if (!this.isConnected) throw new DOMException("Invalid on popover elements which aren't connected", "InvalidStateError");
    return true;
  }

function __ditingElShowPopover() {
    if (!this._checkPopoverValidity(/*expectedToBeShowing*/false)) return;
    const beforeEvent = new ToggleEvent("beforetoggle", { cancelable: true, oldState: "closed", newState: "open" });
    if (!this.dispatchEvent(beforeEvent)) return;
    // The beforetoggle handler may have changed our type or shown us; re-check.
    if (!this._checkPopoverValidity(/*expectedToBeShowing*/false)) return;
    __def(this, '_popoverState', "showing");
    const target = this;
    setTimeout(() => { try { target.dispatchEvent(new ToggleEvent("toggle", { oldState: "closed", newState: "open" })); } catch (e) {} }, 0);
  }

function __ditingElHidePopover() {
    if (!this._checkPopoverValidity(/*expectedToBeShowing*/true)) return;
    this.dispatchEvent(new ToggleEvent("beforetoggle", { oldState: "open", newState: "closed" }));
    __def(this, '_popoverState', "hidden");
    const target = this;
    setTimeout(() => { try { target.dispatchEvent(new ToggleEvent("toggle", { oldState: "open", newState: "closed" })); } catch (e) {} }, 0);
  }

function __ditingElTogglePopover(force) {
    let options = force;
    if (options && typeof options === "object") force = options.force;
    const showing = this._popoverState === "showing";
    if (showing && (force === undefined || force === null || force === false)) {
      this.hidePopover();
    } else if (force === undefined || force === null || force === true) {
      this.showPopover();
    }
    return this._popoverState === "showing";
  }

function __ditingElPopoverTypeMaybeChanged(prevType) {
    const newType = this.popover;
    if (this._popoverState === "showing" && prevType !== newType) {
      // Hide directly. Do not call hidePopover(): it re-validates against the
      // popover attribute, which may now be removed (No Popover), and would
      // throw NotSupportedError. This mirrors the spec hide with throw=false.
      this.dispatchEvent(new ToggleEvent("beforetoggle", { oldState: "open", newState: "closed" }));
      __def(this, '_popoverState', "hidden");
      const target = this;
      setTimeout(() => { try { target.dispatchEvent(new ToggleEvent("toggle", { oldState: "open", newState: "closed" })); } catch (e) {} }, 0);
    }
  }

function __ditingElDialogShow() {
    if (this.hasAttribute('open')) { if (this._dialogModal) throw new DOMException("The dialog is already open as a modal dialog.", "InvalidStateError"); return; }
    const before = new ToggleEvent("beforetoggle", { cancelable: true, oldState: "closed", newState: "open" });
    if (!this.dispatchEvent(before)) return;
    if (this.hasAttribute('open')) return;
    this.setAttribute('open', ''); __def(this, '_dialogModal', false);
    const self = this; setTimeout(() => { try { self.dispatchEvent(new ToggleEvent("toggle", { oldState: "closed", newState: "open" })); } catch (e) {} }, 0);
  }

function __ditingElDialogShowModal() {
    if (this.hasAttribute('open')) throw new DOMException("The dialog is already open.", "InvalidStateError");
    if (!this.isConnected) throw new DOMException("The dialog is not connected to a document.", "InvalidStateError");
    const before = new ToggleEvent("beforetoggle", { cancelable: true, oldState: "closed", newState: "open" });
    if (!this.dispatchEvent(before)) return;
    if (this.hasAttribute('open')) return;
    this.setAttribute('open', ''); __def(this, '_dialogModal', true);
    const self = this; setTimeout(() => { try { self.dispatchEvent(new ToggleEvent("toggle", { oldState: "closed", newState: "open" })); } catch (e) {} }, 0);
  }

function __ditingElDialogClose(result, fireClose) {
    if (!this.hasAttribute('open')) return;
    this.dispatchEvent(new ToggleEvent("beforetoggle", { oldState: "open", newState: "closed" }));
    this.removeAttribute('open'); __def(this, '_dialogModal', false);
    if (result !== undefined) this._returnValue = String(result);
    const self = this;
    setTimeout(() => { try { self.dispatchEvent(new ToggleEvent("toggle", { oldState: "open", newState: "closed" })); } catch (e) {} }, 0);
    if (fireClose) setTimeout(() => { try { self.dispatchEvent(new Event('close', { bubbles: false, cancelable: false })); } catch (e) {} }, 0);
  }

function __ditingElDialogRequestClose(result) {
    if (!this.hasAttribute('open')) return;
    if (this._dialogCancelFiring) return; // no re-entrant cancel
    __def(this, '_dialogCancelFiring', true);
    let canceled = false;
    try { const ev = new Event('cancel', { bubbles: false, cancelable: true }); this.dispatchEvent(ev); canceled = ev.defaultPrevented; }
    finally { this._dialogCancelFiring = false; }
    if (canceled) return;
    this._dialogClose(result, true);
  }

function __ditingElAttachInternals() {
    const reg = (typeof customElements !== 'undefined' && customElements._registry) ? customElements._registry : null;
    if (!reg || !reg.get(this.localName)) throw new DOMException("Failed to execute 'attachInternals' on 'HTMLElement': Unable to attach ElementInternals to non-custom elements.", "NotSupportedError");
    if (this.getAttribute('is')) throw new DOMException("Failed to execute 'attachInternals' on 'HTMLElement': Unable to attach ElementInternals to a customized built-in element.", "NotSupportedError");
    if (this._internalsAttached) throw new DOMException("Failed to execute 'attachInternals' on 'HTMLElement': ElementInternals for the specified element was already attached.", "NotSupportedError");
    this._internalsAttached = true;
    return new ElementInternals(this);
  }

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__ditingElAttachInternals', __ditingElAttachInternals);
  d('__ditingElBlur', __ditingElBlur);
  d('__ditingElCheckPopoverValidity', __ditingElCheckPopoverValidity);
  d('__ditingElClick', __ditingElClick);
  d('__ditingElDialogClose', __ditingElDialogClose);
  d('__ditingElDialogRequestClose', __ditingElDialogRequestClose);
  d('__ditingElDialogShow', __ditingElDialogShow);
  d('__ditingElDialogShowModal', __ditingElDialogShowModal);
  d('__ditingElFocus', __ditingElFocus);
  d('__ditingElGetPopover', __ditingElGetPopover);
  d('__ditingElHidePopover', __ditingElHidePopover);
  d('__ditingElPopoverAttrValue', __ditingElPopoverAttrValue);
  d('__ditingElPopoverRemoveAttr', __ditingElPopoverRemoveAttr);
  d('__ditingElPopoverTypeMaybeChanged', __ditingElPopoverTypeMaybeChanged);
  d('__ditingElResolveInlineHandler', __ditingElResolveInlineHandler);
  d('__ditingElShowPopover', __ditingElShowPopover);
  d('__ditingElTogglePopover', __ditingElTogglePopover);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
