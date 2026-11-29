#!/usr/bin/env python3
"""script/stylesheet lifecycle 行为对照 harness(三次搬家 Phase 3 工件)。

usage: scriptlife_diff.py [diting-base-url]   default http://127.0.0.1:18199

probe 隔离律:每个场景的记录数组是闭包局部捕获,绝不共享全局——慢速
settle 的事件跨场景泄漏曾制造 4 个假 gap(2026-11-29 首捕教训)。
truth 不动除非 Chrome 大版本 bump。
"""
import json, subprocess, sys, os, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
CH = os.path.join(HERE, "..", "chrome")
PROBE = os.path.join(CH, "scriptlife-probe.js")
TRUTH = os.path.join(CH, "scriptlife-truth-156.json")
base = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:18199"

out = tempfile.mktemp(suffix=".json")
r = subprocess.run(
    [sys.executable, os.path.join(HERE, "probe_run.py"), "engine", PROBE, out, base],
    capture_output=True, text=True, timeout=180)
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

print(f"scriptlife contract: {len(match)}/{len(keys)} match")
for k, t, e in gaps:
    print(f"  GAP {k}\n    chrome: {json.dumps(t, ensure_ascii=False)[:130]}\n    engine: {json.dumps(e, ensure_ascii=False)[:130]}")
# 已知gap账本——修复一个删一行,新增gap失败退出。
# fragment-script-exec 清零(2026-11-29):根因是 fragment/template/shadow
# 全共用 NodeData::Document,连接性判定把离线 fragment 认证为已连接;
# DocumentFragment variant 入树后该探针即绿。
# cs-module-null 清零(2026-11-29):从未存在引擎 gap——纯页面上下文里
# inline/动态 module 执行与 currentScript=null 全与 Chrome 一致。假象根因
# 是 probe_run.py 把探针同时嵌进页面 HTML 又 POST 给 /eval,一探针双执行:
# eval 轮重置预置哨兵,而相同 data: URL 模块因正确的 once-only 语义不重
# 评估,写入"蒸发"。harness 修复(引擎模式不嵌入探针)后合同 27/27。
KNOWN = set()
current = {k for k, _, _ in gaps}
new = current - KNOWN
if new:
    print("  NEW-GAP-ALERT: " + ", ".join(sorted(new)))
    sys.exit(1)
if not gaps:
    print("  zero gaps — contract fully green")
sys.exit(0)
