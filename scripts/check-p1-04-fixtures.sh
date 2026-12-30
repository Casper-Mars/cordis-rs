#!/usr/bin/env bash
# P1-04 黄金样本门：bash scripts/check-p1-04-fixtures.sh
#
# 判据（技术方案 §9.4「sha 门进 CI」/ §10.2 G8）：按 crates/dsh-core/tests/fixtures/p1-04/manifest.json 核：
#   1. 样本缺失 / 多出：fixtures 目录里除 manifest.json / ts-verdict.json / README.md 之外的每个文件都必须在
#      清单里，清单列的每个文件也都必须在（多带一个文件进来就红）；
#   2. sha256 与字节数与清单不符（样本被静默改写就红 —— 这是「改样本必须重跑 TS 脚本」的唯一机械判据）；
#   3. 后缀与清单的 encoding 不一致（.json ↔ utf8；后缀决定读法，写错就是读法错）；
#   4. ts-verdict.json 缺失 / 覆盖不齐（某份样本没有 verdict）/ 某份的 verdict sha256 与清单不符 /
#      每份的 result 不是 pass；
#   5. verdict 的 result 必须是 pass，样本集合必须与清单一致（manifest ↔ verdict 双向），
#      且 manifest 与 verdict 的 upstream 一致（baseline 相等 + 三个源文件的 (path, sha256) 集合相等）。
#
# 不依赖 cargo、不依赖 node（CI 的 gates job 里与其余门一起跑）；只要 bash + python3 标准库。
# 样本 / 清单 / 判定的生成见 scripts/p1/prompt-golden/（离线，不进 CI）。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

python3 - <<'PY'
import hashlib
import json
import os
import sys

root = os.path.join(os.getcwd(), "crates", "dsh-core", "tests", "fixtures", "p1-04")
fail = 0
passed = 0


def ng(message: str) -> None:
    global fail
    fail += 1
    print("FAIL " + message)


def ok(message: str) -> None:
    global passed
    passed += 1
    print("PASS " + message)


if not os.path.isdir(root):
    print("FAIL 找不到 fixtures 目录：%s" % root)
    sys.exit(1)

manifest_path = os.path.join(root, "manifest.json")
if not os.path.isfile(manifest_path):
    print("FAIL 找不到 manifest.json（样本清单未就位）：%s" % manifest_path)
    sys.exit(1)
with open(manifest_path, "rb") as handle:
    manifest = json.load(handle)

if manifest.get("schema") != "p1-04-fixtures-v1":
    ng("manifest.json 的 schema 不是 p1-04-fixtures-v1：%r" % (manifest.get("schema"),))
upstream = manifest.get("upstream")
if not isinstance(upstream, dict) or not isinstance(upstream.get("sources"), list) or not upstream.get("sources"):
    ng("manifest.json 缺 upstream.sources（pin 的三个源文件 sha 没记）")
elif not isinstance(upstream.get("baseline"), str) or len(upstream.get("baseline")) != 40:
    ng("manifest.json 的 upstream.baseline 不是 40 位 commit：%r" % (upstream.get("baseline"),))
elif len(upstream.get("sources")) != 3:
    ng("manifest.json 的 upstream.sources 不是 3 个源文件：%d" % len(upstream.get("sources")))


def source_set(block):
    items = block.get("sources") if isinstance(block, dict) else None
    out = set()
    for item in items or []:
        if isinstance(item, dict):
            out.add((item.get("path"), item.get("sha256")))
    return out

samples = manifest.get("samples")
if not isinstance(samples, list) or not samples:
    print("FAIL manifest.json 里 samples 为空或不是数组")
    sys.exit(1)
listed = {}
for sample in samples:
    rel = sample.get("path")
    name = sample.get("name")
    if not rel or not name:
        ng("manifest.json 有一条样本缺 name / path：%r" % (sample,))
        continue
    if rel in listed:
        ng("manifest.json 里样本路径重复：%s" % rel)
    if not isinstance(sample.get("function"), str) or not sample.get("function"):
        ng("manifest.json 的 %s 缺 function 字段" % name)
    listed[rel] = sample

# 盘上的样本文件（清单 / 判定 / README 不算样本）。
disk = set()
for dirpath, _dirnames, filenames in os.walk(root):
    for filename in filenames:
        rel = os.path.relpath(os.path.join(dirpath, filename), root).replace(os.sep, "/")
        if rel in ("manifest.json", "ts-verdict.json", "README.md"):
            continue
        disk.add(rel)

for rel in sorted(set(listed) - disk):
    ng("样本缺失：%s（manifest 列了但盘上没有）" % rel)
for rel in sorted(disk - set(listed)):
    ng("样本多出：%s（盘上有但 manifest 没列）" % rel)

verdict_rel = manifest.get("verdict") or "ts-verdict.json"
verdict_path = os.path.join(root, verdict_rel)
verdict = None
if not os.path.isfile(verdict_path):
    ng("ts-verdict.json 缺失：%s（%d 份样本都要有 TS 判官的重跑判定；没跑过 TS 就不许写这份文件）" % (verdict_path, len(listed)))
else:
    with open(verdict_path, "rb") as handle:
        verdict = json.load(handle)
    if verdict.get("schema") != "p1-04-ts-verdict-v1":
        ng("ts-verdict.json 的 schema 不是 p1-04-ts-verdict-v1：%r" % (verdict.get("schema"),))
    if verdict.get("result") != "pass":
        ng("ts-verdict.json 的 result 不是 pass：%r" % (verdict.get("result"),))
    # 判官与清单必须对同一批上游文件负责：baseline 相等 + 三源 (path, sha256) 集合相等。
    verdict_upstream = verdict.get("upstream")
    if not isinstance(verdict_upstream, dict):
        ng("ts-verdict.json 缺 upstream 对象（baseline 与三个源文件 sha 没记）")
    else:
        if verdict_upstream.get("baseline") != upstream.get("baseline"):
            ng(
                "ts-verdict.json 的 upstream.baseline %r ≠ manifest.json 的 %r（两边不是同一个 pin）"
                % (verdict_upstream.get("baseline"), upstream.get("baseline"))
            )
        m_sources = source_set(upstream)
        v_sources = source_set(verdict_upstream)
        if v_sources != m_sources:
            ng(
                "ts-verdict.json 的 upstream.sources 与 manifest.json 不一致：缺 %r / 多 %r"
                % (sorted(m_sources - v_sources), sorted(v_sources - m_sources))
            )

results = {}
if isinstance(verdict, dict) and isinstance(verdict.get("samples"), dict):
    results = verdict["samples"]
elif verdict is not None:
    ng("ts-verdict.json 缺 samples 对象")

if verdict is not None:
    want_names = {sample.get("name") for sample in listed.values()}
    got_names = set(results)
    for name in sorted(want_names - got_names):
        ng("ts-verdict.json 缺 %s 的判官条目（该样本没有 verdict）" % name)
    for name in sorted(got_names - want_names):
        ng("ts-verdict.json 多出 %s 的判官条目（manifest 里没有这份样本）" % name)
    if len(results) != len(listed):
        ng("ts-verdict.json 的样本条数 %d ≠ 清单 %d（样本集合必须与清单一致）" % (len(results), len(listed)))

for rel, sample in sorted(listed.items()):
    name = sample.get("name")
    if rel not in disk:
        continue
    with open(os.path.join(root, rel), "rb") as handle:
        data = handle.read()
    sha = hashlib.sha256(data).hexdigest()
    before = fail
    if sha != sample.get("sha256"):
        ng("%s（%s）的 sha256 与清单不符：盘上 %s ≠ 清单 %s" % (name, rel, sha, sample.get("sha256")))
    if len(data) != sample.get("bytes"):
        ng("%s（%s）的字节数与清单不符：盘上 %d ≠ 清单 %r" % (name, rel, len(data), sample.get("bytes")))
    is_json = rel.endswith(".json")
    if is_json != (sample.get("encoding") == "utf8"):
        ng("%s（%s）的后缀与清单 encoding=%r 不一致（.json ↔ utf8，后缀决定读法）" % (name, rel, sample.get("encoding")))
    if verdict is not None:
        entry = results.get(name)
        if not isinstance(entry, dict):
            ng("%s：ts-verdict.json 没有它的判官条目" % name)
            continue
        if entry.get("sha256") != sample.get("sha256"):
            ng("%s：verdict 的 sha256 与清单不符：%r ≠ %r" % (name, entry.get("sha256"), sample.get("sha256")))
        if entry.get("result") != "pass":
            ng("%s：TS 判官没有跑过 / 没过这份样本（result=%r）" % (name, entry.get("result")))
        if entry.get("bytes") != sample.get("bytes"):
            ng("%s：verdict 的字节数 %r ≠ 清单 %r" % (name, entry.get("bytes"), sample.get("bytes")))
    if fail == before:
        ok("%s（%s）：sha256 / bytes / encoding / verdict 与清单一致" % (name, rel))

print()
print("# 结果：样本 %d / PASS %d / FAIL %d" % (len(listed), passed, fail))
if fail != 0:
    print("check-p1-04-fixtures 失败：%d 项" % fail)
    sys.exit(1)
print("P1-04 黄金样本：%d 份 / 缺项 0 / sha 与 verdict 全对" % len(listed))
print("check-p1-04-fixtures 通过")
PY
