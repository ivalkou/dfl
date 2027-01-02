PREFIX ?= $(HOME)/.local
VSCODE_EXTENSIONS ?= $(if $(wildcard $(HOME)/.vscode-oss),$(HOME)/.vscode-oss/extensions,$(HOME)/.vscode/extensions)

.PHONY: help verify check-repo check-versions check-workflows sync-docs install install-cli install-skill install-context uninstall-context install-workflows install-vscode

help:
	@printf '%s\n' 'DFL development' '' \
	  '  help               Show this list (default)' \
	  '  verify             Check formatting, lints, tests, versions and workflows' \
	  '  check-repo         Run version and workflow checks' \
	  '  check-versions     Check versions in Cargo, skill and VS Code' \
	  '  check-workflows    Check DFL files, mocks and the examples index' \
	  '  sync-docs          Copy the language and runtime docs into the DFL skill' \
	  '  install            Install the CLI and link the DFL authoring skill' \
	  '  install-cli        Install only the CLI under PREFIX (default: ~/.local)' \
	  '  install-skill      Link the skill to ~/.agents/skills/dfl' \
	  '  install-context    Add global DFL suggestions (AGENT=pi|codex|all, default all)' \
	  '  uninstall-context  Remove managed suggestions for the selected agents' \
	  '  install-workflows  Copy starter workflows and library to ~/.dfl/workflows' \
	  '  install-vscode     Link the extension under VSCODE_EXTENSIONS'

verify: check-workflows
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cargo test

check-repo: check-versions check-workflows

check-versions:
	@scripts/check-versions.sh

check-workflows: examples/README.md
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

install-context uninstall-context:
	@set -eu; \
	  tmp=$$(mktemp -d); trap 'rm -rf "$$tmp"' EXIT; \
	  rustc --edition 2021 scripts/context.rs -o "$$tmp/context"; \
	  "$$tmp/context" "$@"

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
	  set --; \
	  for old in "$$root"/dfl.dfl-*; do \
	    test "$$old" != "$$link" && test -L "$$old" && test "$$old" -ef "$$src" || continue; \
	    printf '%s\n' "$${old##*/}" | grep -Eq '^dfl\.dfl-[0-9]+\.[0-9]+\.[0-9]+$$' || continue; \
	    set -- "$$@" "$$old"; \
	  done; \
	  if test -f "$$root/extensions.json"; then \
	    if ! command -v python3 >/dev/null 2>&1; then \
	      echo 'Warning: Python 3 not found. Skipping extensions.json update and keeping old links.' >&2; \
	      exit 0; \
	    fi; \
	    python3 scripts/update-vscode-registry.py "$$root/extensions.json" "$$version" "$$link" "$$@"; \
	  fi; \
	  for old do \
	    test -L "$$old" && test "$$old" -ef "$$src" || continue; \
	    rm "$$old"; echo "Removed old link: $$old"; \
	  done
