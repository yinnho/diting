#!/usr/bin/env python3
"""DOM reaction 行为对照 harness(三次搬家 Phase 0 工件)。

usage: domreaction_diff.py [diting-base-url]   default http://127.0.0.1:18199

同一 probe(domreaction-probe.js)在真 Chrome(已捕获 truth)与 diting 引擎
各跑一次,逐键对照。退出码非零=有 gap。搬迁纪律:truth 不动除非 Chrome 大版本
 bump;engine 输出与 truth 的 gap 清单即 semantic 搬迁的工作量表。

注意:引擎实例需以 --allow-private-network 启动(probe_run.py 要求)。
"""
import json, subprocess, sys, os, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
CH = os.path.join(HERE, "..", "chrome")
PROBE = os.path.join(CH, "domreaction-probe.js")
TRUTH = os.path.join(CH, "domreaction-truth-158.json")
base = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:18199"

out = tempfile.mktemp(suffix=".json")
r = subprocess.run(
    [sys.executable, os.path.join(HERE, "probe_run.py"), "engine", PROBE, out, base],
    capture_output=True, text=True, timeout=120)
if r.returncode != 0:
    sys.exit("engine probe failed: " + (r.stderr or r.stdout)[-400:])

truth = json.load(open(TRUTH))
engine = json.load(open(out))
os.unlink(out)
if "result" in truth: truth = truth["result"]
if "result" in engine: engine = engine["result"]

keys = sorted(set(truth) | set(engine))
match, gaps = [], []
for k in keys:
    t, e = truth.get(k, "#absent"), engine.get(k, "#absent")
    (match if t == e else gaps).append(k if t == e else (k, t, e))

print(f"domreaction contract: {len(match)}/{len(keys)} match")
for k, t, e in gaps:
    print(f"  GAP {k}\n    chrome: {json.dumps(t, ensure_ascii=False)[:130]}\n    engine: {json.dumps(e, ensure_ascii=False)[:130]}")
# 已知gap账本(2026-11-29 首捕)——修复一个删一行,新增gap失败退出
KNOWN = {
    "ce.disconnect-order-subtree",   # innerHTML 创建的 CE disconnect 不fire(scan-driven upgrade flag交互)
    "mo.fragment-insert-records",    # fragment 插入应按调用合并单条,引擎逐节点+幻影条
    "mo.move-records",               # move 应 removal+addition 两条,引擎缺 removal
    "named.multi-id-same",           # 多匹配应返回 HTMLCollection,引擎返回首元素
    "named.multi-name-img",          # 同上
    "named.shadow-excluded",         # shadow 树元素不应进 window 具名,引擎泄漏
}
current = {k for k, _, _ in gaps}
fixed = KNOWN - current
new = current - KNOWN
for k in sorted(fixed):
    print(f"  FIXED-SINCE-LEDGER {k} — 从 KNOWN 账本删除此行")
if new:
    print("  NEW-GAP-ALERT: " + ", ".join(sorted(new)))
    sys.exit(1)
if not gaps:
    print("  zero gaps — contract fully green")
sys.exit(0)
