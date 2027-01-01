;;; dfl-mode.el --- Major mode for DFL (Dark Factory Language)  -*- lexical-binding: t; -*-

;;; Commentary:
;; Use M-! dfl version to check which CLI release Emacs finds.
;; Use dfl view FILE in a terminal to open a flowchart.
;; Press v to switch between Graph and Tree.
;; Use M-! dfl view FILE --output tree for a static preview, or --output json.
;; Use M-! dfl help fmt to see formatter options.
;; Use M-! dfl doctor to check the local setup without running a workflow.
;; Minimal mode for .dfl files based on lisp-data-mode.
;; Requires Emacs 28+ (or any version with lisp-data-mode).
;; Use a macOS or Linux terminal rather than a compilation buffer for the interactive
;; `dfl resume` session picker.
;; In the interactive dashboard, Esc closes Details and Ctrl+C interrupts
;; active work. After success, failure or interruption, the dashboard stays
;; open. Press q or Ctrl+C to exit. Noninteractive runs do not wait for a keypress.

;;; Code:

(require 'lisp-mode)

(defconst dfl-keywords
  '("dfl" "agent" "include" "spec" "section" "file" "validate" "gate" "run" "run-file" "shell" "run-script" "return" "until" "for-in" "seq" "parallel" "if"
    "log" "fail" "set" "adapter" "optional"
    "test" "fixture" "mock" "mock-shell" "mock-script" "mock-gate" "mock-run" "mock-file"
    "real-script" "real-shell" "expect"
    "exists?" "read-file" "equal?" "starts-with?" "contains?" "selected?" "not"
    "and" "or" "concat" "artifact" "output" "param"))

(defconst dfl-keyword-args
  ;; A run takes a positional prompt. :prompt is a generic run-file argument.
  '(":reads" ":writes" ":on-fail" ":on-revise" ":on-reject" ":spec" ":retries"
    ":format" ":schema" ":title" ":sections" ":required" ":nonempty" ":min-items" ":enum"
    ":system-prompt" ":instructions" ":restrictions" ":model"
    ":tools" ":exclude-tools" ":mcp" ":skills" ":pi-flags" ":codex-flags" ":max" ":parallel"
    ":on-limit" ":timeout" ":env" ":args" ":interpreter" ":workspace" ":log-dir" ":auto-apply" ":diff-command" ":format-width" ":models" ":agent-vars"
    ":notifications" ":bell"
    ":adapter" ":command" ":flags" ":pi-command" ":agent-command" ":agent-timeout" ":bash-timeout"
    ":type" ":hidden" ":isolate" ":name" ":description" ":author" ":params" ":default"
    ":workflow" ":output" ":outputs" ":error" ":status" ":calls" ":order" ":return" ":artifact"
    ":choices" ":recommended" ":multiple" ":custom" ":select"
    ":decision" ":comment" ":responses" ":integration" ":prompt-contains"
    ":file" ":file-contains" ":artifact-contains" ":exists" ":absent"))

(defun dfl--match-keyword-args (limit)
  (re-search-forward
   (concat (regexp-opt dfl-keyword-args) "\\_>") limit t))

(defvar dfl-font-lock-keywords
  `((,(regexp-opt dfl-keywords 'symbols) . font-lock-keyword-face)
    ("#\"\\(?:\\\\.\\|[^\"\\\\\n]\\)*\"" . font-lock-string-face)
    (":decision[[:space:]]+\\(approve\\|reject\\|revise\\)\\_>" 1 font-lock-constant-face)
    (":status[[:space:]]+\\(rejected\\)\\_>" 1 font-lock-constant-face)
    (":notifications[[:space:]]+\\(auto\\|native\\|terminal\\|off\\)\\_>" 1 font-lock-constant-face)
    (dfl--match-keyword-args . font-lock-builtin-face)
    (":[A-Za-z_][A-Za-z0-9_-]*\\_>" . font-lock-builtin-face)))

(defun dfl--syntax-blocks (start end)
  "Mark raw block delimiters between START and END as string fences."
  (goto-char start)
  (while (re-search-forward "\"\"\"\r?\n" end t)
    (let ((open (match-beginning 0)))
      (unless (save-excursion (nth 8 (syntax-ppss open)))
        (put-text-property open (1+ open) 'syntax-table (string-to-syntax "|"))
        (if (re-search-forward "^[ \t]*\"\"\"\\(?:[[:space:]();]\\|$\\)" end t)
            (progn
              (goto-char (match-beginning 0))
              (search-forward "\"\"\"")
              (put-text-property (1- (point)) (point) 'syntax-table (string-to-syntax "|")))
          (goto-char end))))))

(defvar dfl-format-on-save nil
  "If non-nil, format DFL buffers before saving.")

(defun dfl-format-buffer ()
  "Replace the buffer only if `dfl fmt --stdin' succeeds."
  (interactive)
  (barf-if-buffer-read-only)
  (save-restriction
    (widen)
    (let ((output (generate-new-buffer " *dfl fmt*"))
          (errors (make-temp-file "dfl-fmt"))
          (coding-system-for-read 'utf-8-unix)
          (coding-system-for-write
           (if (eq (coding-system-eol-type buffer-file-coding-system) 1)
               'utf-8-dos 'utf-8-unix)))
      (unwind-protect
          (let ((status (call-process-region (point-min) (point-max) "dfl" nil
                                             (list output errors) nil "fmt" "--stdin")))
            (unless (and (equal status 0)
                         (or (> (buffer-size output) 0)
                             (save-excursion (goto-char (point-min)) (not (re-search-forward "\\S-" nil t)))))
              (user-error "dfl fmt failed: %s"
                          (with-temp-buffer (insert-file-contents errors) (buffer-string))))
            (replace-buffer-contents output))
        (kill-buffer output)
        (delete-file errors)))))

(defun dfl--before-save ()
  (when dfl-format-on-save (dfl-format-buffer)))

;;;###autoload
(define-derived-mode dfl-mode lisp-data-mode "DFL"
  "Major mode for editing DFL (Dark Factory Language) files."
  (setq-local font-lock-defaults '((dfl-font-lock-keywords)))
  (setq-local syntax-propertize-function #'dfl--syntax-blocks)
  ;; An edited delimiter can change every subsequent block boundary.
  (setq-local syntax-propertize-extend-region-functions
              (list (lambda (start end)
                      (unless (and (= start (point-min)) (= end (point-max)))
                        (cons (point-min) (point-max))))))
  (add-hook 'before-save-hook #'dfl--before-save nil t)
  (setq-local comment-start ";")
  (setq-local comment-end ""))

;;;###autoload
(add-to-list 'auto-mode-alist '("\\.dfl\\'" . dfl-mode))

(provide 'dfl-mode)
;;; dfl-mode.el ends here
