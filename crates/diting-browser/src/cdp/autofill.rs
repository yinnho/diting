//! `Autofill.trigger` credit-card form detection, live value assignment,
//! `:autofill` pseudo-class state, and Chromium-ordered trusted event dispatch.

use serde_json::{json, Value};

use super::params::{integer, invalid};
use super::{page_of, Failure, SharedHub};
use crate::session::{send_command, SessionCommand};

const MAX_AUTOFILL_CARD_JSON_BYTES: usize = 64 * 1024;

pub(super) async fn trigger(hub: &SharedHub, session: &str, params: &Value) -> Result<(), Failure> {
    let field_id = integer(params, "fieldId")?;
    if field_id <= 0 {
        return Err(invalid("fieldId must be positive"));
    }
    let card = match params.get("card") {
        None | Some(Value::Null) => json!({}),
        Some(v) if v.is_object() => v.clone(),
        Some(_) => return Err(invalid("card must be an object")),
    };
    let card_json = serde_json::to_string(&card).map_err(|_| invalid("Invalid card"))?;
    if card_json.len() > MAX_AUTOFILL_CARD_JSON_BYTES {
        return Err(invalid("card payload exceeds maximum size"));
    }
    let engine = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.engine_session.clone()
    };
    let script = format!(
        r#"(function(){{
  var dom = globalThis.__diting_cdp && globalThis.__diting_cdp.dom;
  var anchor = dom && dom.byId ? dom.byId({field_id}) : null;
  var card = {card_json};
  if (!anchor || anchor.nodeType !== 1 || anchor.tagName !== 'INPUT') return;

  function labelText(el) {{
    var txt = '';
    if (el.id) {{
      try {{
        var lbls = document.querySelectorAll('label[for]');
        for (var i = 0; i < lbls.length; i++) {{
          if (lbls[i].getAttribute('for') === el.id) txt += ' ' + (lbls[i].textContent || '');
        }}
      }} catch (_) {{}}
    }}
    return txt;
  }}

  function classify(el) {{
    if (!el || el.tagName !== 'INPUT') return null;
    var ac = String(el.getAttribute('autocomplete') || '').trim().toLowerCase();
    if (ac === 'cc-number') return 'number';
    if (ac === 'cc-name') return 'name';
    if (ac === 'cc-exp-month') return 'expiryMonth';
    if (ac === 'cc-exp-year') return 'expiryYear';
    if (ac === 'cc-csc') return 'cvc';
    if (ac === 'cc-exp') return 'expiry';
    var hay = (
      String(el.id || '') + ' ' +
      String(el.getAttribute('name') || '') + ' ' +
      ac + ' ' +
      labelText(el)
    ).toLowerCase();
    if (/verification[_ -]?code|\bcvc\b|\bcvv\b|\bcsc\b|security[_ -]?code/.test(hay)) return 'cvc';
    if (/exp[_ -]?month|ccmonth|expiry[_ -]?month|expiration[_ -]?month/.test(hay)) return 'expiryMonth';
    if (/exp[_ -]?(?:4[_ -]?digit[_ -]?)?year|ccyear|expiry[_ -]?year|expiration[_ -]?year/.test(hay)) return 'expiryYear';
    if (/credit[_ -]?card[_ -]?name|cc[_ -]?name|ccname|cardholder|name[_ -]?on[_ -]?card/.test(hay)) return 'name';
    if (/credit[_ -]?card[_ -]?number|card[_ -]?number|cardnumber|cc[_ -]?num|ccnum/.test(hay)) return 'number';
    if (/cc[_ -]?exp\b|expiry|expiration/.test(hay)) return 'expiry';
    return null;
  }}

  if (!classify(anchor)) return;

  if (!globalThis.__diting_autofilled) {{
    globalThis.__diting_autofilled = new WeakSet();
  }}
  if (!globalThis.__diting_autofill_matches_patched && typeof Element === 'function' && Element.prototype && typeof Element.prototype.matches === 'function') {{
    globalThis.__diting_autofill_matches_patched = true;
    var _origMatches = Element.prototype.matches;
    Element.prototype.matches = function matches(sel) {{
      var s = String(sel || '').trim();
      if (s === ':autofill' || s === ':-webkit-autofill') {{
        return !!(globalThis.__diting_autofilled && globalThis.__diting_autofilled.has(this));
      }}
      if (s.indexOf(':autofill') !== -1 || s.indexOf(':-webkit-autofill') !== -1) {{
        var isAf = !!(globalThis.__diting_autofilled && globalThis.__diting_autofilled.has(this));
        if (!isAf) return false;
        var stripped = s.replace(/:-webkit-autofill|:autofill/g, '').trim();
        return stripped ? _origMatches.call(this, stripped) : true;
      }}
      return _origMatches.apply(this, arguments);
    }};
  }}

  var form = anchor.form || (typeof anchor.closest === 'function' ? anchor.closest('form') : null);
  var controls = form ? Array.prototype.slice.call(form.querySelectorAll('input')) : [anchor];

  function valueFor(kind) {{
    if (kind === 'number' && card.number != null) return String(card.number);
    if (kind === 'name' && card.name != null) return String(card.name);
    if (kind === 'expiryMonth' && card.expiryMonth != null) return String(card.expiryMonth);
    if (kind === 'expiryYear' && card.expiryYear != null) return String(card.expiryYear);
    if (kind === 'cvc' && card.cvc != null) return String(card.cvc);
    if (kind === 'expiry' && card.expiryMonth != null && card.expiryYear != null) {{
      return String(card.expiryMonth) + '/' + String(card.expiryYear);
    }}
    return null;
  }}

  for (var i = 0; i < controls.length; i++) {{
    var ctrl = controls[i];
    var kind = classify(ctrl);
    if (!kind) continue;
    var val = valueFor(kind);
    if (val === null) continue;
    ctrl.value = val;
    globalThis.__diting_autofilled.add(ctrl);
    var inpEv = new Event('input', {{ bubbles: true, composed: true }});
    if (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.markTrusted === 'function') globalThis.__diting_cdp.markTrusted(inpEv);
    ctrl.dispatchEvent(inpEv);
    var chgEv = new Event('change', {{ bubbles: true, composed: false }});
    if (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.markTrusted === 'function') globalThis.__diting_cdp.markTrusted(chgEv);
    ctrl.dispatchEvent(chgEv);
  }}
}})();"#
    );
    let _ = send_command(&engine, |reply| SessionCommand::EvalPrivileged {
        script,
        timeout_ms: None,
        reply,
    })
    .await;
    Ok(())
}
