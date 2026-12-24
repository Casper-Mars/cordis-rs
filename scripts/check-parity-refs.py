#!/usr/bin/env python3
"""账本上游引用核对门：docs/parity.md ↔ pin 住的上游快照。

跑法：python3 scripts/check-parity-refs.py [--snapshot-dir DIR]（或 make check-parity-refs）

核对三件事：
  1. **来源引用可解析**：docs/parity.md 里的 `vendor/<路径>.ts#<符号>` 引用（去重）在 pin 住的上游
     快照里**文件存在**、**符号能找到**。符号按 `.` 切成段（如 `Context.extend` → `Context` /
     `extend`），**每一段**都要在文件里以单词边界出现；缺文件报「文件缺失」，缺符号报「符号找不到」，
     输出都带那条完整引用。
  2. **补丁日志引用可解析**：docs/parity.md 里的 `vendor/README.md#<补丁 ID>`（如 `#P8`）要在上游
     `vendor/README.md` 的本地修改日志里有对应条目。
  3. **补丁 ID 双向对齐**：docs/parity.md §5 的表格首列 ID（B / U / P）与上游 `vendor/README.md` 的
     `**<ID> ·` 条目做**双向**差集：上游有而账本 §5 没有、账本 §5 有而上游没有，两个方向都报。

上游 pin 的**唯一来源**是 docs/parity.md 头部的「上游基线：deepseek-harness `<40 位 commit>`」——
脚本不硬编码第二份 commit，也**不读** .github/dsh-upstream-state.json（每日巡检会把那份 state 推到更新的
上游 commit，拿它当 pin 会让门假红）。账本里解析不到基线声明就报错退出，不静默通过。

上游快照的取法：
  - 设了 CORDIS_DSH_SNAPSHOT_DIR（或 --snapshot-dir）→ 用那个本地快照目录**离线**跑；目录不存在 / 不像
    快照（没有 vendor/README.md）就报错退出，不偷偷改去联网；
  - 没设 → 按 pin 从上游取（raw.githubusercontent.com 上 pin 版本的单个文件，按引用按需取），落
    `$TMPDIR` 的临时目录，跑完清掉。取不到（网络 / 非 404 的 HTTP 错误）→ 红并说清原因，不静默跳过。
  凭据沿用 scripts/check-dsh-upstream.py 的约定：GH_TOKEN / GITHUB_TOKEN 有就带 Bearer，没有就匿名
  （raw 匿名可达）。

运行时对仓库只读：不写仓库内任何文件，缓存只落临时目录，跑完 `git status --short` 必须干净；不依赖 cargo。

退出码：0 = 全部对上；1 = 有未解析引用 / 补丁 ID 有差异 / 账本缺基线声明 / 快照取不到。
"""
import argparse
import os
import re
import shutil
import sys
import tempfile
import time
import urllib.error
import urllib.request

UPSTREAM_REPO = "deepseek-ai/deepseek-harness"
RAW_BASE = "https://raw.githubusercontent.com"

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PARITY = os.path.join(ROOT, "docs", "parity.md")

# 账本头部的基线声明（唯一的 pin 来源）：上游基线：deepseek-harness `<sha>`（排掉表格 / 正文里别的反引号）。
PIN_SHA_RE = re.compile(r"deepseek-harness\s*`([0-9a-fA-F]+)`")

# 来源引用：vendor/<路径>.ts#<符号>（符号可带点，如 Context.extend）。
SRC_REF_RE = re.compile(r"vendor/[A-Za-z0-9_./-]+\.ts#[A-Za-z0-9_.]+")
# 补丁日志引用：vendor/README.md#B1 / #U2 / #P8。
README_REF_RE = re.compile(r"vendor/README\.md#([A-Za-z0-9_]+)")

# 上游 vendor/README.md 的本地修改日志条目：`- **B1 · ...`。
UPSTREAM_LOG_ID_RE = re.compile(r"^\s*-\s*\*\*([BUP]\d+)\s*·", re.M)
# 账本 §5 表格首列：`| B1 | ...`。
PARITY_LOG_ID_RE = re.compile(r"^\|\s*([BUP]\d+)\s*\|", re.M)

TIMEOUT_SECONDS = 30
RETRY_DELAY_SECONDS = 2


def fail(msg):
    print("FAIL  " + msg)
    return 1


def read_text(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return fh.read()


def parse_pin(parity_text):
    """从账本头部（第一个 `## ` 之前）解析上游基线 commit；解析不到 / 不是 40 位完整 commit 就返回 None。"""
    header = parity_text.split("\n## ", 1)[0]
    for line in header.splitlines():
        if "上游基线" not in line:
            continue
        m = PIN_SHA_RE.search(line)
        if not m:
            return None, (
                "docs/parity.md 头部的「上游基线」声明里找不到 deepseek-harness `<commit>`"
                "（当前行：{}）".format(line.strip())
            )
        sha = m.group(1)
        if len(sha) != 40:
            return None, (
                "docs/parity.md 的「上游基线」声明不是 40 位完整 commit（拿到 {!r}），无法按 pin 取上游".format(sha)
            )
        return sha.lower(), None
    return None, "docs/parity.md 头部找不到上游基线声明（形如：上游基线：deepseek-harness `<40 位 commit>`）"


def extract_parity_section(parity_text, heading_prefix):
    """取 `## <heading_prefix>` 到下一个 `## ` 之间的正文；找不到返回 None。"""
    lines = parity_text.splitlines()
    start = None
    for idx, line in enumerate(lines):
        if line.startswith("## " + heading_prefix):
            start = idx + 1
            break
    if start is None:
        return None
    end = len(lines)
    for idx in range(start, len(lines)):
        if lines[idx].startswith("## "):
            end = idx
            break
    return "\n".join(lines[start:end])


class Snapshot:
    """pin 住的上游快照：本地目录（离线）或按需从上游取（落临时缓存目录）。"""

    def __init__(self, local_dir, pin):
        self.local_dir = local_dir
        self.pin = pin
        self.cache_dir = None
        self._memo = {}

    def open(self):
        if self.local_dir:
            readme = os.path.join(self.local_dir, "vendor", "README.md")
            if not os.path.isdir(self.local_dir):
                raise SystemExit("CORDIS_DSH_SNAPSHOT_DIR 指到不存在的目录：{}".format(self.local_dir))
            if not os.path.isfile(readme):
                raise SystemExit(
                    "CORDIS_DSH_SNAPSHOT_DIR 不像 dsh 快照目录（没有 vendor/README.md）：{}".format(self.local_dir)
                )
            print("snapshot: 本地快照目录（离线）{}".format(self.local_dir))
            return
        # 没有本地快照：按 pin 从上游取，缓存落临时目录，退出即清。
        self.cache_dir = tempfile.mkdtemp(prefix="cordis-parity-refs-")
        print("snapshot: 无本地快照，按 pin 从 {} 取（临时目录 {}，退出即清）".format(UPSTREAM_REPO, self.cache_dir))

    def cleanup(self):
        if self.cache_dir and os.path.isdir(self.cache_dir):
            shutil.rmtree(self.cache_dir, ignore_errors=True)

    def read(self, relpath):
        """返回文件文本；快照里没有这个文件返回 None；取不到（非 404 错误）抛 RuntimeError。"""
        if relpath not in self._memo:
            if self.local_dir:
                full = os.path.join(self.local_dir, relpath)
                text = read_text(full) if os.path.isfile(full) else None
            else:
                text = self._fetch(relpath)
            self._memo[relpath] = text
        return self._memo[relpath]

    def _fetch(self, relpath):
        url = "{}/{}/{}/{}".format(RAW_BASE, UPSTREAM_REPO, self.pin, relpath)
        headers = {"User-Agent": "cordis-rs-parity-refs-gate"}
        token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
        if token:
            headers["Authorization"] = "Bearer " + token
        last_err = None
        for attempt in (1, 2):
            try:
                req = urllib.request.Request(url, headers=headers)
                with urllib.request.urlopen(req, timeout=TIMEOUT_SECONDS) as resp:
                    data = resp.read()
                # 落临时缓存目录：缓存一律在临时目录，不碰仓库。
                dst = os.path.join(self.cache_dir, relpath)
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                with open(dst, "wb") as fh:
                    fh.write(data)
                return data.decode("utf-8", "replace")
            except urllib.error.HTTPError as exc:
                if exc.code == 404:
                    return None
                last_err = "HTTP {} for {}".format(exc.code, url)
                if exc.code not in (429, 500, 502, 503, 504):
                    break
            except (urllib.error.URLError, OSError) as exc:
                last_err = "网络错误 for {}: {}".format(url, exc)
            if attempt == 1:
                time.sleep(RETRY_DELAY_SECONDS)
        raise RuntimeError("取上游 pin 快照失败：{}".format(last_err))


def main():
    parser = argparse.ArgumentParser(description="账本上游引用核对门（docs/parity.md ↔ pin 快照）")
    parser.add_argument(
        "--snapshot-dir",
        default=os.environ.get("CORDIS_DSH_SNAPSHOT_DIR") or None,
        help="本地 dsh 快照目录（默认读环境变量 CORDIS_DSH_SNAPSHOT_DIR；都不给就按 pin 从上游取）",
    )
    args = parser.parse_args()

    if not os.path.isfile(PARITY):
        return fail("找不到账本 docs/parity.md（仓库根 {}）".format(ROOT))
    parity = read_text(PARITY)

    pin, pin_err = parse_pin(parity)
    if pin is None:
        return fail(pin_err)
    print("pin: {}（来自 docs/parity.md 的「上游基线」声明）".format(pin))

    section5 = extract_parity_section(parity, "5.")
    if section5 is None:
        return fail("docs/parity.md 里找不到 §5（本地修改日志逐条处置）节，无法核对补丁 ID")

    src_refs = sorted(set(SRC_REF_RE.findall(parity)))
    readme_refs = sorted(set(README_REF_RE.findall(parity)))
    parity_ids = sorted(set(PARITY_LOG_ID_RE.findall(section5)))

    snap = Snapshot(args.snapshot_dir, pin)
    try:
        snap.open()

        # 1. 来源引用：文件存在 + 符号能找到。
        missing_file = []
        missing_symbol = []
        for ref in src_refs:
            path, sym = ref.split("#", 1)
            text = snap.read(path)
            if text is None:
                missing_file.append(ref)
                continue
            segs = [s for s in sym.split(".") if s]
            miss = [s for s in segs if not re.search(r"\b" + re.escape(s) + r"\b", text)]
            if miss:
                missing_symbol.append((ref, miss))

        # 2. 上游 vendor/README.md：补丁日志条目 + 账本里的 README#id 引用。
        readme = snap.read("vendor/README.md")
        if readme is None:
            return fail(
                "pin 快照里缺 vendor/README.md（{} @ {}），补丁日志对不上；是文件缺失还是快照取错了？".format(
                    UPSTREAM_REPO, pin
                )
            )
        upstream_ids = sorted(set(UPSTREAM_LOG_ID_RE.findall(readme)))
        bad_readme_refs = [i for i in readme_refs if i not in upstream_ids]

        # 3. 补丁 ID 双向差集。
        upstream_only = sorted(set(upstream_ids) - set(parity_ids))
        parity_only = sorted(set(parity_ids) - set(upstream_ids))

        unresolved = len(missing_file) + len(missing_symbol)
        print(
            "引用（vendor/**/*.ts#符号，去重）: total={} 未解析={}（文件缺失={} 符号找不到={}）".format(
                len(src_refs), unresolved, len(missing_file), len(missing_symbol)
            )
        )
        print(
            "引用（vendor/README.md#补丁 ID，去重）: total={} 未解析={}".format(
                len(readme_refs), len(bad_readme_refs)
            )
        )
        print(
            "补丁 ID（docs/parity.md §5 ↔ 上游 vendor/README.md）: 账本={} 上游={} 差异={}"
            "（上游有而账本 §5 没有={} 账本 §5 有而上游没有={}）".format(
                len(parity_ids),
                len(upstream_ids),
                len(upstream_only) + len(parity_only),
                len(upstream_only),
                len(parity_only),
            )
        )

        shown = 0
        for ref in missing_file:
            if shown >= 40:
                print("  … 还有 {} 条文件缺失未列出".format(len(missing_file) - shown))
                break
            print("FAIL  未解析引用（文件缺失）: {}".format(ref))
            shown += 1
        shown = 0
        for ref, miss in missing_symbol:
            if shown >= 40:
                print("  … 还有 {} 条符号找不到未列出".format(len(missing_symbol) - shown))
                break
            print("FAIL  未解析引用（符号找不到）: {} （缺符号段：{}）".format(ref, ", ".join(miss)))
            shown += 1
        shown = 0
        for i in bad_readme_refs:
            if shown >= 40:
                print("  … 还有 {} 条补丁 ID 引用未列出".format(len(bad_readme_refs) - shown))
                break
            print("FAIL  未解析引用（补丁 ID 找不到）: vendor/README.md#{}".format(i))
            shown += 1
        for i in upstream_only:
            print("FAIL  补丁 ID 未对齐（上游 vendor/README.md 有而 docs/parity.md §5 没有）: {}".format(i))
        for i in parity_only:
            print("FAIL  补丁 ID 未对齐（docs/parity.md §5 有而上游 vendor/README.md 没有）: {}".format(i))

        if unresolved or bad_readme_refs or upstream_only or parity_only:
            print(
                "FAIL  账本上游引用核对未过：来源引用未解析 {} 条 / README 补丁 ID 引用未解析 {} 条 / "
                "补丁 ID 差异 {} 条".format(unresolved, len(bad_readme_refs), len(upstream_only) + len(parity_only))
            )
            return 1
        print(
            "PASS  账本上游引用核对：去重来源引用 {} 条全部可解析；补丁 ID 两边各 {} 条且无差异".format(
                len(src_refs), len(parity_ids)
            )
        )
        return 0
    except (SystemExit, RuntimeError) as exc:
        print("FAIL  {}".format(exc), file=sys.stderr)
        return 1
    finally:
        snap.cleanup()


if __name__ == "__main__":
    sys.exit(main())
