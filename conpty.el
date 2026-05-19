;;; conpty.el --- ConPTY terminal support for Windows -*- lexical-binding: t; -*-

;; Copyright (C) 2024
;; Author: Emacs ConPTY
;; Version: 0.1.0
;; Package-Requires: ((emacs "26.1"))
;; Keywords: terminals, processes, windows
;; URL: https://github.com/user/emacs-conpty

;;; Commentary:

;; This package provides ConPTY (Windows Pseudo Console) support for Emacs
;; on Windows, enabling proper terminal emulation with ANSI escape sequences.
;;
;; Usage:
;;   M-x conpty        - Start a terminal with the default shell
;;   M-x conpty-run    - Run a specific command in a terminal

;;; Code:

(require 'term)

(defgroup conpty nil
  "ConPTY terminal support for Windows."
  :group 'terminals
  :prefix "conpty-")

(defcustom conpty-program nil
  "Path to the emacs-conpty executable."
  :type '(choice (const nil) file)
  :group 'conpty)

(defcustom conpty-shell nil
  "Shell to run in the ConPTY terminal."
  :type '(choice (const nil) string)
  :group 'conpty)

(defcustom conpty-default-columns 80
  "Default number of columns for the terminal."
  :type 'integer
  :group 'conpty)

(defcustom conpty-default-rows 24
  "Default number of rows for the terminal."
  :type 'integer
  :group 'conpty)

(defcustom conpty-log-file nil
  "If non-nil, path to a file where emacs-conpty appends debug logs."
  :type '(choice (const nil) file)
  :group 'conpty)

(defcustom conpty-extra-args nil
  "Additional command-line arguments passed to emacs-conpty."
  :type '(repeat string)
  :group 'conpty)

(defvar-local conpty--process nil
  "The ConPTY process for this buffer.")

(defvar-local conpty--alt-screen-bumped nil
  "Non-nil after we have nudged the child with a resize on alt-screen entry.")

(defvar-local conpty--alt-screen-redraw-sent nil
  "Non-nil after we have sent one redraw keystroke in this alt-screen session.")

(defvar conpty--resize-timer nil
  "Timer for debouncing resize events.")

(defun conpty--find-program ()
  "Find the emacs-conpty executable."
  (or conpty-program
      (executable-find "emacs-conpty")
      (let ((dir (file-name-directory (or load-file-name buffer-file-name ""))))
        (when dir
          (let ((release (expand-file-name "target/release/emacs-conpty.exe" dir))
                (debug (expand-file-name "target/debug/emacs-conpty.exe" dir)))
            (cond ((file-executable-p release) release)
                  ((file-executable-p debug) debug)))))))

(defun conpty--get-shell ()
  "Get the shell to use."
  (or conpty-shell
      (getenv "COMSPEC")
      "cmd.exe"))

(defun conpty--send-resize (proc cols rows)
  "Send resize escape sequence to PROC with COLS and ROWS."
  (when (and proc (process-live-p proc))
    (process-send-string proc (format "\e[8;%d;%dt" rows cols))))

(defun conpty--window-cols (&optional win)
  "Estimate terminal columns that fit in WIN.
`window-body-width' can undercount for term buffers in some setups,
so prefer `window-max-chars-per-line' when available."
  (let* ((win (or win (selected-window)))
         (body-cols (window-body-width win))
         (max-cols (when (fboundp 'window-max-chars-per-line)
                     (floor (window-max-chars-per-line win)))))
    (max 2 (or (and max-cols (> max-cols 0) max-cols)
               body-cols
               conpty-default-columns))))

(defun conpty--window-rows (&optional win)
  "Return terminal rows that fit in WIN."
  (let ((win (or win (selected-window))))
    (max 2 (or (window-body-height win)
               conpty-default-rows))))

(defun conpty--sync-visible-size (proc)
  "Sync PROC to the currently visible window size for its buffer.
This is needed right after creating the terminal buffer: the process is
started before `switch-to-buffer' displays it, so the initial ConPTY size
often falls back to `conpty-default-columns' / `conpty-default-rows' even
when the actual window is much wider or taller."
  (when (and proc (process-live-p proc))
    (let* ((buf (process-buffer proc))
           (win (and buf (get-buffer-window buf t)))
           (cols (if win (conpty--window-cols win) conpty-default-columns))
           (rows (if win (conpty--window-rows win) conpty-default-rows)))
      (when (buffer-live-p buf)
        (with-current-buffer buf
          (term-reset-size rows cols)))
      (conpty--send-resize proc cols rows))))

(defun conpty--force-alt-screen-redraw (proc)
  "Ask PROC to redraw once with Ctrl-L.
This works around a startup case where the first alt-screen frame arrives
but Emacs does not visibly settle until the child performs one more redraw."
  (when (and proc (process-live-p proc))
    (process-send-string proc "\C-l")))

(defun conpty--bump-resize (proc)
  "Force the child to receive a fresh WINDOW_BUFFER_SIZE_EVENT.
Full-screen apps such as vim do not redraw their status line on the
initial frame because they never see a SIGWINCH equivalent. Sending
the same size is a no-op for ConPTY; toggling rows by one forces a
real resize event. We also call `term-reset-size' so Emacs's
term-mode updates its own screen representation, which is what makes
the bottom row actually appear (the missing piece compared with the
`window-size-change-functions' path)."
  (when (and proc (process-live-p proc))
    (let* ((buf (process-buffer proc))
           (win (and buf (get-buffer-window buf t)))
           (cols (if win (conpty--window-cols win) conpty-default-columns))
           (rows (if win (conpty--window-rows win) conpty-default-rows)))
      (when (buffer-live-p buf)
        (with-current-buffer buf
          (term-reset-size (1+ rows) cols)))
      (conpty--send-resize proc cols (1+ rows))
      (run-with-timer
       0.05 nil
       (lambda (p b c r)
         (when (and p (process-live-p p))
           (when (buffer-live-p b)
             (with-current-buffer b
               (term-reset-size r c)))
           (conpty--send-resize p c r)
           ;; Mimic what M-x / M-: do for free: poke the echo area so
           ;; Emacs schedules a full redisplay pass.
           (let ((message-log-max nil))
             (message " ")
             (message nil))
           (force-window-update b)
           (redisplay t)))
       proc buf cols rows))))

(defun conpty--filter (proc str)
  "Process filter wrapper around `term-emulate-terminal'.
Detects vim/less/etc. entering the alternate screen buffer and
schedules a one-shot dummy resize so the child gets SIGWINCH and
redraws its bottom line."
  (let ((buf (process-buffer proc)))
    (when (and buf (buffer-live-p buf))
      (cond
       ((and (string-match-p "\e\\[\\?1049h" str)
             (not (buffer-local-value 'conpty--alt-screen-bumped buf)))
        (with-current-buffer buf
          (setq conpty--alt-screen-bumped t)
          (setq conpty--alt-screen-redraw-sent nil))
        ;; Windows vim.exe often emits a few blanking frames before it paints
        ;; the real first screen, so one early bump can be too soon to make
        ;; Emacs redisplay the eventual status line. Nudge once immediately
        ;; after alt-screen entry and once more after the initial paint settles.
        (run-with-timer 0.15 nil #'conpty--bump-resize proc)
        (run-with-timer 0.45 nil #'conpty--bump-resize proc)
        ;; A manual C-l inside Windows vim makes the missing status line
        ;; appear reliably, so send the same redraw automatically after the
        ;; initial flurry of blanking frames and size sync has settled.
        (run-with-timer 0.80 nil #'conpty--force-alt-screen-redraw proc))
       ((string-match-p "\e\\[\\?1049l" str)
        (with-current-buffer buf
          (setq conpty--alt-screen-bumped nil)
          (setq conpty--alt-screen-redraw-sent nil)))))
    (when (and (buffer-local-value 'conpty--alt-screen-bumped buf)
               (not (buffer-local-value 'conpty--alt-screen-redraw-sent buf)))
      (with-current-buffer buf
        (setq conpty--alt-screen-redraw-sent t))))
  (term-emulate-terminal proc str))

(defun conpty--window-size-change (_frame)
  "Handle window size change."
  (when conpty--resize-timer
    (cancel-timer conpty--resize-timer))
  (setq conpty--resize-timer
        (run-with-timer
         0.1 nil
         (lambda ()
           (dolist (buf (buffer-list))
             (when (buffer-live-p buf)
               (with-current-buffer buf
                 (when (and (derived-mode-p 'conpty-mode)
                            conpty--process
                            (process-live-p conpty--process))
                   (let* ((win (get-buffer-window buf t))
                          (cols (if win (conpty--window-cols win) conpty-default-columns))
                          (rows (if win (conpty--window-rows win) conpty-default-rows)))
                     (term-reset-size rows cols)
                     (conpty--send-resize conpty--process cols rows))))))))))

(define-derived-mode conpty-mode term-mode "ConPTY"
  "Major mode for ConPTY terminal."
  (setq-local term-suppress-hard-newline t))

(defun conpty--make-term (name shell)
  "Create a ConPTY terminal buffer NAME running SHELL."
  (let* ((conpty-exe (conpty--find-program))
         (buf (get-buffer-create name))
         (cols conpty-default-columns)
         (rows conpty-default-rows))
    (with-current-buffer buf
      (let ((win (get-buffer-window buf t)))
        (when win
          (setq cols (conpty--window-cols win))
          (setq rows (conpty--window-rows win))))

      (conpty-mode)
      (term-reset-size rows cols)

      (let* ((args (append (list "-c" (number-to-string cols)
                                 "-r" (number-to-string rows)
                                 "-s" shell)
                           (when conpty-log-file
                             (list "--log" (expand-file-name conpty-log-file)))
                           conpty-extra-args))
             (stderr-buf (get-buffer-create (format "%s<stderr>" name)))
             (process-adaptive-read-buffering nil)
             (proc (make-process
                    :name name
                    :buffer buf
                    :command (cons conpty-exe args)
                    :connection-type 'pty
                    :coding 'utf-8-unix
                    :noquery t
                    :filter #'conpty--filter
                    :sentinel #'term-sentinel
                    :stderr stderr-buf)))
        (setq conpty--process proc)
        (set-process-query-on-exit-flag proc nil)
        (goto-char (point-max))
        (set-marker (process-mark proc) (point))
        (term-char-mode)
        ;; `make-process' starts ConPTY before this buffer is visible, so its
        ;; startup size is commonly the 80x24 default. Once the buffer is
        ;; actually displayed, push the real window size back to the child.
        (run-with-timer 0.05 nil #'conpty--sync-visible-size proc)))

    (add-hook 'window-size-change-functions #'conpty--window-size-change)
    buf))

;;;###autoload
(defun conpty ()
  "Start a ConPTY terminal with the default shell."
  (interactive)
  (unless (eq system-type 'windows-nt)
    (error "ConPTY is only available on Windows"))
  (let ((program (conpty--find-program)))
    (unless program
      (error "Cannot find emacs-conpty executable. Build with `cargo build --release'"))
    (switch-to-buffer (conpty--make-term "*conpty*" (conpty--get-shell)))))

;;;###autoload
(defun conpty-run (command)
  "Run COMMAND in a ConPTY terminal."
  (interactive "sCommand: ")
  (unless (eq system-type 'windows-nt)
    (error "ConPTY is only available on Windows"))
  (let ((program (conpty--find-program)))
    (unless program
      (error "Cannot find emacs-conpty executable. Build with `cargo build --release'"))
    (let ((name (format "*conpty: %s*" (car (split-string command)))))
      (switch-to-buffer (conpty--make-term name command)))))

;;;###autoload
(defun conpty-powershell ()
  "Start PowerShell in a ConPTY terminal."
  (interactive)
  (let ((conpty-shell "powershell.exe"))
    (conpty)))

;;;###autoload
(defun conpty-pwsh ()
  "Start PowerShell Core in a ConPTY terminal."
  (interactive)
  (let ((conpty-shell "pwsh.exe"))
    (conpty)))

;;;###autoload
(defun conpty-wsl ()
  "Start WSL in a ConPTY terminal."
  (interactive)
  (let ((conpty-shell "wsl.exe"))
    (conpty)))

(provide 'conpty)
;;; conpty.el ends here
