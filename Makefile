PREFIX ?= $(HOME)/.local
VSCODE_EXTENSIONS ?= $(if $(wildcard $(HOME)/.vscode-oss),$(HOME)/.vscode-oss/extensions,$(HOME)/.vscode/extensions)

.PHONY: help verify sync-docs install install-cli install-skill install-workflows install-vscode

help:
	@printf '%s\n' 'DFL development' '' \
	  '  help               Show this list (default)' \
	  '  verify             Check Rust formatting, run Clippy and test the project' \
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
	@version=$$(awk -F '"' '/^[[:space:]]*"version"[[:space:]]*:/ {print $$4; exit}' editors/vscode/package.json); \
	  test -n "$$version" || { echo 'Missing extension version in editors/vscode/package.json' >&2; exit 1; }; \
	  link="$(VSCODE_EXTENSIONS)/dfl.dfl-$$version"; \
	  if test -e "$$link" && ! test -L "$$link"; then \
	    echo "Refusing to replace $$link" >&2; exit 1; \
	  fi; \
	  mkdir -p "$(VSCODE_EXTENSIONS)" && ln -sfn "$(CURDIR)/editors/vscode" "$$link"
