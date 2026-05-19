# emacs-conpty

Windows ConPTY (Pseudo Console) support for Emacs.

A small Rust executable bridges a child shell running under ConPTY to
Emacs over a pipe, and a companion `conpty.el` wires that into Emacs's
built-in `term-mode`.

## Features

- ANSI/VT escape sequence support on Windows via real ConPTY
- Dynamic terminal resize tracking
- Works with PowerShell, cmd.exe, WSL, and any console application
- Spawns correctly even from a GUI Emacs (handles the lack of an
  attached console on the parent process)

## Requirements

- Windows 10 version 1809 or later
- Emacs 26.1 or later (Windows build)
- Rust toolchain (for building)

## Building

```powershell
cargo build --release
```

The executable is produced at `target/release/emacs-conpty.exe`.

## Installation

1. Build the project.
2. Either copy `emacs-conpty.exe` to a directory on your `PATH`, or
   set `conpty-program` to point at it.
3. Add to your init.el:

```elisp
(add-to-list 'load-path "C:/path/to/emacs-conpty")
(require 'conpty)

;; Optional: set the default shell
(setq conpty-shell "wsl.exe")
```

If `conpty.el` and the Rust source live in the same directory,
`conpty.el` will auto-detect `target/release/emacs-conpty.exe` and
`target/debug/emacs-conpty.exe` without `conpty-program` being set.

## Usage

| Command | Description |
|---------|-------------|
| `M-x conpty` | Start the default shell (`conpty-shell` or `%COMSPEC%`) |
| `M-x conpty-run` | Run a specific command in a terminal |
| `M-x conpty-powershell` | Start Windows PowerShell |
| `M-x conpty-pwsh` | Start PowerShell Core |
| `M-x conpty-wsl` | Start WSL |

The buffer uses `term-mode` in char mode, so most keystrokes go
straight to the child. Use `C-c C-j` / `C-c C-k` to switch between
line and char modes.

## Configuration

```elisp
;; Path to emacs-conpty.exe (auto-detected if next to conpty.el or on PATH)
(setq conpty-program "C:/path/to/emacs-conpty.exe")

;; Default shell. A bare executable name is resolved via PATH; you can
;; also pass arguments inline.
(setq conpty-shell "wsl.exe")
(setq conpty-shell "C:/Windows/System32/cmd.exe /D")

;; Fallback size when no window is available yet
(setq conpty-default-columns 80)
(setq conpty-default-rows 24)

;; Append low-level proxy diagnostics to FILE
(setq conpty-log-file "C:/tmp/conpty.log")

;; Extra args passed verbatim to emacs-conpty.exe
(setq conpty-extra-args nil)
```

## Standalone usage

`emacs-conpty.exe` is also usable from a regular console without Emacs:

```
emacs-conpty [OPTIONS]

  -c, --cols <N>    Terminal columns (default: 80)
  -r, --rows <N>    Terminal rows (default: 24)
  -s, --shell <CMD> Shell to run (default: %COMSPEC% or cmd.exe)
  --log <FILE>      Append debug log to FILE
  -h, --help        Show this help
```

When launched directly from a real console (cmd / PowerShell / Windows
Terminal), the proxy forwards ConPTY output to the parent console and
takes its keystrokes from stdin. This is mostly useful for debugging
the proxy itself.

## How it works

```
┌─────────────┐     stdin/stdout      ┌───────────────┐      ConPTY      ┌───────────┐
│    Emacs    │ ◄──────────────────► │ emacs-conpty  │ ◄──────────────► │   Shell   │
│ (term-mode) │                       │   (proxy)     │                  │ (pwsh/wsl)│
└─────────────┘                       └───────────────┘                  └───────────┘
```

The proxy:

- Creates and manages the ConPTY session and the child process.
- Forwards I/O between Emacs and the shell.
- Recognises the `ESC[8;rows;colst` resize escape sent by `conpty.el`
  on window-size changes and calls `ResizePseudoConsole` accordingly.
- Strips OSC / DCS / APC / PM / SOS string sequences that Emacs's
  `term-mode` would otherwise render as literal text.
- Tracks the cursor column and injects a `CRLF` at column N because
  ConPTY does not emit a newline at the wrap point and `term-mode`
  does not auto-wrap on its own.

## License

MIT
