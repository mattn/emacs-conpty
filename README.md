# emacs-conpty

Windows ConPTY (Pseudo Console) support for Emacs.

## Features

- Full ANSI escape sequence support on Windows
- Dynamic terminal resize
- Works with PowerShell, cmd.exe, WSL, and any console application

## Requirements

- Windows 10 version 1809 or later
- Emacs 26.1 or later (Windows build)
- Rust toolchain (for building)

## Building

```powershell
cargo build --release
```

The executable will be at `target/release/emacs-conpty.exe`.

## Installation

### Manual

1. Build the project
2. Copy `emacs-conpty.exe` to a directory in your PATH, or set `conpty-program`
3. Add to your init.el:

```elisp
(add-to-list 'load-path "/path/to/emacs-conpty")
(require 'conpty)

;; Optional: set default shell
(setq conpty-shell "pwsh.exe")
```

## Usage

| Command | Description |
|---------|-------------|
| `M-x conpty` | Start terminal with default shell |
| `M-x conpty-run` | Run a specific command |
| `M-x conpty-powershell` | Start Windows PowerShell |
| `M-x conpty-pwsh` | Start PowerShell Core |
| `M-x conpty-wsl` | Start WSL |

## Configuration

```elisp
;; Path to emacs-conpty.exe (auto-detected if in PATH)
(setq conpty-program "c:/path/to/emacs-conpty.exe")

;; Default shell
(setq conpty-shell "pwsh.exe")

;; Terminal size
(setq conpty-default-columns 120)
(setq conpty-default-rows 40)
```

## How It Works

```
┌─────────────┐     stdin/stdout      ┌───────────────┐      ConPTY      ┌───────────┐
│    Emacs    │ ◄──────────────────► │ emacs-conpty  │ ◄──────────────► │   Shell   │
│ (term-mode) │                       │   (proxy)     │                  │ (cmd/pwsh)│
└─────────────┘                       └───────────────┘                  └───────────┘
```

The proxy handles:
- Creating and managing the ConPTY session
- Forwarding I/O between Emacs and the shell
- Processing resize escape sequences (`ESC[8;rows;colst`)

## License

MIT
