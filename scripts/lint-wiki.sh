#!/usr/bin/env bash
# wiki 层自检：make lint-wiki
#
# 校验四件事，任一不过即以非零退出：
#   1. 目录名固定小写 wiki/，不允许出现其它大小写变体；
#   2. 每页有一级标题；
#   3. 锚点存活：`路径#符号` 里的路径存在，且文件里能找到该符号字面量；
#   4. index 双向一致：除 index.md 外每页都挂在 wiki/index.md，且每个链接都指向真实存在的页。
#
# 只认 `路径#符号`，不认行号：行号必然随文档/代码漂移，符号名不会。
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

pass=0
fail=0
ok() { printf 'PASS %s\n' "$1"; pass=$((pass + 1)); }
ng() { printf 'FAIL %s\n' "$1"; fail=$((fail + 1)); }

if [ ! -d wiki ]; then
  echo 'FAIL wiki/ 不存在'
  exit 1
fi

# 1. 目录名唯一且小写。
twins=$(find . -maxdepth 1 -iname wiki ! -name wiki)
if [ -n "$twins" ]; then ng "出现非小写 wiki 目录：$twins"; else ok '目录名规范：只有小写 wiki/'; fi

# 2 + 3. 逐页检查标题与锚点。
pages=$(find wiki -type f -name '*.md' | sort)
for page in $pages; do
  if head -n1 "$page" | grep -q '^# '; then ok "标题 $page"; else ng "缺少一级标题：$page"; fi
  while IFS= read -r anchor; do
    [ -n "$anchor" ] || continue
    body=${anchor//\`/}
    path=${body%%#*}
    sym=${body#*#}
    if [ ! -f "$path" ]; then ng "锚点失效：$page -> $body（$path 不存在）"; continue; fi
    if grep -qF -- "$sym" "$path"; then ok "锚点 $body"; else ng "锚点失效：$page -> $body（$path 里找不到该符号）"; fi
  done <<< "$(grep -o '`[^`]*#[^`]*`' "$page" | sort -u)"
done

# 4. index 双向一致。
if [ ! -f wiki/index.md ]; then
  ng 'wiki/index.md 不存在'
else
  while IFS= read -r target; do
    [ -n "$target" ] || continue
    if [ ! -f "wiki/$target" ]; then ng "index 链接失效：$target"; elif [ "${target#..}" != "$target" ]; then ok "index 外链 $target"; else ok "index 链接 wiki/$target"; fi
  done <<< "$(grep -oE '\]\([^)]+\.md\)' wiki/index.md | sed -e 's/^](//' -e 's/)$//' | sort -u)"
  for page in $pages; do
    [ "$page" = 'wiki/index.md' ] && continue
    rel=${page#wiki/}
    if grep -qF "]($rel)" wiki/index.md; then ok "index 收录 $page"; else ng "孤儿页：$page 没有挂进 wiki/index.md"; fi
  done
fi

echo
echo "# 结果：PASS $pass / FAIL $fail"
if [ "$fail" -ne 0 ]; then
  echo "lint:wiki 失败：$fail 项"
  exit 1
fi
echo 'lint:wiki 通过'
