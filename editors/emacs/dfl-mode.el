;;; dfl-mode.el --- Major mode for DFL (Dark Factory Language)  -*- lexical-binding: t; -*-

;;; Commentary:
;; Минимальный режим для файлов .dfl на основе lisp-data-mode.
;; Требует Emacs 28+ (или любую версию с lisp-data-mode).

;;; Code:

(require 'lisp-mode)

(defconst dfl-keywords
  '("dfl" "agent" "run" "run-file" "generate" "until" "seq" "parallel" "if"
    "log" "set"
    "approved?" "exists?" "contains?" "not" "and" "or" "string-append" "artifact"))

(defconst dfl-keyword-args
  '(":prompt" ":reads" ":writes" ":tools" ":max" ":on-limit"
    ":workspace" ":log-dir" ":agent-command" ":meta-agent-command" ":dry-run"))

(defun dfl--match-keyword-args (limit)
  (re-search-forward
   (concat (regexp-opt dfl-keyword-args) "\\_>") limit t))

(defvar dfl-font-lock-keywords
  `((,(regexp-opt dfl-keywords 'symbols) . font-lock-keyword-face)
    (dfl--match-keyword-args . font-lock-builtin-face)))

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
