//! Bounded `{{var}}` template substitution and whole-leaf JSON interpolation
//! for flow execution. Enforces both nesting-depth and cumulative expanded-byte
//! ceilings so multiplicative placeholder templates cannot OOM the host.

use serde_json::{Map, Value};

const MAX_FLOW_JSON_DEPTH: usize = 64;
/// Maximum expanded bytes allowed in a single `substitute` or `json_interpolate` call.
pub(super) const MAX_SUBSTITUTE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum aggregate byte budget across all saved `vars` during a single flow run.
pub(super) const MAX_FLOW_VARS_BYTES: usize = 32 * 1024 * 1024;

/// Estimate the approximate serialized byte footprint of `v`, stopping early
/// once `cap` is exceeded so huge graphs do not waste CPU.
pub(super) fn estimate_value_bytes(v: &Value, cap: usize) -> usize {
    let mut total = 0usize;
    let mut stack = vec![v];
    while let Some(cur) = stack.pop() {
        let add = match cur {
            Value::Null => 4,
            Value::Bool(_) => 5,
            Value::Number(_) => 16,
            Value::String(s) => s.len().saturating_add(2),
            Value::Array(a) => {
                for item in a {
                    stack.push(item);
                }
                2
            }
            Value::Object(m) => {
                let mut overhead = 2usize;
                for (k, val) in m {
                    overhead = overhead.saturating_add(k.len().saturating_add(4));
                    stack.push(val);
                }
                overhead
            }
        };
        total = total.saturating_add(add);
        if total > cap {
            return total;
        }
    }
    total
}

fn spend(rem: &mut usize, bytes: usize, ctx: &str) -> Result<(), String> {
    if bytes > *rem {
        Err(format!(
            "{ctx} exceeds maximum expanded size ({MAX_SUBSTITUTE_BYTES} bytes)"
        ))
    } else {
        *rem -= bytes;
        Ok(())
    }
}

/// Dotted-path lookup into the vars map: `{{resp.json.access_token}}` walks
/// object keys (and array indices) so a step can read one field off an
/// earlier step's saved response. Any miss is `None` — the caller reports it
/// as an unknown var, keeping the fail-loudly contract.
pub(super) fn lookup_path<'a>(vars: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    let root = segments.next()?;
    let mut v = vars.get(root)?;
    for seg in segments {
        v = match v {
            Value::Object(m) => m.get(seg)?,
            Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(v)
}

/// Replace `{{name}}` placeholders in string values, recursively through
/// objects and arrays. A placeholder may be the whole string or sit inside
/// surrounding text, and the name may be a dotted path into saved results
/// (see [`lookup_path`]). Unknown names are an error, not empty output — a
/// flow referencing a missing var must fail loudly, at the step that needs it.
///
/// A placeholder that IS the whole string keeps the referenced value's type:
/// `"value": "{{max_tries}}"` splices the number 3, not the string "3" —
/// branch conditions compare values, and a text-forced "3" makes `at_most`
/// error while `equals` silently reads false. Placeholders with text around
/// them stay text semantics (same rule as [`json_interpolate`]).
pub fn substitute(v: &Value, vars: &Map<String, Value>) -> Result<Value, String> {
    let mut rem = MAX_SUBSTITUTE_BYTES;
    substitute_depth(v, vars, 0, &mut rem)
}

fn substitute_depth(
    v: &Value,
    vars: &Map<String, Value>,
    depth: usize,
    rem: &mut usize,
) -> Result<Value, String> {
    if depth >= MAX_FLOW_JSON_DEPTH {
        return Err("flow substitute exceeds maximum nesting depth".into());
    }
    match v {
        Value::String(s) => {
            if let Some(path) = s.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
                let path = path.trim();
                if !path.is_empty() && !path.contains("{{") && !path.contains("}}") {
                    return match lookup_path(vars, path) {
                        Some(val) => {
                            let sz = estimate_value_bytes(val, *rem);
                            spend(rem, sz, "flow substitute")?;
                            Ok(val.clone())
                        }
                        None => Err(format!("unknown var '{path}' — pass it via vars")),
                    };
                }
            }
            let mut out = String::with_capacity(s.len().min(*rem));
            let mut rest: &str = s;
            loop {
                let Some(start) = rest.find("{{") else {
                    spend(rem, rest.len(), "flow substitute")?;
                    out.push_str(rest);
                    break;
                };
                spend(rem, start, "flow substitute")?;
                out.push_str(&rest[..start]);
                let after = &rest[start + 2..];
                let Some(end) = after.find("}}") else {
                    return Err(format!("unterminated placeholder in {s:?}"));
                };
                let name = after[..end].trim();
                let Some(val) = lookup_path(vars, name) else {
                    return Err(format!("unknown var '{name}' — pass it via vars"));
                };
                match val {
                    Value::String(t) => {
                        spend(rem, t.len(), "flow substitute")?;
                        out.push_str(t);
                    }
                    other => {
                        let est = estimate_value_bytes(other, *rem);
                        spend(rem, est, "flow substitute")?;
                        let rendered = other.to_string();
                        if rendered.len() > est {
                            spend(rem, rendered.len() - est, "flow substitute")?;
                        }
                        out.push_str(&rendered);
                    }
                }
                rest = &after[end + 2..];
            }
            Ok(Value::String(out))
        }
        Value::Object(m) => {
            spend(rem, 2, "flow substitute")?;
            let mut out = Map::with_capacity(m.len());
            for (k, val) in m {
                spend(rem, k.len().saturating_add(4), "flow substitute")?;
                out.insert(k.clone(), substitute_depth(val, vars, depth + 1, rem)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(a) => {
            spend(rem, 2, "flow substitute")?;
            a.iter()
                .map(|x| substitute_depth(x, vars, depth + 1, rem))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
        }
        other => {
            spend(rem, 16, "flow substitute")?;
            Ok(other.clone())
        }
    }
}

/// Whole-leaf interpolation for the http step's `json` arg: a string that is
/// EXACTLY `{{path}}` is replaced by the referenced value — objects and
/// arrays embed structurally, strings re-serialize with proper JSON escaping
/// (an HTML article body full of quotes splices in as a legal string
/// literal, where text substitution would corrupt the document). Partial
/// placeholders inside longer strings are deliberately NOT expanded here —
/// compose those in `body`, where plain text semantics are what you want.
/// A whole-leaf placeholder whose path misses is an error, keeping the
/// fail-loudly contract (sending the literal `{{...}}` text instead would
/// be a silent-corruption bug).
pub(super) fn json_interpolate(v: &Value, vars: &Map<String, Value>) -> Result<Value, String> {
    let mut rem = MAX_SUBSTITUTE_BYTES;
    json_interpolate_depth(v, vars, 0, &mut rem)
}

fn json_interpolate_depth(
    v: &Value,
    vars: &Map<String, Value>,
    depth: usize,
    rem: &mut usize,
) -> Result<Value, String> {
    if depth >= MAX_FLOW_JSON_DEPTH {
        return Err("flow json arg exceeds maximum nesting depth".into());
    }
    match v {
        Value::String(s) => {
            if let Some(path) = s.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
                let path = path.trim();
                if let Some(val) = lookup_path(vars, path) {
                    let sz = estimate_value_bytes(val, *rem);
                    spend(rem, sz, "flow json arg")?;
                    return Ok(val.clone());
                }
                // A string like "{{a}} and {{b}}" is not a whole-leaf
                // placeholder (strip leaves "{{" debris inside the path) —
                // leave it alone; only a clean single path errors.
                if !path.is_empty() && !path.contains("{{") && !path.contains("}}") {
                    return Err(format!("unknown var '{path}' in json arg"));
                }
            }
            spend(rem, s.len().saturating_add(2), "flow json arg")?;
            Ok(v.clone())
        }
        Value::Object(m) => {
            spend(rem, 2, "flow json arg")?;
            let mut out = Map::with_capacity(m.len());
            for (k, x) in m {
                spend(rem, k.len().saturating_add(4), "flow json arg")?;
                out.insert(k.clone(), json_interpolate_depth(x, vars, depth + 1, rem)?);
            }
            Ok(Value::Object(out))
        }
        Value::Array(a) => {
            spend(rem, 2, "flow json arg")?;
            a.iter()
                .map(|x| json_interpolate_depth(x, vars, depth + 1, rem))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
        }
        other => {
            spend(rem, 16, "flow json arg")?;
            Ok(other.clone())
        }
    }
}
