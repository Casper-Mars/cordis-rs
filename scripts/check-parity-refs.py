#!/usr/bin/env python3
"""账本上游引用核对门：docs/parity.md ↔ pin 住的上游快照。

跑法：python3 scripts/check-parity-refs.py [--snapshot-dir DIR]（或 make check-parity-refs）

核对四件事：
  1. **来源引用可解析**：docs/parity.md 里的「vendor/<路径>.ts#<符号>」引用（去重）在 pin 住的上游
     快照里**文件存在**、**符号能找到**。缺文件报「文件缺失」、缺符号报「符号找不到」，输出都带那条
     完整引用。
  2. **补丁日志引用可解析**：docs/parity.md 里的「vendor/README.md#<补丁 ID>」（如 #P8）要在上游
     vendor/README.md 的本地修改日志里有对应条目。
  3. **补丁 ID 双向对齐**：docs/parity.md §5 的表格首列 ID（B / U / P）与上游 vendor/README.md 的
     「**<ID> ·」条目做**双向**差集：上游有而账本 §5 没有、账本 §5 有而上游没有，两个方向都报。
  4. **期望条数硬断言**：四个集合的条数必须等于脚本顶部常数 EXPECTED_SRC_REFS（来源引用，当前 170）/
     EXPECTED_README_REFS（账本里的 vendor/README.md#<补丁 ID> 引用，当前 29）/
     EXPECTED_PARITY_PATCH_IDS（账本 §5 补丁 ID，当前 30）/ EXPECTED_UPSTREAM_PATCH_IDS（上游补丁 ID，
     当前 30）—— 集合为空或条数偏离都判红（「FAIL 期望条数不符：…」，exit 1），不许 PASS。这四个常数是
     这组数字在仓内的**唯一判据**：本 docstring / AGENTS.md / Makefile 注释里的数字以常数为准；账本增删
     引用或加减补丁时要同步改常数（与 scripts/check-wasm-parity-items.sh 的 17 行硬断言同口径）。

符号匹配口径与局限（这是词法匹配，不是符号解析，别当类型检查用）：
  - 符号按 `.` 切段（Context.extend → Context / extend），**段级词法匹配**：每一段都要在**剥掉
    // 行注释与 /* */ 块注释之后**的 TS 源码里以单词边界出现 —— 注释里提到的词不算命中。
  - **不**要求带点引用的第 2 段起是 .member 形态：TS 类里成员多是 waterfall( 这种不带点的定义，
    硬要求 .member 会把合法引用误红（当前 170 条里有一批就是这样，如 EventsService.waterfall /
    Fiber.update / Loader.locate）。
  - **局限**：成员改名后旧词若仍在同一文件别处（别的类 / 字符串 / 导出名）出现，会漏报；只验每个段
    在文件里出现，不验 b 真挂在 a 上（a.b 不做成员关系解析）。更严的判定（AST / 类型信息）不在本门里做。
  - 剥注释是**简化的 TS 词法**：字符串（' " 反引号）与 // /* */ 按文本识别，**不识别正则字面量**——
    正则里的 /* 仍可能被当成块注释开头（例如 /[/*]/ 这种写法），把后面一段源码吞掉。单引号 / 双引号
    的开引号收紧为「同一行内能找到未转义的闭合引号」才算字符串（模板反引号允许跨行），这样正则里一个
    游离引号（如 /'/）不会把后面的代码全吞成字符串、让注释剥离失效。当前快照（pin d87fa15）的 26 个
    被引用文件实测不受影响（170 条引用剥注释后仍 0 未解析）。

上游 pin 的**唯一来源**是 docs/parity.md 头部的「上游基线：deepseek-harness <40 位 commit>」（commit 用
反引号包住）—— 脚本不硬编码第二份 commit，也**不读** .github/dsh-upstream-state.json（每日巡检会把那份
state 推到更新的上游 commit，拿它当 pin 会让门假红）。账本里解析不到基线声明 / 不是 40 位完整 commit 就
报错退出，不静默通过。

上游快照的取法：
  - 设了 CORDIS_DSH_SNAPSHOT_DIR（或 --snapshot-dir）→ 用那个本地快照目录**离线**跑：
    · 目录不存在 / 不像快照（没有 vendor/README.md）→ 报错退出，不偷偷改去联网；
    · 目录是独立 git checkout（目录本身就是仓库根，git -C <dir> rev-parse --show-toplevel == 目录）→
      HEAD 必须等于账本 pin，不一致就红并写明两个 commit；
    · 不是独立 git checkout（不是 git 目录 / 只是别的仓库里的子目录）→ 打印一条「本地快照未校验 pin
      （CI 以 pin 为准）」提示，不误红。
  - 没设 → 按 pin 从上游取（raw.githubusercontent.com 上 pin 版本的单个文件，按引用按需取，落 $TMPDIR
    的临时目录，跑完清掉）。**开跑先探 vendor/README.md（一个已知存在的文件）**：连它都 404 就报
    「pin 快照取不到（pin 错或上游不可达）」并 exit 1，不刷一串「文件缺失」；探针过了之后再 404 的单个
    文件才算「文件缺失」。非 404 的网络 / HTTP 错误同样红并说清原因，不静默跳过。
  凭据沿用 scripts/check-dsh-upstream.py 的约定：GH_TOKEN / GITHUB_TOKEN 有就带 Bearer，没有就匿名
  （raw 匿名可达）。

引用路径安全：含 .. 段 / 绝对路径 / 反斜杠 / 空段的引用直接判红（「FAIL 非法引用路径…」），不读也不发
请求；本地模式与临时缓存另外断言解析后的真实路径仍落在快照 / 缓存目录内 —— 不许越出目录。

运行时对仓库只读：不写仓库内任何文件，缓存只落临时目录，跑完 git status --short 必须干净；不依赖 cargo。

退出码：0 = 全部对上；1 = 有未解析引用 / 补丁 ID 有差异 / 期望条数不符 / 非法引用路径 / 账本缺基线声明 /
快照取不到或与 pin 不一致。
"""
import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

UPSTREAM_REPO = "deepseek-ai/deepseek-harness"
RAW_BASE = "https://raw.githubusercontent.com"

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PARITY = os.path.join(ROOT, "docs", "parity.md")

# 期望条数硬断言：这组数字在仓内的唯一判据（本 docstring / AGENTS.md / Makefile 注释都以这里为准）。
# 账本增删引用、加减补丁时必须同步改这三项（与 scripts/check-wasm-parity-items.sh 的 17 行硬断言同口径）：
# 条数不符 / 集合为空 → 「FAIL 期望条数不符：…」并 exit 1，不许 PASS。
EXPECTED_SRC_REFS = 170  # docs/parity.md 的 vendor/<路径>.ts#<符号> 引用（去重）
EXPECTED_README_REFS = 29  # docs/parity.md 的 vendor/README.md#<补丁 ID> 引用（去重）
EXPECTED_PARITY_PATCH_IDS = 30  # docs/parity.md §5 表格首列的补丁 ID（B / U / P）
EXPECTED_UPSTREAM_PATCH_IDS = 30  # 上游 vendor/README.md 本地修改日志的补丁 ID

BT = chr(96)  # 反引号
BACKSLASH = chr(92)
NL = chr(10)

# 账本头部的基线声明（唯一的 pin 来源）：上游基线：deepseek-harness <反引号><sha><反引号>。
PIN_SHA_RE = re.compile(r"deepseek-harness\s*" + BT + r"([0-9a-fA-F]+)" + BT)

# 来源引用：vendor/<路径>.ts#<符号>（符号可带点，如 Context.extend）。
SRC_REF_RE = re.compile(r"vendor/[A-Za-z0-9_./-]+\.ts#[A-Za-z0-9_.]+")
# 补丁日志引用：vendor/README.md#B1 / #U2 / #P8。
README_REF_RE = re.compile(r"vendor/README\.md#([A-Za-z0-9_]+)")

# 上游 vendor/README.md 的本地修改日志条目：- **B1 · ...
UPSTREAM_LOG_ID_RE = re.compile(r"^\s*-\s*\*\*([BUP]\d+)\s*·", re.M)
# 账本 §5 表格首列：| B1 | ...
PARITY_LOG_ID_RE = re.compile(r"^\|\s*([BUP]\d+)\s*\|", re.M)

TIMEOUT_SECONDS = 30
RETRY_DELAY_SECONDS = 2
GIT_TIMEOUT_SECONDS = 15


def fail(msg):
    print("FAIL  " + msg)
    return 1


def read_text(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return fh.read()


def path_is_safe(relpath):
    """引用路径必须相对、不含 .. 段 / 空段 / 反斜杠（不许越出快照或临时缓存目录）。"""
    if not relpath or relpath.startswith("/") or BACKSLASH in relpath:
        return False
    return all(part not in ("", ".", "..") for part in relpath.split("/"))


def _quote_closes_on_line(src, start, quote):
    """单 / 双引号的开引号只有在本行内能找到未转义的闭合引号时才算字符串开头。

    正则字面量里一个游离引号（如 /'/）若被当成字符串开头，会把后面整段源码吞成「字符串」、让 //
    与 /* */ 的剥离失效（注释里的词又变成命中）。收紧到「同行闭合」后这种引号按普通字符处理；模板
    反引号允许跨行，不走这条规则（见 strip_ts_comments）。
    """
    i = start + 1
    n = len(src)
    while i < n:
        ch = src[i]
        if ch == NL:
            return False
        if ch == BACKSLASH:
            if i + 1 < n and src[i + 1] == NL:
                return False
            i += 2
            continue
        if ch == quote:
            return True
        i += 1
    return False


def strip_ts_comments(src):
    """剥掉 TS 源码里的 // 行注释与 /* */ 块注释（保留字符串字面量里的内容），返回剥完的文本。

    注释里出现的词不算符号命中（见模块 docstring 的匹配口径）。字符串里的 // 与 /* 不当注释；块注释
    保留换行、其余字符换成空格，行注释整段去掉。' 与 " 要求同行内能找到闭合引号才算字符串（模板反引号
    可跨行）；不识别正则字面量，局限见模块 docstring。
    """
    out = []
    i = 0
    n = len(src)
    quote = None
    while i < n:
        ch = src[i]
        if quote:
            out.append(ch)
            if ch == BACKSLASH and i + 1 < n:
                out.append(src[i + 1])
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch in ("'", '"', BT):
            if ch == BT or _quote_closes_on_line(src, i, ch):
                quote = ch
            out.append(ch)
            i += 1
            continue
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            j = src.find(NL, i)
            if j == -1:
                j = n
            i = j
            continue
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            j = src.find("*/", i + 2)
            j = n if j == -1 else j + 2
            out.append("".join(NL if c == NL else " " for c in src[i:j]))
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def parse_pin(parity_text):
    """从账本头部（第一个 ## 之前）解析上游基线 commit；解析不到 / 不是 40 位完整 commit 就返回 None。"""
    header = parity_text.split("\n## ", 1)[0]
    for line in header.splitlines():
        if "上游基线" not in line:
            continue
        m = PIN_SHA_RE.search(line)
        if not m:
            return None, (
                "docs/parity.md 头部的「上游基线」声明里找不到 deepseek-harness 的 commit"
                "（当前行：{}）".format(line.strip())
            )
        sha = m.group(1)
        if len(sha) != 40:
            return None, (
                "docs/parity.md 的「上游基线」声明不是 40 位完整 commit（拿到 {!r}），无法按 pin 取上游".format(sha)
            )
        return sha.lower(), None
    return None, "docs/parity.md 头部找不到上游基线声明（形如：上游基线：deepseek-harness 加反引号的 40 位 commit）"


def extract_parity_section(parity_text, heading_prefix):
    """取 ## <heading_prefix> 到下一个 ## 之间的正文；找不到返回 None。"""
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


def local_snapshot_head(local_dir):
    """本地快照是独立 git checkout（目录本身就是仓库根）时返回 HEAD（小写 40 位 sha）。

    不是 git 目录 / 只是别的仓库里的一个子目录 / 没装 git → None（不当 git checkout 校验，只打提示）。
    """
    try:
        top = subprocess.run(
            ["git", "-C", local_dir, "rev-parse", "--show-toplevel"],
            capture_output=True,
            text=True,
            timeout=GIT_TIMEOUT_SECONDS,
        )
        if top.returncode != 0:
            return None
        # 只认「目录本身就是仓库根」的快照：否则会读到外层仓库的 HEAD，把正常快照误红。
        if os.path.realpath(top.stdout.strip()) != os.path.realpath(local_dir):
            return None
        proc = subprocess.run(
            ["git", "-C", local_dir, "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            timeout=GIT_TIMEOUT_SECONDS,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if proc.returncode != 0:
        return None
    sha = proc.stdout.strip()
    if len(sha) == 40 and all(c in "0123456789abcdefABCDEF" for c in sha):
        return sha.lower()
    return None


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
            head = local_snapshot_head(self.local_dir)
            if head is None:
                print("snapshot: 本地快照目录（离线）{}".format(self.local_dir))
                print("snapshot: 本地快照未校验 pin（不是 git checkout；CI 按账本 pin 从上游取，以 pin 为准）")
            elif head != self.pin:
                raise SystemExit(
                    "本地快照 HEAD（{}）与账本基线 pin（{}）不一致：离线快照不是 docs/parity.md 声明的"
                    "那一版，判红（换一份 pin 的快照，或改账本基线后重跑）".format(head, self.pin)
                )
            else:
                print("snapshot: 本地快照目录（离线）{}（git HEAD = {}，与账本 pin 一致）".format(self.local_dir, head))
            return
        # 没有本地快照：按 pin 从上游取，缓存落临时目录，退出即清。
        self.cache_dir = tempfile.mkdtemp(prefix="cordis-parity-refs-")
        print("snapshot: 无本地快照，按 pin 从 {} 取（临时目录 {}，退出即清）".format(UPSTREAM_REPO, self.cache_dir))
        # 404 消歧：开跑先探一个已知存在的文件（vendor/README.md）。连它都 404 → pin 快照整体取不到
        # （pin 错或上游不可达），直接报出来，不刷一串「文件缺失」；探针过了之后单文件 404 才是真缺失。
        if self.read("vendor/README.md") is None:
            raise RuntimeError(
                "pin 快照取不到（pin 错或上游不可达）：{} 在 pin {} 下连 vendor/README.md 都 404".format(
                    UPSTREAM_REPO, self.pin
                )
            )

    def cleanup(self):
        if self.cache_dir and os.path.isdir(self.cache_dir):
            shutil.rmtree(self.cache_dir, ignore_errors=True)

    def _local_path(self, relpath):
        base = os.path.realpath(self.local_dir)
        full = os.path.realpath(os.path.join(base, relpath))
        if not full.startswith(base + os.sep):
            raise RuntimeError("非法引用路径（解析后越出快照目录）：{}".format(relpath))
        return full

    def _cache_path(self, relpath):
        root = os.path.realpath(self.cache_dir)
        dst = os.path.realpath(os.path.join(root, relpath))
        if not dst.startswith(root + os.sep):
            raise RuntimeError("非法引用路径（解析后越出临时缓存目录）：{}".format(relpath))
        return dst

    def read(self, relpath):
        """返回文件文本；快照里没有这个文件返回 None；路径不安全 / 取不到（非 404）抛 RuntimeError。"""
        if not path_is_safe(relpath):
            raise RuntimeError("非法引用路径（含 .. / 绝对路径 / 空段），拒绝读取：{}".format(relpath))
        if relpath not in self._memo:
            if self.local_dir:
                full = self._local_path(relpath)
                text = read_text(full) if os.path.isfile(full) else None
            else:
                text = self._fetch(relpath)
            self._memo[relpath] = text
        return self._memo[relpath]

    def _fetch(self, relpath):
        dst = self._cache_path(relpath)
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

        # 0. 引用路径安全：含 .. / 绝对路径的引用直接判红（不读、不发请求）。
        bad_paths = []
        for ref in src_refs:
            if not path_is_safe(ref.split("#", 1)[0]):
                bad_paths.append(ref)

        # 1. 来源引用：文件存在 + 符号能找到（剥掉注释后按段级词法匹配）。
        missing_file = []
        missing_symbol = []
        for ref in src_refs:
            path, sym = ref.split("#", 1)
            if not path_is_safe(path):
                continue
            text = snap.read(path)
            if text is None:
                missing_file.append(ref)
                continue
            stripped = strip_ts_comments(text)
            segs = [s for s in sym.split(".") if s]
            miss = [s for s in segs if not re.search(r"\b" + re.escape(s) + r"\b", stripped)]
            if miss:
                missing_symbol.append((ref, miss))

        # 2. 上游 vendor/README.md：补丁日志条目 + 账本里的 README#id 引用。
        # 这里不会是 None：本地快照 open() 已查过 vendor/README.md 在；远程快照 open() 先探 README，
        # 缺了就在那儿报「pin 快照取不到」并退出。所以是 assert 而不是一条永远不触发的错误提示。
        readme = snap.read("vendor/README.md")
        assert readme is not None, "vendor/README.md 由 open() 保证存在（缺了 open() 已报错退出）"
        upstream_ids = sorted(set(UPSTREAM_LOG_ID_RE.findall(readme)))
        bad_readme_refs = [i for i in readme_refs if i not in upstream_ids]

        # 3. 补丁 ID 双向差集。
        upstream_only = sorted(set(upstream_ids) - set(parity_ids))
        parity_only = sorted(set(parity_ids) - set(upstream_ids))

        # 4. 期望条数硬断言（空集或偏离期望都不许 PASS）。
        count_mismatch = []
        for label, got, expected in (
            ("来源引用（vendor/**/*.ts#符号，去重）", len(src_refs), EXPECTED_SRC_REFS),
            ("账本 vendor/README.md#补丁 ID 引用（去重）", len(readme_refs), EXPECTED_README_REFS),
            ("账本 §5 补丁 ID", len(parity_ids), EXPECTED_PARITY_PATCH_IDS),
            ("上游 vendor/README.md 补丁 ID", len(upstream_ids), EXPECTED_UPSTREAM_PATCH_IDS),
        ):
            if got != expected:
                count_mismatch.append((label, got, expected))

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
        print(
            "期望条数（脚本顶部常数）: 来源引用={} README 补丁 ID 引用={} 账本 §5 补丁 ID={} 上游补丁 ID={}".format(
                EXPECTED_SRC_REFS,
                EXPECTED_README_REFS,
                EXPECTED_PARITY_PATCH_IDS,
                EXPECTED_UPSTREAM_PATCH_IDS,
            )
        )

        for label, got, expected in count_mismatch:
            print("FAIL  期望条数不符：{} = {}，期望 {}（改账本后同步改脚本顶部常数）".format(label, got, expected))
        shown = 0
        for ref in bad_paths:
            if shown >= 40:
                print("  … 还有 {} 条非法引用路径未列出".format(len(bad_paths) - shown))
                break
            print("FAIL  非法引用路径（含 .. / 绝对路径 / 空段，拒绝读取）: {}".format(ref))
            shown += 1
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

        if unresolved or bad_paths or bad_readme_refs or upstream_only or parity_only or count_mismatch:
            print(
                "FAIL  账本上游引用核对未过：来源引用未解析 {} 条 / 非法路径 {} 条 / README 补丁 ID 引用未解析 {} 条 / "
                "补丁 ID 差异 {} 条 / 期望条数不符 {} 项".format(
                    unresolved,
                    len(bad_paths),
                    len(bad_readme_refs),
                    len(upstream_only) + len(parity_only),
                    len(count_mismatch),
                )
            )
            return 1
        print(
            "PASS  账本上游引用核对：去重来源引用 {} 条全部可解析；补丁 ID 两边各 {} 条且无差异（期望条数 4 项全中）".format(
                len(src_refs), len(parity_ids)
            )
        )
        return 0
    except (SystemExit, RuntimeError) as exc:
        print("FAIL  {}".format(exc))
        return 1
    finally:
        snap.cleanup()


if __name__ == "__main__":
    sys.exit(main())
