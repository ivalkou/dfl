;;; dfl-mode.el --- Major mode for DFL (Dark Factory Language)  -*- lexical-binding: t; -*-

;;; Commentary:
;; Minimal mode for .dfl files based on lisp-data-mode.
;; Requires Emacs 28+ (or any version with lisp-data-mode).
;; Use a macOS or Linux terminal rather than a compilation buffer for the interactive
;; `dfl resume` session picker. Runs exit on success or failure without a keypress.

;;; Code:

(require 'lisp-mode)

(defconst dfl-keywords
  '("dfl" "agent" "run" "run-file" "bash" "return" "until" "seq" "parallel" "if"
    "log" "fail" "set" "adapter" "optional"
    "exists?" "read-file" "equal?" "starts-with?" "contains?" "not"
    "and" "or" "concat" "artifact" "output" "param"))

(defconst dfl-keyword-args
  ;; A run takes a positional prompt. :prompt is a generic run-file argument.
  '(":reads" ":writes" ":on-fail"
    ":system-prompt" ":instructions" ":restrictions" ":model"
    ":tools" ":exclude-tools" ":mcp" ":skills" ":pi-flags" ":codex-flags" ":max"
    ":on-limit" ":workspace" ":log-dir" ":models" ":agent-vars"
    ":adapter" ":command" ":flags" ":pi-command" ":agent-command" ":agent-timeout"
    ":name" ":description" ":author" ":params" ":default"))

(defun dfl--match-keyword-args (limit)
  (re-search-forward
   (concat (regexp-opt dfl-keyword-args) "\\_>") limit t))

(defvar dfl-font-lock-keywords
  `((,(regexp-opt dfl-keywords 'symbols) . font-lock-keyword-face)
    (dfl--match-keyword-args . font-lock-builtin-face)
    (":[A-Za-z_][A-Za-z0-9_-]*\\_>" . font-lock-builtin-face)))

;;;###autoload
(define-derived-mode dfl-mode lisp-data-mode "DFL"
  "Major mode for editing DFL (Dark Factory Language) files."
  (setq-local font-lock-defaults '((dfl-font-lock-keywords)))
  (setq-local comment-start ";")
  (setq-local comment-end ""))

;;;###autoload
(add-to-list 'auto-mode-alist '("\\.dfl\\'" . dfl-mode))

(provide 'dfl-mode)
;;; dfl-mode.el ends here
