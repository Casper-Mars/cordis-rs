.PHONY: lint-wiki

## lint-wiki: wiki 层自检（目录名小写 / 锚点存活 / index 双向一致）
lint-wiki:
	bash scripts/lint-wiki.sh
