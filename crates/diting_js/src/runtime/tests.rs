#![allow(clippy::await_holding_lock)] // net tests hold PRIVATE_NET_ENV_LOCK across awaits on purpose — the guard IS the serialization (1f7486c)

// 测试已按域分桶（docs/tests-分桶表-20261113.md，#74）；新测试进对应域桶，hub 只挂声明。
#[cfg(test)]
mod restore_bench;
mod xpath_bench;

#[cfg(test)]
mod bridge;

#[cfg(test)]
mod canvas;

#[cfg(test)]
mod common;

#[cfg(test)]
mod cookies;

#[cfg(test)]
mod crypto;

#[cfg(test)]
mod css;

#[cfg(test)]
mod css_anim;

#[cfg(test)]
mod css_computed;

#[cfg(test)]
mod document;

// DOM 变更 pipeline 行为契约(三次搬家 Phase 0 准绳)——契约按 spec 语义命名,
// 任何实现搬家前后都必须全绿。
#[cfg(test)]
mod dom_contract;

#[cfg(test)]
mod dom_shadow;

#[cfg(test)]
mod dom_tree;

#[cfg(test)]
mod events;

#[cfg(test)]
mod files;

#[cfg(test)]
mod forms;

#[cfg(test)]
mod iframes;

#[cfg(test)]
mod knife_a;

#[cfg(test)]
mod knife_b;

#[cfg(test)]
mod knife_c;

#[cfg(test)]
mod layout_flow;

#[cfg(test)]
mod layout_geometry;

#[cfg(test)]
mod layout_scroll;

#[cfg(test)]
mod location;

#[cfg(test)]
mod media;

#[cfg(test)]
mod mutation;

#[cfg(test)]
mod native_audit_regressions;

#[cfg(test)]
mod net_fetch;

#[cfg(test)]
mod net_policy;

#[cfg(test)]
mod net_xhr;

#[cfg(test)]
mod performance;

#[cfg(test)]
mod remote_object;

#[cfg(test)]
mod round3_wave_q_regressions;

#[cfg(test)]
mod round3_wave_r_regressions;

#[cfg(test)]
mod round3_wave_s_regressions;

#[cfg(test)]
mod round3_wave_t_regressions;

#[cfg(test)]
mod scripts;

#[cfg(test)]
mod stealth_env;

#[cfg(test)]
mod storage;

#[cfg(test)]
mod text;

#[cfg(test)]
mod timers;

#[cfg(test)]
mod webidl_faces;

#[cfg(test)]
mod window;

#[cfg(test)]
mod workers;

#[cfg(test)]
mod workers_threaded;

#[cfg(test)]
mod wpt_p1_fetch_streams;

#[cfg(test)]
mod wpt_phase4;

#[cfg(test)]
mod wpt_phase5;

#[cfg(test)]
mod wpt_phase6;

#[cfg(test)]
mod wpt_phase7a_html;

#[cfg(test)]
mod wpt_phase7b_cssom_obs;

#[cfg(test)]
mod wpt_phase8a_css;

#[cfg(test)]
mod wpt_phase8b_net_streams;

#[cfg(test)]
mod wpt_phase8c_csp_tt;

#[cfg(test)]
mod wpt_phase8d_rt_dom;

#[cfg(test)]
mod wpt_phase9a_css;

#[cfg(test)]
mod wpt_phase9b_scripting_dom;

#[cfg(test)]
mod wpt_phase9c_csp_tt;

#[cfg(test)]
mod wpt_phase9d_net_rt;
