#!/usr/bin/env python3
"""账本上游引用核对门：docs/parity.md ↔ pin 住的上游快照。

跑法：python3 scripts/check-parity-refs.py [--snapshot-dir DIR] [--snapshot-cache-dir DIR]
      [--print-pin | --print-refs-digest]（或 make check-parity-refs）

核对四件事：
  1. **来源引用可解析**：docs/parity.md 里的「vendor/<路径>.ts#<符号>」引用（去重）在 pin 住的上游
     快照里**文件存在**、**符号能找到**。缺文件报「文件缺失」、缺符号报「符号找不到」，输出都带那条
     完整引用。
  2. **补丁日志引用可解析**：docs/parity.md 里的「vendor/README.md#<补丁 ID>」（如 #P8）要在上游
     vendor/README.md 的本地修改日志里有对应条目。
  3. **补丁 ID 双向对齐**：docs/parity.md §5 的表格首列 ID（B / U / P）与上游 vendor/README.md 的
     「**<ID> ·」条目做**双向**差集：上游有而账本 §5 没有、账本 §5 有而上游没有，两个方向都报。
  4. **期望条数硬断言**：四个集合的条数必须等于脚本顶部常数 EXPECTED_SRC_REFS（来源引用，当前 172）/
     EXPECTED_README_REFS（账本里的 vendor/README.md#<补丁 ID> 引用，当前 32）/
     EXPECTED_PARITY_PATCH_IDS（账本 §5 补丁 ID，当前 33）/ EXPECTED_UPSTREAM_PATCH_IDS（上游补丁 ID，
     当前 33）—— 集合为空或条数偏离都判红（「FAIL 期望条数不符：…」，exit 1），不许 PASS。这四个常数是
     这组数字在仓内的**唯一判据**：本 docstring / AGENTS.md / Makefile 注释里的数字以常数为准；账本增删
     引用或加减补丁时要同步改常数（与 scripts/check-wasm-parity-items.sh 的 17 行硬断言同口径）。

符号匹配口径与局限（这是词法匹配，不是符号解析，别当类型检查用）：
  - 符号按 `.` 切段（Context.extend → Context / extend），**段级词法匹配**：每一段都要在**剥掉
    // 行注释与 /* */ 块注释之后**的 TS 源码里以单词边界出现 —— 注释里提到的词不算命中。
  - **不**要求带点引用的第 2 段起是 .member 形态：TS 类里成员多是 waterfall( 这种不带点的定义，
    硬要求 .member 会把合法引用误红（当前 172 条里有一批就是这样，如 EventsService.waterfall /
    Fiber.update / Loader.locate）。
  - **局限**：成员改名后旧词若仍在同一文件别处（别的类 / 字符串 / 导出名）出现，会漏报；只验每个段
    在文件里出现，不验 b 真挂在 a 上（a.b 不做成员关系解析）。更严的判定（AST / 类型信息）不在本门里做。
  - 剥注释是**简化的 TS 词法**：字符串（' " 反引号）与 // /* */ 按文本识别，**不识别正则字面量**——
    正则里的 /* 仍可能被当成块注释开头（例如 /[/*]/ 这种写法），把后面一段源码吞掉。单引号 / 双引号
    的开引号收紧为「同一行内能找到未转义的闭合引号」才算字符串（模板反引号允许跨行），这样正则里一个
    游离引号（如 /'/）不会把后面的代码全吞成字符串、让注释剥离失效。当前快照（pin e018ed8）的 26 个
    被引用文件实测不受影响（172 条引用剥注释后仍 0 未解析）。

上游 pin 的**唯一来源**是 docs/parity.md 头部的「上游基线：deepseek-harness <40 位 commit>」（commit 用
反引号包住）—— 脚本不硬编码第二份 commit，也**不读** .github/dsh-upstream-state.json（每日巡检会把那份
state 推到更新的上游 commit，拿它当 pin 会让门假红）。账本里解析不到基线声明 / 不是 40 位完整 commit 就
报错退出，不静默通过。

上游快照的取法（三种，按优先级）：
  1. 设了 CORDIS_DSH_SNAPSHOT_DIR（或 --snapshot-dir）→ 用那个本地快照目录**离线**跑：
     · 目录不存在 / 不像快照（没有 vendor/README.md）→ 报错退出，不偷偷改去联网；
     · 带按 pin 缓存的元数据（.cordis-dsh-snapshot.json，本脚本 miss 时写回的缓存快照）→ 元数据里的 pin
       与格式版本必须和账本 pin / 脚本版本一致（不一致就红，不许拿别的 pin 的缓存充数）；**还要走一遍
       git HEAD 校验**（目录是独立 git checkout 时 HEAD 必须等于账本 pin，手写 meta 不能掩盖 HEAD≠pin）；
       这些都过了、且**本次要核的文件齐全**（见下）才打印「快照来自缓存（pin = …，离线，不发网络请求）」
       离线跑。**缺文件不算命中**：不拿残缺缓存假红，回落按 pin 补齐重取（缓存根从 <root>/<pin> 反推；
       推不出来就红并提示删缓存目录）；
     · 不是按 pin 缓存的目录（没有 meta）：目录是独立 git checkout（目录本身就是仓库根，
       git -C <dir> rev-parse --show-toplevel == 目录）→ HEAD 必须等于账本 pin，不一致就红并写明两个
       commit；不是独立 git checkout（不是 git 目录 / 只是别的仓库里的子目录）→ 打印一条「本地快照未
       校验 pin（CI 以 pin 为准）」提示，不误红。
  2. 没设 CORDIS_DSH_SNAPSHOT_DIR、但设了 CORDIS_DSH_SNAPSHOT_CACHE_DIR（按 pin 缓存的根目录，或
     --snapshot-cache-dir）→ 按 pin 命名的快照目录 = <cache_dir>/<pin>。**缓存根落在仓库内直接判红**
     （realpath(cache_dir) 在 realpath(仓库根) 下 → 「缓存绝不进仓库」）：
     · **命中** = 元数据 pin / 格式版本对得上 **且**「本次要核的文件齐全」（所有合法来源引用路径 +
       vendor/README.md 一个不缺；同 pin 下账本加了 / 减了被引用文件时旧快照会缺文件——**缺文件即不算
       命中**，免得拿旧集合的快照假红）→ 打印「快照来自缓存（pin = …，离线，不发网络请求）」，**离线**
       跑，一个网络请求都不发；
     · **未命中 / 不完整** → 按 pin 从上游取被引用的文件（先落 <cache_dir>/.partial-* 临时 staging；
       全部取完且**没有遇到 404** 才连同元数据一起写回 <cache_dir>/<pin>；取数失败 / 有 404 都**不写
       缓存**，staging 删掉）。写回只覆盖「空目录 / 带本脚本 SNAPSHOT_META_NAME 的旧快照」：**目标非空
       且没有本脚本元数据就不删它、放弃写回**并打印原因；覆盖是「旧目录先 rename 到同目录备份名 → 换入
       新快照 → 清备份」，换入失败把旧目录挪回来；任何一步失败只打印原因、放弃发布，**不影响本次核对
       结论**。缓存只落 runner 缓存 / 临时目录，**绝不进仓库**（CI 用 actions/cache，key 含 pin + 快照
       格式版本号 + 被引用文件集合摘要）。
  3. 两个都没设 → 按 pin 从上游取（raw.githubusercontent.com 上 pin 版本的单个文件，按引用按需取，落
     $TMPDIR 的临时目录，跑完清掉）。
  联网取数（第 2 / 3 种）的**重试与退避**：只对 429 / 5xx / 网络错误重试，最多尝试 **4** 次，退避
  **2s / 6s / 15s**（合计 23s，在 lint job 的时长预算内）；**404 不重试**（直接按「文件缺失」判红）；
  其他 4xx 也不重试。**开跑先探 vendor/README.md（一个已知存在的文件）**：连它都 404 就报「pin 快照
  取不到（pin 错或上游不可达）」并 exit 1，不刷一串「文件缺失」；探针过了之后再 404 的单个文件才算
  「文件缺失」。失败文案分两类：探针这一步取数失败（重试 4 次仍失败）→ 「pin 快照取不到（pin 错或
  上游不可达）…」；探针过了之后的单文件取数失败 → 「文件取数失败（pin … 正确，上游抖动 / 不可达）…」；
  两类都 exit 1，**不降级成 warning / skip、不跳过本步**。
  凭据沿用 scripts/check-dsh-upstream.py 的约定：GH_TOKEN / GITHUB_TOKEN 有就带 Bearer，没有就匿名
  （raw 匿名可达）。

重试加宽与按 pin 缓存只治「上游抽风 / 重复取数」，**判据一个字不放宽（引用仍须真核）**：文件存在 +
符号在（剥注释后段级词法）+ 补丁 ID 双向对齐 + 顶部四个 EXPECTED_* 常数硬断言（172 / 32 / 33 / 33）
与上面第 1–4 条一字不改；取不到上游仍然 exit 非 0；缓存命中也照样逐条核，不因为「缓存有」就少核。

引用路径安全：含 .. 段 / 绝对路径 / 反斜杠 / 空段的引用直接判红（「FAIL 非法引用路径…」），不读也不发
请求；本地模式与临时缓存另外断言解析后的真实路径仍落在快照 / 缓存目录内 —— 不许越出目录。

运行时对仓库只读：不写仓库内任何文件，缓存只落临时目录（或显式给的 CORDIS_DSH_SNAPSHOT_CACHE_DIR，
且它落在仓库内直接判红），跑完 git status --short 必须干净；不依赖 cargo。

退出码：0 = 全部对上；1 = 有未解析引用 / 补丁 ID 有差异 / 期望条数不符 / 非法引用路径 / 账本缺基线声明 /
快照取不到或与 pin 不一致。
"""
import argparse
import hashlib
import json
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
EXPECTED_SRC_REFS = 172  # docs/parity.md 的 vendor/<路径>.ts#<符号> 引用（去重）
EXPECTED_README_REFS = 32  # docs/parity.md 的 vendor/README.md#<补丁 ID> 引用（去重）
EXPECTED_PARITY_PATCH_IDS = 33  # docs/parity.md §5 表格首列的补丁 ID（B / U / P）
EXPECTED_UPSTREAM_PATCH_IDS = 33  # 上游 vendor/README.md 本地修改日志的补丁 ID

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
# 取数重试加宽（CI 稳定性，判据不放宽）：只对 429 / 5xx / 网络错误重试，最多尝试 4 次，退避 2 / 6 / 15 秒
# （合计 23s，在 lint job 的时长预算内）；404 不重试（直接按「文件缺失」判红），其他 4xx 也不重试。
FETCH_ATTEMPTS = 4
RETRY_DELAYS_SECONDS = (2, 6, 15)  # 第 1→2 / 2→3 / 3→4 次尝试之间的等待（总等待 23s）
GIT_TIMEOUT_SECONDS = 15
# 按 pin 缓存的上游快照（<CORDIS_DSH_SNAPSHOT_CACHE_DIR>/<pin>）：元数据文件名与格式版本。
# CI 的 actions/cache key 用同一个版本号（cordis-dsh-snapshot-<pin>-v1）；缓存布局改了要两边一起升。
SNAPSHOT_META_NAME = ".cordis-dsh-snapshot.json"
SNAPSHOT_CACHE_FORMAT_VERSION = 1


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


def required_snapshot_paths(parity_text):
    """本次核对要读的快照文件集合（相对路径，排序）：所有合法的来源引用路径 + vendor/README.md。

    按 pin 缓存的快照「命中」要求这个集合里的文件一个不缺：同一 pin 下账本会加 / 减被引用的文件，
    缓存只看了 pin 就命中会拿旧集合的快照假红（缺文件），所以命中前逐条查、缺了回落取数补齐。
    """
    paths = {"vendor/README.md"}
    for ref in SRC_REF_RE.findall(parity_text):
        path = ref.split("#", 1)[0]
        if path_is_safe(path):
            paths.add(path)
    return sorted(paths)


def refs_digest(paths):
    """被引用文件集合的摘要（sha256 前 12 位 hex）：进 CI 缓存 key，账本同 pin 下加 / 减引用 key 就变。"""
    return hashlib.sha256("\n".join(paths).encode("utf-8")).hexdigest()[:12]


def path_inside_repo(path):
    """path 是否落在仓库内（缓存只许落 runner 缓存 / 临时目录，绝不进仓库）。"""
    repo = os.path.realpath(ROOT)
    target = os.path.realpath(path)
    return target == repo or target.startswith(repo + os.sep)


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


def retryable_http_status(code):
    """取数重试判据：只对 429 / 5xx 重试；404 是「文件缺失」、其他 4xx 是确定性失败，都不重试。"""
    return code == 429 or 500 <= code < 600


def snapshot_meta_path(snapshot_dir):
    return os.path.join(snapshot_dir, SNAPSHOT_META_NAME)


def read_snapshot_meta(snapshot_dir):
    """读按 pin 缓存快照的元数据（pin + 格式版本）；没有 / 读不了 / 不是 dict 返回 None。"""
    try:
        with open(snapshot_meta_path(snapshot_dir), encoding="utf-8") as fh:
            meta = json.load(fh)
    except (OSError, ValueError):
        return None
    return meta if isinstance(meta, dict) else None


def write_snapshot_meta(snapshot_dir, pin):
    """按 pin 缓存写回时带一份元数据：命中时能认出「这是哪个 pin、哪个格式版本」的缓存快照。"""
    meta = {
        "pin": pin,
        "format": SNAPSHOT_CACHE_FORMAT_VERSION,
        "upstream": UPSTREAM_REPO,
        "source": "{}/{}/{}".format(RAW_BASE, UPSTREAM_REPO, pin),
        "note": "按 pin 缓存的上游快照（只落 runner 缓存 / 临时目录，不进仓库）；引用仍逐条真核，判据不放宽",
    }
    with open(snapshot_meta_path(snapshot_dir), "w", encoding="utf-8") as fh:
        json.dump(meta, fh, ensure_ascii=False, indent=2, sort_keys=True)
        fh.write("\n")


class Snapshot:
    """pin 住的上游快照：本地目录（离线）、按 pin 缓存目录（命中离线 / miss 取完写回）或临时取数。"""

    def __init__(self, local_dir, pin, cache_root=None, required_paths=()):
        self.local_dir = local_dir
        self.pin = pin
        self.cache_root = cache_root
        # 命中按 pin 缓存前要逐条查「本次要核的文件」一个不缺（同 pin 下账本加的引用会让旧快照假红）。
        self.required_paths = list(required_paths)
        self.cache_dir = None
        self.publish_dir = None  # 按 pin 缓存目录（<cache_root>/<pin>）：miss 取完写回这里
        self.missing_seen = False  # 取数时遇到过 404（文件缺失）→ 本次不写缓存
        self._staging = None
        self._memo = {}

    def _probe_pin_snapshot(self):
        """404 消歧：开跑先探一个已知存在的文件（vendor/README.md）并返回它。

        连它都 404 → pin 快照整体取不到（pin 错或上游不可达），直接报出来，不刷一串「文件缺失」；
        探针过了之后单文件 404 才是真缺失。探针这一步取数失败（重试 4 次仍失败）同样归「pin 快照取不到」；
        探针过了之后的单文件取数失败才是「文件取数失败（pin 正确，上游抖动）」。
        """
        readme = self.read("vendor/README.md", probe=True)
        if readme is None:
            raise RuntimeError(
                "pin 快照取不到（pin 错或上游不可达）：{} 在 pin {} 下连 vendor/README.md 都 404".format(
                    UPSTREAM_REPO, self.pin
                )
            )
        return readme

    def _check_git_head(self, local_dir):
        """本地目录是独立 git checkout 时 HEAD 必须等于账本 pin（手写 meta 也不能掩盖 HEAD≠pin）。"""
        head = local_snapshot_head(local_dir)
        if head is not None and head != self.pin:
            raise SystemExit(
                "本地快照 HEAD（{}）与账本基线 pin（{}）不一致：离线快照不是 docs/parity.md 声明的"
                "那一版，判红（换一份 pin 的快照，或删掉该缓存目录后按账本 pin 重取）".format(head, self.pin)
            )
        return head

    def _missing_cached_paths(self, snapshot_dir):
        """缓存快照里缺了哪些本次要核的文件（命中要求一个都不缺）。"""
        return [
            relpath
            for relpath in self.required_paths
            if not os.path.isfile(os.path.join(snapshot_dir, *relpath.split("/")))
        ]

    def _cache_snapshot_status(self, snapshot_dir):
        """按 pin 缓存快照的状态：hit（meta 对得上且本次要核的文件齐全）/ incomplete / none。"""
        meta = read_snapshot_meta(snapshot_dir)
        if not os.path.isdir(snapshot_dir) or meta is None:
            return "none"
        if meta.get("pin") != self.pin or meta.get("format") != SNAPSHOT_CACHE_FORMAT_VERSION:
            return "none"
        if self._missing_cached_paths(snapshot_dir):
            return "incomplete"
        return "hit"

    def _open_local_dir(self, local_dir):
        if not os.path.isdir(local_dir):
            raise SystemExit("CORDIS_DSH_SNAPSHOT_DIR 指到不存在的目录：{}".format(local_dir))
        readme = os.path.join(local_dir, "vendor", "README.md")
        if not os.path.isfile(readme):
            raise SystemExit(
                "CORDIS_DSH_SNAPSHOT_DIR 不像 dsh 快照目录（没有 vendor/README.md）：{}".format(local_dir)
            )
        meta = read_snapshot_meta(local_dir)
        if meta is not None:
            # 按 pin 缓存的快照（本脚本写回）：pin 与格式版本都必须对得上，不许拿别的 pin / 旧布局的缓存充数。
            if meta.get("pin") != self.pin:
                raise SystemExit(
                    "本地快照（{}）是按 pin {} 缓存的，与账本基线 pin（{}）不一致：判红"
                    "（换一份 pin 的快照，或删掉该缓存目录后按账本 pin 重取）".format(
                        local_dir, meta.get("pin"), self.pin
                    )
                )
            if meta.get("format") != SNAPSHOT_CACHE_FORMAT_VERSION:
                raise SystemExit(
                    "本地快照（{}）的缓存格式版本是 {}，脚本要的是 {}：判红（删掉该缓存目录后按 pin 重取）".format(
                        local_dir, meta.get("format"), SNAPSHOT_CACHE_FORMAT_VERSION
                    )
                )
            # 带 meta 也走一遍 git HEAD 校验：手写一份 meta 不能掩盖「checkout 的 HEAD 不是账本 pin」。
            self._check_git_head(local_dir)
            print(
                "snapshot: 快照来自缓存（pin = {}，离线，不发网络请求）：{}".format(self.pin, local_dir)
            )
            return
        head = self._check_git_head(local_dir)
        if head is None:
            print("snapshot: 本地快照目录（离线）{}".format(local_dir))
            print("snapshot: 本地快照未校验 pin（不是 git checkout；CI 按账本 pin 从上游取，以 pin 为准）")
        else:
            print("snapshot: 本地快照目录（离线）{}（git HEAD = {}，与账本 pin 一致）".format(local_dir, head))

    def _open_cache_root_miss(self, cached, missing):
        """按 pin 缓存未命中 / 不完整：按 pin 取到缓存根下的 staging，取完（且没有 404）才写回 <root>/<pin>。"""
        try:
            os.makedirs(self.cache_root, exist_ok=True)
            self.cache_dir = tempfile.mkdtemp(prefix=".partial-{}-".format(self.pin[:12]), dir=self.cache_root)
        except OSError as exc:
            # 缓存目录写不了（权限 / 磁盘）：缓存只是省重复取数，退回临时目录，仍按 pin 取并照常判红 / 判绿。
            print(
                "snapshot: 缓存目录不可用（{}: {}）→ 退回临时目录按 pin 取，本次不写缓存".format(
                    self.cache_root, exc
                )
            )
            self.cache_dir = None
            self.publish_dir = None
            self._open_temp_fetch()
            return
        self.publish_dir = cached
        self._staging = self.cache_dir
        if missing:
            print(
                "snapshot: 按 pin 缓存的快照不完整（pin = {}，缺 {} 个被引用文件：{}…）→ 按 pin 补齐重取，成功后写回 {}".format(
                    self.pin, len(missing), ", ".join(missing[:5]), cached
                )
            )
        else:
            print(
                "snapshot: 快照缓存未命中（pin = {}）：按 pin 从 {} 取被引用的文件，成功后写回 {}".format(
                    self.pin, UPSTREAM_REPO, cached
                )
            )
        self._probe_pin_snapshot()

    def open(self):
        if self.local_dir:
            state = self._cache_snapshot_status(self.local_dir)
            if state != "incomplete":
                self._open_local_dir(self.local_dir)
                return
            # 按 pin 缓存的快照缺本次要核的文件（同 pin 下账本加了引用 / 缓存被删过文件）：
            # 不拿残缺快照假红 —— 回落按 pin 补齐重取（cache_root 没给就从 <root>/<pin> 反推根）。
            missing = self._missing_cached_paths(self.local_dir)
            root = self.cache_root
            if root is None and os.path.basename(os.path.normpath(self.local_dir)) == self.pin:
                root = os.path.dirname(os.path.normpath(self.local_dir))
            if root is None:
                raise SystemExit(
                    "CORDIS_DSH_SNAPSHOT_DIR（{}）是按 pin 缓存的快照但缺 {} 个被引用文件（{}）：目录名不是 pin、"
                    "推不出缓存根，没法就地补齐 → 删掉该缓存目录后按账本 pin 重跑".format(
                        self.local_dir, len(missing), ", ".join(missing[:5])
                    )
                )
            self.cache_root = root
            self.local_dir = None
        if self.cache_root:
            if path_inside_repo(self.cache_root):
                raise SystemExit(
                    "CORDIS_DSH_SNAPSHOT_CACHE_DIR 落在仓库内（{}：仓库根 {}）：按 pin 缓存的上游快照绝不进仓库，"
                    "判红（换到 runner 临时目录 / $RUNNER_TEMP 下）".format(self.cache_root, ROOT)
                )
            # 按 pin 缓存离线快照：<cache_root>/<pin> 就是这一版的上游快照（CI 用 actions/cache 缓存它）。
            cached = os.path.join(self.cache_root, self.pin)
            state = self._cache_snapshot_status(cached)
            if state == "hit":
                self._check_git_head(cached)
                self.local_dir = cached
                print(
                    "snapshot: 快照来自缓存（pin = {}，离线，不发网络请求）：{}".format(self.pin, cached)
                )
                return
            missing = self._missing_cached_paths(cached) if state == "incomplete" else []
            self._open_cache_root_miss(cached, missing)
            return
        # 没有本地快照、也没给缓存目录：按 pin 从上游取，缓存落临时目录，退出即清。
        self._open_temp_fetch()

    def _open_temp_fetch(self):
        self.cache_dir = tempfile.mkdtemp(prefix="cordis-parity-refs-")
        print("snapshot: 无本地快照，按 pin 从 {} 取（临时目录 {}，退出即清）".format(UPSTREAM_REPO, self.cache_dir))
        self._probe_pin_snapshot()

    def publish(self):
        """按 pin 缓存的 miss 路径：全部取完且没有遇到 404 才把 staging 写回 <cache_root>/<pin>。

        只覆盖「空目录 / 带本脚本 SNAPSHOT_META_NAME 的旧快照」；目标里有别的东西就**不删**、放弃发布。
        先挪旧到备份名 → 换入新快照 → 清备份；任何一步失败都打印原因并放弃发布，不影响本次核对结论。
        """
        if not self.publish_dir or not self._staging or not os.path.isdir(self._staging):
            return
        if self.missing_seen:
            print("snapshot: 取数遇到 404（文件缺失）→ 本次不写缓存（{} 不建）".format(self.publish_dir))
            return
        target = self.publish_dir
        backup = None
        if os.path.lexists(target):
            if not os.path.isdir(target) or os.path.islink(target):
                print("snapshot: 缓存目标 {} 不是目录 → 放弃写回缓存（不删它，不影响本次判定）".format(target))
                return
            try:
                entries = os.listdir(target)
            except OSError as exc:
                print(
                    "snapshot: 读缓存目标 {} 失败（{}）→ 放弃写回缓存（不删它，不影响本次判定）".format(
                        target, exc
                    )
                )
                return
            if entries and SNAPSHOT_META_NAME not in entries:
                print(
                    "snapshot: 缓存目标 {} 非空且没有本脚本的 {}（不是本脚本写的快照）→ 放弃写回缓存（不删它，"
                    "不影响本次判定）".format(target, SNAPSHOT_META_NAME)
                )
                return
            # 旧的允许覆盖：先挪到备份名（同目录 rename），换入成功后再清备份；换入失败就挪回来。
            try:
                backup = tempfile.mkdtemp(prefix=".replaced-", dir=self.cache_root)
                os.rmdir(backup)
                os.rename(target, backup)
            except OSError as exc:
                print(
                    "snapshot: 挪开旧缓存失败（{}: {}）→ 放弃写回缓存（旧缓存原样保留，不影响本次判定）".format(
                        target, exc
                    )
                )
                backup = None
                return
        try:
            write_snapshot_meta(self._staging, self.pin)
            os.rename(self._staging, target)
        except OSError as exc:
            print("snapshot: 写回缓存失败（{}: {}）→ 本次不写缓存（不影响本次判定）".format(target, exc))
            if backup is not None:
                try:
                    os.rename(backup, target)
                except OSError as exc2:
                    print("snapshot: 旧缓存挪回也失败（{}: {}），旧缓存留在 {}".format(target, exc2, backup))
            return
        self._staging = None
        self.local_dir = target  # 发布后解析基准切到新快照（不留「判完之前一直在临时目录读」的隐式约定）
        self.publish_dir = None
        if backup is not None:
            try:
                shutil.rmtree(backup)
            except OSError as exc:
                print(
                    "snapshot: 旧缓存清理失败（{}: {}）→ 旧缓存留在 {}（不影响本次判定）".format(
                        backup, exc, backup
                    )
                )
        print("snapshot: 快照已写回缓存（pin = {}）：{}（下次命中即离线跑）".format(self.pin, target))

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

    def read(self, relpath, probe=False):
        """返回文件文本；快照里没有这个文件返回 None；路径不安全 / 取不到（非 404）抛 RuntimeError。

        probe=True 只给 vendor/README.md 探针用：这一步取数失败归「pin 快照取不到」；探针过了之后的
        单文件取数失败归「文件取数失败（pin 正确，上游抖动）」—— 文案分得清是哪一类。
        """
        if not path_is_safe(relpath):
            raise RuntimeError("非法引用路径（含 .. / 绝对路径 / 空段），拒绝读取：{}".format(relpath))
        if relpath not in self._memo:
            if self.local_dir:
                full = self._local_path(relpath)
                text = read_text(full) if os.path.isfile(full) else None
            else:
                try:
                    text = self._fetch(relpath)
                except RuntimeError as exc:
                    if probe:
                        raise RuntimeError(
                            "pin 快照取不到（pin 错或上游不可达）：探针 vendor/README.md 取数失败（{}）".format(exc)
                        ) from None
                    raise RuntimeError(
                        "文件取数失败（pin {} 正确，上游抖动 / 不可达）：{} 取不到（{}）".format(
                            self.pin, relpath, exc
                        )
                    ) from None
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
        attempts = 0
        for attempt in range(1, FETCH_ATTEMPTS + 1):
            attempts = attempt
            try:
                req = urllib.request.Request(url, headers=headers)
                with urllib.request.urlopen(req, timeout=TIMEOUT_SECONDS) as resp:
                    data = resp.read()
                # 落临时 / staging 目录：缓存一律在临时目录或 runner 缓存目录，不碰仓库。
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                with open(dst, "wb") as fh:
                    fh.write(data)
                return data.decode("utf-8", "replace")
            except urllib.error.HTTPError as exc:
                if exc.code == 404:
                    # 404 是「文件缺失」：不重试（不当网络错误），也不写缓存，由调用方判红。
                    self.missing_seen = True
                    return None
                last_err = "HTTP {} for {}（第 {}/{} 次尝试）".format(exc.code, url, attempt, FETCH_ATTEMPTS)
                if not retryable_http_status(exc.code):
                    break
            except (urllib.error.URLError, OSError) as exc:
                last_err = "网络错误 for {}（第 {}/{} 次尝试）: {}".format(url, attempt, FETCH_ATTEMPTS, exc)
            if attempt < FETCH_ATTEMPTS:
                time.sleep(RETRY_DELAYS_SECONDS[attempt - 1])
        raise RuntimeError(
            "重试 {} 次仍失败（最多 {} 次，退避 {} 秒）：{}".format(
                attempts, FETCH_ATTEMPTS, RETRY_DELAYS_SECONDS, last_err
            )
        )


def main():
    parser = argparse.ArgumentParser(description="账本上游引用核对门（docs/parity.md ↔ pin 快照）")
    parser.add_argument(
        "--snapshot-dir",
        default=os.environ.get("CORDIS_DSH_SNAPSHOT_DIR") or None,
        help="本地 dsh 快照目录（默认读环境变量 CORDIS_DSH_SNAPSHOT_DIR；都不给就按 pin 从上游取或走缓存目录）",
    )
    parser.add_argument(
        "--snapshot-cache-dir",
        default=os.environ.get("CORDIS_DSH_SNAPSHOT_CACHE_DIR") or None,
        help="按 pin 缓存上游快照的根目录（<cache_dir>/<pin> 为快照；命中即离线跑，miss 取完写回；"
        "默认读环境变量 CORDIS_DSH_SNAPSHOT_CACHE_DIR）",
    )
    parser.add_argument(
        "--print-pin",
        action="store_true",
        help="只打印账本声明的上游 pin（40 位 commit）并退出 0：供 CI 算按 pin 快照缓存 key 用",
    )
    parser.add_argument(
        "--print-refs-digest",
        action="store_true",
        help="只打印本次要核的被引用文件集合摘要（12 位 hex）并退出 0：供 CI 算按 pin 快照缓存 key 用"
        "（同 pin 下账本加 / 减引用 → 摘要变 → key 变 → 重新取快照）",
    )
    args = parser.parse_args()

    if not os.path.isfile(PARITY):
        return fail("找不到账本 docs/parity.md（仓库根 {}）".format(ROOT))
    parity = read_text(PARITY)

    pin, pin_err = parse_pin(parity)
    if pin is None:
        return fail(pin_err)
    if args.print_pin:
        print(pin)
        return 0
    required_paths = required_snapshot_paths(parity)
    if args.print_refs_digest:
        print(refs_digest(required_paths))
        return 0
    print("pin: {}（来自 docs/parity.md 的「上游基线」声明）".format(pin))

    section5 = extract_parity_section(parity, "5.")
    if section5 is None:
        return fail("docs/parity.md 里找不到 §5（本地修改日志逐条处置）节，无法核对补丁 ID")

    src_refs = sorted(set(SRC_REF_RE.findall(parity)))
    readme_refs = sorted(set(README_REF_RE.findall(parity)))
    parity_ids = sorted(set(PARITY_LOG_ID_RE.findall(section5)))

    snap = Snapshot(args.snapshot_dir, pin, args.snapshot_cache_dir, required_paths)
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
        # 取数全部结束：按 pin 缓存的 miss 路径在此写回（有 404 / 取数失败不写；缓存命中路径是 no-op）。
        snap.publish()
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
