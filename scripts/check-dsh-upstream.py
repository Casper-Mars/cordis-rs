#!/usr/bin/env python3
"""检查 deepseek-harness 的 vendor/ 相对上次记录是否有变更。

退出码：0 = 无变化；2 = 有变化（已写 report/state）；1 = 运行失败。
来源：默认监控 vendor/**（cordis 框架层及 vendored 依赖）。
"""
import argparse
import datetime
import json
import os
import sys
import urllib.error
import urllib.request

API = "https://api.github.com"


def api_get(url):
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "cordis-rs-upstream-watch",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return json.load(resp)
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", "replace")[:500]
        raise SystemExit(f"GitHub API {exc.code} for {url}: {detail}")
    except urllib.error.URLError as exc:
        raise SystemExit(f"GitHub API network error for {url}: {exc}")


def tree_entries(repo, sha):
    data = api_get(f"{API}/repos/{repo}/git/trees/{sha}")
    if data.get("truncated"):
        print("warning: git tree response truncated", file=sys.stderr)
    return {item["path"]: item for item in data.get("tree", [])}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--state", required=True, help="state json path")
    parser.add_argument("--repo", default="deepseek-ai/deepseek-harness")
    parser.add_argument("--branch", default="master")
    parser.add_argument("--update-state", action="store_true")
    parser.add_argument("--report", help="write markdown report to this path")
    args = parser.parse_args()

    state = {}
    if os.path.exists(args.state):
        with open(args.state, encoding="utf-8") as fh:
            state = json.load(fh)

    repo_state = state.get("vendors", {}).get(args.repo) or state if state.get("repo") == args.repo else state
    prev_commit = repo_state.get("upstream_commit", "")
    prev_packages = repo_state.get("packages", {})
    prev_vendor_tree = repo_state.get("vendor_tree", "")

    commit = api_get(f"{API}/repos/{args.repo}/commits/{args.branch}")
    head_sha = commit["sha"]
    head_date = commit["commit"]["committer"]["date"]
    head_msg = commit["commit"]["message"].splitlines()[0]

    root = tree_entries(args.repo, head_sha)
    if "vendor" not in root:
        raise SystemExit(f"vendor/ not found at {args.repo}@{args.branch}")
    vendor_tree = root["vendor"]["sha"]
    vendor_entries = tree_entries(args.repo, vendor_tree)
    packages = {
        name: item["sha"]
        for name, item in vendor_entries.items()
        if item.get("type") == "tree"
    }

    added = sorted(set(packages) - set(prev_packages))
    removed = sorted(set(prev_packages) - set(packages))
    changed = sorted(
        name for name in set(packages) & set(prev_packages)
        if packages[name] != prev_packages[name]
    )
    drift = bool(added or removed or changed or (prev_vendor_tree and prev_vendor_tree != vendor_tree))

    now = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0).isoformat()
    new_state = {
        "repo": args.repo,
        "branch": args.branch,
        "upstream_commit": head_sha,
        "upstream_commit_date": head_date,
        "upstream_commit_subject": head_msg,
        "vendor_tree": vendor_tree,
        "packages": packages,
        "checked_at": now,
    }

    if not drift:
        # 只刷新时间戳；保持 baseline 不变
        new_state["upstream_commit"] = prev_commit or head_sha
        new_state["upstream_commit_date"] = repo_state.get("upstream_commit_date", head_date)
        new_state["upstream_commit_subject"] = repo_state.get("upstream_commit_subject", head_msg)
        new_state["vendor_tree"] = prev_vendor_tree or vendor_tree
        new_state["packages"] = prev_packages or packages
        if args.update_state:
            with open(args.state, "w", encoding="utf-8") as fh:
                json.dump(new_state, fh, ensure_ascii=False, indent=2)
                fh.write("\n")
        print(f"no drift: {args.repo} vendor unchanged ({prev_commit[:12] or 'baseline'})")
        return 0

    # 列出最近 vendor 提交（找到上次基线为止，最多 10 条）
    commits = api_get(
        f"{API}/repos/{args.repo}/commits?path=vendor&sha={head_sha}&per_page=15"
    )
    lines = []
    for item in commits:
        if prev_commit and item["sha"] == prev_commit:
            break
        title = item["commit"]["message"].splitlines()[0]
        date = item["commit"]["committer"]["date"][:10]
        lines.append(f"- `{item['sha'][:8]}` {date} {title}")
        if len(lines) >= 10:
            break

    changes = []
    if added:
        changes.append("新增：" + ", ".join(f"`{n}`" for n in added))
    if removed:
        changes.append("移除：" + ", ".join(f"`{n}`" for n in removed))
    if changed:
        changes.append("变更：" + ", ".join(f"`{n}`" for n in changed))

    lines_md = [
        "",
        f"- 上游：`{args.repo}@{args.branch}` @ `{head_sha[:12]}`（{head_date}）— {head_msg}",
        f"- 上次基线：`{prev_commit[:12] or '（首次初始化）'}`",
        "- 变化：" + ("；".join(changes) if changes else "vendor tree 变化"),
        "",
        "### 最近 vendor 提交",
        *(lines or ["- （未取到更早的 vendor 提交）"]),
        "",
    ]
    report = "\n".join(lines_md)
    if args.report:
        with open(args.report, "w", encoding="utf-8") as fh:
            fh.write(report + "\n")
    print(report)

    if args.update_state:
        if os.path.dirname(args.state):
            os.makedirs(os.path.dirname(args.state), exist_ok=True)
        with open(args.state, "w", encoding="utf-8") as fh:
            json.dump(new_state, fh, ensure_ascii=False, indent=2)
            fh.write("\n")
    return 2


if __name__ == "__main__":
    sys.exit(main())
