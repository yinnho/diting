//! `objectId` as it arrives on the wire — the face's half of the handle
//! contract. The engine mints and holds handles; this module reads
//! Chrome's spellings of them (strict JSON first, then the lenient
//! number reader for what is no JSON at all) and asks the engine about
//! the realm-and-number pair it finds. Nothing here reaches into the
//! page: the engine's own spelling of an id never crosses this boundary.

use crate::session::HandleParts;

/// What Chrome's canonical spelling of a handle is — the strict path
/// accepts a parsed id only when it was spelled exactly this way.
fn chrome_oid(realm: i64, number: i64) -> String {
    format!("{{\"injectedScriptId\":{realm},\"id\":{number}}}")
}

/// The two parts of an id and whether it was the strict spelling.
/// `Err(())` when the id is no id at all. A part reads `None` when it
/// was left empty — `"id":""` — which is a different thing from no part.
fn parts(spelled: &str) -> Result<(Option<i64>, Option<i64>, bool), ()> {
    // Strict first: the whole spelling as one JSON object.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(spelled) {
        let part = |field: &str| match value.get(field) {
            Some(serde_json::Value::String(empty)) if empty.is_empty() => Ok(None),
            Some(other) => other.as_i64().map(Some).ok_or(()),
            None => Err(()),
        };
        if let (Ok(realm), Ok(number)) = (part("injectedScriptId"), part("id")) {
            return Ok((realm, number, true));
        }
    }
    // No strict JSON: Chrome's number reader still takes each part by
    // itself — `"id":""2` reads an empty id, not no id.
    lenient_parts(spelled)
        .map(|(realm, number)| (realm, number, false))
        .ok_or(())
}

/// Maximum byte length of a wire `objectId` accepted before parsing — real
/// Chrome/Diting ids are under ~100 bytes; rejecting huge inputs up front
/// avoids allocating multi-MB JSON parse trees on garbage handles.
pub(super) const MAX_OBJECT_ID_BYTES: usize = 1024;
const MAX_OBJECT_GROUPS: usize = 256;
const MAX_OBJECTS_PER_GROUP: usize = 4096;
const MAX_OBJECT_FRAMES: usize = 4096;

/// A wire id read once into the IR's [`HandleParts`] — for commands that
/// cross the session boundary carrying ids the thread will have to ask
/// the engine about. The spelling itself never leaves the face.
pub(super) fn handle_parts(object_id: &str) -> HandleParts {
    let spelled = object_id.trim_start();
    if spelled.len() > MAX_OBJECT_ID_BYTES {
        return HandleParts::NoId;
    }
    match parts(spelled) {
        Err(()) => HandleParts::NoId,
        Ok((realm, number, strict)) => {
            // The canonical check only matters once the realm matches and
            // the number exists — both decided on the session thread — so
            // it is reported for every strict spelling and ordered there.
            let canonical = match (strict, realm, number) {
                (true, Some(realm), Some(number)) => spelled == chrome_oid(realm, number),
                _ => true,
            };
            HandleParts::Parts {
                realm,
                number,
                canonical,
            }
        }
    }
}

/// The two parts of an id that is no JSON, read the way Chrome's number
/// reader takes them: each part on its own, a part that is no integer
/// making the whole no id, one left empty reading as none. `None` when
/// a part cannot be found at all.
fn lenient_parts(spelled: &str) -> Option<(Option<i64>, Option<i64>)> {
    // What follows the closing brace is no id at all.
    if !spelled.trim_end().ends_with('}') {
        return None;
    }
    fn part(text: &str) -> Option<Result<Option<i64>, ()>> {
        let text = text.trim_start().strip_prefix(':')?.trim_start();
        if let Some(inner) = text.strip_prefix('"') {
            let end = inner.find('"')?;
            return Some(if inner[..end].is_empty() {
                Ok(None)
            } else {
                Err(())
            });
        }
        // Chrome's number reader: a sign and digits — leading blanks
        // and zeroes aside — and the field's own end right after them.
        let bytes = text.as_bytes();
        let mut at = usize::from(matches!(bytes.first(), Some(b'+') | Some(b'-')));
        let digits = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at == digits || !matches!(bytes.get(at), None | Some(b',') | Some(b'}')) {
            return Some(Err(()));
        }
        Some(text[..at].parse::<i64>().map(Some).map_err(|_| ()))
    }
    let realm_at = spelled.find("\"injectedScriptId\"")?;
    let realm = part(&spelled[realm_at + "\"injectedScriptId\"".len()..])?.ok()?;
    let id_at = spelled[realm_at..].find("\"id\"")? + realm_at;
    let number = part(&spelled[id_at + "\"id\"".len()..])?.ok()?;
    Some((realm, number))
}

/// Record optional `objectGroup` / `child_frame` associations for a minted
/// remote object while bounding per-page tracking tables so long-lived CDP
/// sessions cannot grow `object_groups` or `object_frames` without limit.
pub(super) fn record_object_tracking(
    page: &mut super::hub::PageSlot,
    session: &str,
    group: Option<&str>,
    child_frame: Option<&str>,
    world_id: Option<i64>,
    oid: &str,
) {
    if let Some(group) = group {
        let key = format!("{session}:{group}");
        if page.object_groups.contains_key(&key) || page.object_groups.len() < MAX_OBJECT_GROUPS {
            let ids = page.object_groups.entry(key).or_default();
            if ids.len() >= MAX_OBJECTS_PER_GROUP {
                ids.remove(0);
            }
            ids.push(oid.to_string());
        }
    }
    if let Some(fid) = child_frame {
        if page.object_frames.len() >= MAX_OBJECT_FRAMES && !page.object_frames.contains_key(oid) {
            if let Some(victim) = page.object_frames.keys().next().cloned() {
                page.object_frames.remove(&victim);
            }
        }
        page.object_frames.insert(oid.to_string(), fid.to_string());
    }
    if let Some(wid) = world_id {
        if page.object_worlds.len() >= MAX_OBJECT_FRAMES && !page.object_worlds.contains_key(oid) {
            if let Some(victim) = page.object_worlds.keys().next().cloned() {
                page.object_worlds.remove(&victim);
            }
        }
        page.object_worlds.insert(oid.to_string(), wid);
    }
}

/// Record tracking metadata for a `Runtime.evaluate` / `Runtime.callFunctionOn` result.
pub(super) async fn track_result_object(
    hub: &super::SharedHub,
    session: &str,
    params: &serde_json::Value,
    child_frame: Option<&str>,
    iso_wid: Option<i64>,
    value: &serde_json::Value,
    field: &str,
) {
    let Some(oid) = value
        .get(field)
        .and_then(|r| r.get("objectId"))
        .and_then(serde_json::Value::as_str)
    else {
        return;
    };
    let group = params
        .get("objectGroup")
        .and_then(serde_json::Value::as_str);
    if group.is_some() || child_frame.is_some() || iso_wid.is_some() {
        let mut hub = hub.lock().await;
        if let Ok(page) = super::page_of_mut(&mut hub, session) {
            record_object_tracking(page, session, group, child_frame, iso_wid, oid);
        }
    }
}
