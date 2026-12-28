PREFIX ?= $(HOME)/.local
VSCODE_EXTENSIONS ?= $(if $(wildcard $(HOME)/.vscode-oss),$(HOME)/.vscode-oss/extensions,$(HOME)/.vscode/extensions)

.PHONY: help verify check-repo check-versions check-workflows sync-docs install install-cli install-skill install-workflows install-vscode

help:
	@printf '%s\n' 'DFL development' '' \
	  '  help               Show this list (default)' \
	  '  verify             Check formatting, lints, tests and release versions' \
	  '  check-repo         Run version and workflow checks' \
	  '  check-versions     Check versions in Cargo, skill and VS Code' \
	  '  check-workflows    Format-check, validate and test all DFL files' \
	  '  sync-docs          Copy the language and runtime docs into the DFL skill' \
	  '  install            Install the CLI and link the DFL authoring skill' \
	  '  install-cli        Install only the CLI under PREFIX (default: ~/.local)' \
	  '  install-skill      Link the skill to ~/.agents/skills/dfl' \
	  '  install-workflows  Copy starter workflows and library to ~/.dfl/workflows' \
	  '  install-vscode     Link the extension under VSCODE_EXTENSIONS'

verify:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cargo test

check-repo: check-versions check-workflows

check-versions:
	@scripts/check-versions.sh

check-workflows:
	@scripts/check-workflows.sh

sync-docs:
	cp docs/language.md docs/runtime.md .agents/skills/dfl/references/

install: install-cli install-skill

install-cli:
	cargo install --path . --root "$(PREFIX)" --force

install-skill:
	@set -eu; \
	  src="$(CURDIR)/.agents/skills/dfl"; \
	  root="$${HOME:?HOME must be set}/.agents/skills"; \
	  dest="$$root/dfl"; \
	  if test "$$dest" -ef "$$src"; then \
	    echo "Already installed: $$dest"; \
	  elif test -L "$$dest" || test -e "$$dest"; then \
	    echo "Skipped existing path: $$dest. Compare it with $$src before replacing it." >&2; \
	  else \
	    mkdir -p "$$root"; \
	    ln -s "$$src" "$$dest"; \
	    echo "Linked: $$dest -> $$src"; \
	  fi

install-workflows:
	@set -eu; \
	  root="$${HOME:?HOME must be set}/.dfl/workflows"; \
	  for dir in "$$HOME/.dfl" "$$root" "$$root/lib"; do \
	    if test -L "$$dir" || { test -e "$$dir" && ! test -d "$$dir"; }; then \
	      echo "Expected a directory, not a symlink or file: $$dir" >&2; exit 1; \
	    fi; \
	  done; \
	  set -- examples/workflows/lib/*.dfl examples/workflows/*.dfl; \
	  for src do \
	    dest="$$root/$${src#examples/workflows/}"; \
	    if test -L "$$dest" || test -e "$$dest"; then \
	      if test -L "$$dest" || ! test -f "$$dest" || ! cmp -s "$$src" "$$dest"; then \
	        echo "Conflict: $$dest. Compare with $$src before retrying." >&2; exit 1; \
	      fi; \
	    fi; \
	  done; \
	  mkdir -p "$$root/lib"; \
	  for src do \
	    dest="$$root/$${src#examples/workflows/}"; \
	    if test -e "$$dest"; then echo "Unchanged: $$dest"; \
	    else cp -n "$$src" "$$dest"; echo "Installed: $$dest"; fi; \
	  done

install-vscode:
	@set -eu; \
	  version=$$(awk -F '"' '/^version[[:space:]]*=/ {print $$2; exit}' Cargo.toml); \
	  extension=$$(awk -F '"' '/^[[:space:]]*"version"[[:space:]]*:/ {print $$4; exit}' editors/vscode/package.json); \
	  if test -z "$$version" || test "$$version" != "$$extension"; then \
	    echo 'VS Code extension version must match Cargo.toml' >&2; exit 1; \
	  fi; \
	  root="$(VSCODE_EXTENSIONS)"; src="$(CURDIR)/editors/vscode"; \
	  link="$$root/dfl.dfl-$$version"; \
	  mkdir -p "$$root"; \
	  if test -L "$$link" && test "$$link" -ef "$$src"; then \
	    echo "Already installed: $$link"; \
	  elif test -L "$$link" || test -e "$$link"; then \
	    echo "Refusing to replace $$link" >&2; exit 1; \
	  else \
	    ln -s "$$src" "$$link"; \
	    echo "Linked: $$link -> $$src"; \
	  fi; \
	  for old in "$$root"/dfl.dfl-*; do \
	    test "$$old" != "$$link" && test -L "$$old" && test "$$old" -ef "$$src" || continue; \
	    printf '%s\n' "$${old##*/}" | grep -Eq '^dfl\.dfl-[0-9]+\.[0-9]+\.[0-9]+$$' || continue; \
	    rm "$$old"; echo "Removed old link: $$old"; \
	  done; \
	  if test -f "$$root/extensions.json" && command -v python3 >/dev/null 2>&1; then \
	    python3 -c 'import json, os, sys; path, link, version = sys.argv[1:4]; data = json.load(open(path, encoding="utf-8")); matches = [item for item in data if item.get("identifier", {}).get("id") == "dfl.dfl"]; [(item.update({"version": version, "relativeLocation": os.path.basename(link)}), item.setdefault("location", {}).__setitem__("path", link)) for item in matches]; (lambda tmp: (json.dump(data, open(tmp, "w", encoding="utf-8"), separators=(",", ":"), ensure_ascii=False), os.replace(tmp, path), print("Updated VS Code extension registry: " + path)))(path + ".tmp") if matches else None' "$$root/extensions.json" "$$link" "$$version"; \
	  fi
