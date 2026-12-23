//! Cross-Isolate `MessagePort` and `BroadcastChannel` bridging for multi-Isolate
//! Web Workers (`v0.15.0`).
//!
//! Operates entirely on runtime V8 private keys + [`crate::worker_bridge::RealmBridgeState`]
//! so zero V8 snapshot `external_refs()` or baked patch-slot layouts change.

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_obj, priv_get_map, priv_set, prop_i32, set_prop_i32,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use v8::Local;

use crate::webidl::fetch::blob_form::get_prop;
use crate::worker_bridge::{
    with_realm_bridge, BroadcastPacket, CrossThreadPortEndpoint, CrossThreadPortPacket,
};
use crate::worker_wire::{deserialize_wire_value, serialize_wire_value, WirePayload};

fn port_bridge_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:mp_bridge_id",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn port_bridge_id_of(
    scope: &mut v8::PinScope<'_, '_>,
    port: Local<'_, v8::Object>,
) -> Option<u64> {
    let pk = port_bridge_priv_key(scope);
    if port.has_private(scope, pk) != Some(true) {
        return None;
    }
    port.get_private(scope, pk)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n as u64)
}

fn ensure_remote_ports_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) = priv_get_map(scope, global, b"diting#g:remotePorts") {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, global, b"diting#g:remotePorts", m.into());
    m
}

pub(crate) fn attach_endpoint_to_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    ep: Arc<CrossThreadPortEndpoint>,
) -> Option<u64> {
    let id = with_realm_bridge(scope, |bridge| bridge.register_remote_port(ep)).flatten()?;
    let pk = port_bridge_priv_key(scope);
    let id_v = v8::Number::new(scope, id as f64);
    let _ = port.set_private(scope, pk, id_v.into());
    let map = ensure_remote_ports_map(scope, global);
    let _ = map.set(scope, id_v.into(), port.into());
    Some(id)
}

fn detach_endpoint_from_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) -> Option<Arc<CrossThreadPortEndpoint>> {
    let id = port_bridge_id_of(scope, port)?;
    let pk = port_bridge_priv_key(scope);
    let _ = port.delete_private(scope, pk);
    if let Some(map) = priv_get_map(scope, global, b"diting#g:remotePorts") {
        let id_v = v8::Number::new(scope, id as f64);
        let _ = map.delete(scope, id_v.into());
    }
    with_realm_bridge(scope, |bridge| bridge.take_remote_port(id)).flatten()
}

fn drain_local_queued_messages(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) -> Vec<WirePayload> {
    let mut out = Vec::new();
    if let Some(old_q) = idx_arr(scope, rec, 6) {
        for i in 0..old_q.length() {
            if let Some(item) = old_q.get_index(scope, i) {
                let (d, p_opt) = if let Some(pair) = as_arr(item) {
                    (
                        pair.get_index(scope, 0)
                            .unwrap_or_else(|| v8::undefined(scope).into()),
                        pair.get_index(scope, 1).filter(|v| v.is_array()),
                    )
                } else {
                    (item, None)
                };
                if let Some(w) = serialize_wire_value(scope, global, d, p_opt, true, &[]) {
                    out.push(w);
                }
            }
        }
    }
    if let Some(old_pend) = idx_arr(scope, rec, 7) {
        for i in 0..old_pend.length() {
            if let Some(entry) = idx_obj(scope, old_pend, i) {
                let g = prop_i32(scope, entry, "gen").unwrap_or(0) + 1;
                set_prop_i32(scope, entry, "gen", g);
                let d =
                    get_prop(scope, entry, "data").unwrap_or_else(|| v8::undefined(scope).into());
                let p_opt = get_prop(scope, entry, "ports").filter(|v| v.is_array());
                if let Some(w) = serialize_wire_value(scope, global, d, p_opt, true, &[]) {
                    out.push(w);
                }
            }
        }
        set_prop_i32(scope, old_pend.into(), "length", 0);
    }
    out
}

fn neuter_port_record(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Array>) {
    let nv = v8::null(scope);
    let tv = v8::Boolean::new(scope, true);
    let empty_q = v8::Array::new(scope, 0);
    rec.set_index(scope, 3, nv.into());
    rec.set_index(scope, 5, tv.into());
    rec.set_index(scope, 6, empty_q.into());
    rec.set_index(scope, 11, tv.into());
}

/// Convert each transferred `MessagePort` on the sender Isolate into a
/// [`CrossThreadPortEndpoint`] ready to materialize on the destination Isolate.
pub(crate) fn bridge_ports_for_cross_thread_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ports: &[Local<'s, v8::Object>],
) -> Option<Vec<Arc<CrossThreadPortEndpoint>>> {
    if ports.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity(ports.len());
    for &port in ports {
        let rec = crate::webidl::streams::message_port::mp_rec_for_port(scope, global, port)?;
        let queued = drain_local_queued_messages(scope, global, rec);

        // Case B: Port already backed by a cross-thread endpoint (re-transfer or
        // second end of a simultaneous `[port1, port2]` transfer).
        if let Some(existing_ep) = detach_endpoint_from_port(scope, global, port) {
            if let Ok(mut iq) = existing_ep.initial_queue.lock() {
                let mut iq_bytes: usize = iq
                    .iter()
                    .fold(0usize, |acc, p| acc.saturating_add(p.approx_bytes()));
                for m in queued {
                    let mb = m.approx_bytes();
                    if iq.len() < crate::worker_bridge::MAX_INITIAL_PORT_QUEUE
                        && iq_bytes.saturating_add(mb) <= crate::worker_bridge::MAX_CHANNEL_BYTES
                    {
                        iq_bytes = iq_bytes.saturating_add(mb);
                        iq.push(m);
                    }
                }
                for pkt in existing_ep.drain_packets() {
                    match pkt {
                        CrossThreadPortPacket::Message(m) => {
                            let mb = m.approx_bytes();
                            if iq.len() < crate::worker_bridge::MAX_INITIAL_PORT_QUEUE
                                && iq_bytes.saturating_add(mb)
                                    <= crate::worker_bridge::MAX_CHANNEL_BYTES
                            {
                                iq_bytes = iq_bytes.saturating_add(mb);
                                iq.push(m);
                            }
                        }
                        CrossThreadPortPacket::Close => {
                            existing_ep.peer_closed.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
            neuter_port_record(scope, rec);
            crate::webidl::streams::message_port::mp_unregister_port(scope, global, port);
            out.push(existing_ep);
            continue;
        }

        // Case A: Port currently entangled locally (or already closed/unentangled).
        let (local_peer_ep, transferred_ep) = CrossThreadPortEndpoint::new_entangled_pair();
        if !queued.is_empty() {
            if let Ok(mut iq) = transferred_ep.initial_queue.lock() {
                let mut iq_bytes = 0usize;
                for m in queued
                    .into_iter()
                    .take(crate::worker_bridge::MAX_INITIAL_PORT_QUEUE)
                {
                    let mb = m.approx_bytes();
                    if iq_bytes.saturating_add(mb) <= crate::worker_bridge::MAX_CHANNEL_BYTES {
                        iq_bytes = iq_bytes.saturating_add(mb);
                        iq.push(m);
                    }
                }
            }
        }
        let local_peer = idx_obj(scope, rec, 3);
        neuter_port_record(scope, rec);
        crate::webidl::streams::message_port::mp_unregister_port(scope, global, port);

        if let Some(peer) = local_peer {
            if let Some(peer_rec) =
                crate::webidl::streams::message_port::mp_rec_for_port(scope, global, peer)
            {
                let nv = v8::null(scope);
                peer_rec.set_index(scope, 3, nv.into());
                let peer_is_closed = idx_bool(scope, peer_rec, 5);
                if peer_is_closed {
                    transferred_ep.peer_closed.store(true, Ordering::SeqCst);
                } else {
                    let _ = attach_endpoint_to_port(scope, global, peer, local_peer_ep);
                }
            }
        } else {
            transferred_ep.peer_closed.store(true, Ordering::SeqCst);
        }
        out.push(transferred_ep);
    }
    Some(out)
}

/// Materialize a [`CrossThreadPortEndpoint`] as a real `MessagePort` inside the
/// receiving Isolate, preserving any pre-transfer unstarted message queue.
pub(crate) fn materialize_cross_thread_port<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ep: Arc<CrossThreadPortEndpoint>,
) -> Option<Local<'s, v8::Object>> {
    let port = crate::webidl::streams::message_port::mp_mint_fresh_port(scope, global)?;
    let rec = crate::webidl::streams::message_port::mp_rec_for_port(scope, global, port)?;
    let _ = attach_endpoint_to_port(scope, global, port, ep.clone());

    let pre_queued: Vec<WirePayload> = match ep.initial_queue.lock() {
        Ok(mut g) => std::mem::take(&mut *g),
        Err(_) => Vec::new(),
    };
    for wp in pre_queued {
        if let Some((data, ports_arr)) = deserialize_wire_value(scope, global, wp) {
            crate::webidl::streams::message_port::mp_enqueue_on_port(
                scope,
                global,
                port,
                rec,
                data,
                ports_arr.into(),
            );
        } else {
            crate::webidl::streams::message_port::mp_enqueue_error_on_port(
                scope, global, port, rec,
            );
        }
    }
    Some(port)
}

pub(crate) fn try_remote_port_post_message<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    data_arg: Local<'s, v8::Value>,
    tx_opt: Option<Local<'s, v8::Value>>,
) -> bool {
    let Some(id) = port_bridge_id_of(scope, port) else {
        return false;
    };
    let Some(payload) = serialize_wire_value(scope, global, data_arg, tx_opt, true, &[port]) else {
        return true;
    };
    let is_closed = idx_bool(scope, rec, 5);
    if !is_closed {
        if let Some(ep) = with_realm_bridge(scope, |b| b.get_remote_port(id)).flatten() {
            let _ = ep.send_message(payload);
        }
    }
    true
}

pub(crate) fn notify_remote_port_close(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) {
    if let Some(ep) = detach_endpoint_from_port(scope, global, port) {
        ep.send_close();
    }
}

/// Drain all pending packets on cross-thread `MessagePort` endpoints attached
/// to this Isolate. Returns the number of packets processed.
pub fn poll_remote_ports(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> usize {
    let endpoints = with_realm_bridge(scope, |b| b.snapshot_remote_ports()).unwrap_or_default();
    if endpoints.is_empty() {
        return 0;
    }
    let mut ready: Vec<(u64, CrossThreadPortPacket)> = Vec::new();
    for (id, ep) in endpoints {
        for pkt in ep.drain_packets() {
            ready.push((id, pkt));
        }
    }
    if ready.is_empty() {
        return 0;
    }
    let Some(map) = priv_get_map(scope, global, b"diting#g:remotePorts") else {
        return 0;
    };
    let mut processed = 0usize;
    for (id, pkt) in ready {
        let id_v = v8::Number::new(scope, id as f64);
        let Some(port) = map
            .get(scope, id_v.into())
            .filter(|v| v.is_object())
            .and_then(as_obj)
        else {
            continue;
        };
        let Some(rec) = crate::webidl::streams::message_port::mp_rec_for_port(scope, global, port)
        else {
            continue;
        };
        processed += 1;
        match pkt {
            CrossThreadPortPacket::Message(payload) => {
                if let Some((data, ports_arr)) = deserialize_wire_value(scope, global, payload) {
                    crate::webidl::streams::message_port::mp_enqueue_on_port(
                        scope,
                        global,
                        port,
                        rec,
                        data,
                        ports_arr.into(),
                    );
                } else {
                    crate::webidl::streams::message_port::mp_enqueue_error_on_port(
                        scope, global, port, rec,
                    );
                }
            }
            CrossThreadPortPacket::Close => {
                let _ = detach_endpoint_from_port(scope, global, port);
                crate::webidl::streams::message_port::mp_schedule_remote_close_event(
                    scope, global, port, rec,
                );
            }
        }
    }
    processed
}

// ============================================================================
// Cross-Isolate BroadcastChannel Helpers
// ============================================================================

pub(crate) fn on_bc_open(scope: &v8::PinScope<'_, '_>, bucket_key: &str) {
    let _ = with_realm_bridge(scope, |b| {
        b.origin_ctx
            .broadcast
            .subscribe_bucket(b.broadcast_ep.realm_id, bucket_key);
    });
}

pub(crate) fn on_bc_close(scope: &v8::PinScope<'_, '_>, bucket_key: &str) {
    let _ = with_realm_bridge(scope, |b| {
        b.origin_ctx
            .broadcast
            .unsubscribe_bucket(b.broadcast_ep.realm_id, bucket_key);
    });
}

pub(crate) fn on_bc_post<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bucket_key: &str,
    sender_origin: &str,
    validated_clone: Local<'s, v8::Value>,
) {
    let has_remote = with_realm_bridge(scope, |b| {
        b.origin_ctx
            .broadcast
            .has_remote_subscribers(b.broadcast_ep.realm_id, bucket_key)
    })
    .unwrap_or(false);
    if !has_remote {
        return;
    }
    let Some(payload) = serialize_wire_value(scope, global, validated_clone, None, false, &[])
    else {
        return;
    };
    let _ = with_realm_bridge(scope, |b| {
        b.origin_ctx.broadcast.publish(
            b.broadcast_ep.realm_id,
            bucket_key,
            sender_origin,
            &payload,
        );
    });
}

/// Drain incoming cross-Isolate `BroadcastChannel` messages on this Isolate.
pub fn poll_remote_broadcasts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> usize {
    let packets: Vec<BroadcastPacket> =
        with_realm_bridge(scope, |b| b.broadcast_ep.drain_packets()).unwrap_or_default();
    if packets.is_empty() {
        return 0;
    }
    let count = packets.len();
    for pkt in packets {
        if let Some((val, _)) = deserialize_wire_value(scope, global, pkt.payload) {
            crate::webidl::streams::broadcast_channel::deliver_remote_broadcast_to_realm(
                scope,
                global,
                &pkt.bucket_key,
                &pkt.sender_origin,
                val,
            );
        } else {
            crate::webidl::streams::broadcast_channel::deliver_remote_broadcast_error_to_realm(
                scope,
                global,
                &pkt.bucket_key,
                &pkt.sender_origin,
            );
        }
    }
    count
}
