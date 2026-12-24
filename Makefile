PREFIX ?= $(HOME)/.local
VSCODE_EXTENSIONS ?= $(if $(wildcard $(HOME)/.vscode-oss),$(HOME)/.vscode-oss/extensions,$(HOME)/.vscode/extensions)

.PHONY: install install-vscode

install:
	cargo install --path . --root "$(PREFIX)" --force

install-vscode:
	mkdir -p "$(VSCODE_EXTENSIONS)"
	ln -sfn "$(CURDIR)/editors/vscode" "$(VSCODE_EXTENSIONS)/dfl.dfl-0.2.0"
