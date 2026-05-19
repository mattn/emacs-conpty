use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::SystemTime;

static LOG_FILE: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

fn log_init(path: &str) {
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = LOG_FILE.set(Mutex::new(Some(f)));
    }
}

fn log_msg(msg: &str) {
    if let Some(mu) = LOG_FILE.get() {
        if let Ok(mut g) = mu.lock() {
            if let Some(f) = g.as_mut() {
                let ts = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let _ = writeln!(f, "[{}] {}", ts, msg);
                let _ = f.flush();
            }
        }
    }
}

// Tracks the current cursor column so we can inject CRLF at the wrap point.
// ConPTY does not emit a newline when the cursor wraps past the last column;
// it just keeps emitting characters that the receiving emulator is expected
// to wrap. Emacs term-mode does not auto-wrap in this scenario, so we do it
// for it.
struct WrapTracker {
    cols: usize,
    cur_col: usize,
    state: WrapParseState,
    csi_params: Vec<u8>,
}

enum WrapParseState {
    Normal,
    AfterEsc,
    InCsi,
    InOsc,
    InOscEsc,
}

impl WrapTracker {
    fn new(cols: usize) -> Self {
        Self {
            cols,
            cur_col: 0,
            state: WrapParseState::Normal,
            csi_params: Vec::with_capacity(16),
        }
    }

    fn set_cols(&mut self, cols: usize) {
        self.cols = cols;
        if self.cur_col >= cols {
            self.cur_col = cols.saturating_sub(1);
        }
    }

    fn parse_first_int(params: &[u8], default: usize) -> usize {
        let s = std::str::from_utf8(params).unwrap_or("");
        let first = s.split(';').next().unwrap_or("");
        first.parse::<usize>().unwrap_or(default)
    }

    fn parse_first_two(params: &[u8]) -> (usize, usize) {
        let s = std::str::from_utf8(params).unwrap_or("");
        let mut it = s.split(';');
        let a = it.next().unwrap_or("").parse::<usize>().unwrap_or(1);
        let b = it.next().unwrap_or("").parse::<usize>().unwrap_or(1);
        (a, b)
    }

    fn process(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len() + input.len() / 80 + 4);
        for &b in input {
            match self.state {
                WrapParseState::Normal => match b {
                    0x1b => {
                        self.state = WrapParseState::AfterEsc;
                        out.push(b);
                    }
                    b'\r' => {
                        self.cur_col = 0;
                        out.push(b);
                    }
                    b'\n' => {
                        self.cur_col = 0;
                        out.push(b);
                    }
                    0x08 => {
                        if self.cur_col > 0 {
                            self.cur_col -= 1;
                        }
                        out.push(b);
                    }
                    0x09 => {
                        let next = ((self.cur_col / 8) + 1) * 8;
                        let cap = self.cols.saturating_sub(1).max(self.cur_col);
                        self.cur_col = next.min(cap);
                        out.push(b);
                    }
                    0x00..=0x1f => {
                        // Other control characters — pass through, no column change
                        out.push(b);
                    }
                    _ => {
                        // Printable byte (ASCII or UTF-8 fragment).
                        // Continuation bytes (0x80..=0xbf) don't advance a column.
                        let is_continuation = (b & 0xc0) == 0x80;
                        if !is_continuation {
                            if self.cols > 0 && self.cur_col >= self.cols {
                                out.push(b'\r');
                                out.push(b'\n');
                                self.cur_col = 0;
                            }
                            self.cur_col += 1;
                        }
                        out.push(b);
                    }
                },
                WrapParseState::AfterEsc => {
                    out.push(b);
                    match b {
                        b'[' => {
                            self.state = WrapParseState::InCsi;
                            self.csi_params.clear();
                        }
                        b']' => {
                            self.state = WrapParseState::InOsc;
                        }
                        _ => {
                            self.state = WrapParseState::Normal;
                        }
                    }
                }
                WrapParseState::InCsi => {
                    out.push(b);
                    if (0x30..=0x3f).contains(&b) {
                        // parameter bytes
                        self.csi_params.push(b);
                    } else if (0x40..=0x7e).contains(&b) {
                        // final byte — apply effect on cursor column if known
                        match b {
                            b'H' | b'f' => {
                                // CUP/HVP — row;col
                                let (_row, col) = Self::parse_first_two(&self.csi_params);
                                self.cur_col = col.saturating_sub(1);
                            }
                            b'C' => {
                                let n = Self::parse_first_int(&self.csi_params, 1).max(1);
                                let cap = self.cols.saturating_sub(1);
                                self.cur_col = (self.cur_col + n).min(cap);
                            }
                            b'D' => {
                                let n = Self::parse_first_int(&self.csi_params, 1).max(1);
                                self.cur_col = self.cur_col.saturating_sub(n);
                            }
                            b'G' => {
                                let n = Self::parse_first_int(&self.csi_params, 1).max(1);
                                self.cur_col = n.saturating_sub(1);
                            }
                            _ => {}
                        }
                        self.state = WrapParseState::Normal;
                    }
                }
                WrapParseState::InOsc => {
                    out.push(b);
                    if b == 0x07 {
                        self.state = WrapParseState::Normal;
                    } else if b == 0x1b {
                        self.state = WrapParseState::InOscEsc;
                    }
                }
                WrapParseState::InOscEsc => {
                    out.push(b);
                    if b == b'\\' {
                        self.state = WrapParseState::Normal;
                    } else if b != 0x1b {
                        self.state = WrapParseState::InOsc;
                    }
                }
            }
        }
        out
    }
}

// State machine that strips OSC/DCS/APC/PM/SOS sequences from a byte stream.
// These start with ESC followed by ], P, _, ^, or X, and are terminated by
// BEL (0x07) or ST (ESC \). Emacs's term-mode does not handle them and
// renders the payload as garbage text in the buffer.
enum StripState {
    Normal,
    AfterEsc,
    InString,
    InStringEsc,
}

struct OscStripper {
    state: StripState,
}

impl OscStripper {
    fn new() -> Self {
        Self {
            state: StripState::Normal,
        }
    }

    fn process(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        for &b in input {
            match self.state {
                StripState::Normal => {
                    if b == 0x1b {
                        self.state = StripState::AfterEsc;
                    } else {
                        out.push(b);
                    }
                }
                StripState::AfterEsc => match b {
                    b']' | b'P' | b'_' | b'^' | b'X' => {
                        self.state = StripState::InString;
                    }
                    0x1b => {
                        // ESC ESC — emit the first ESC, keep waiting on the second
                        out.push(0x1b);
                    }
                    _ => {
                        // Not a string-introducer, emit ESC + this byte
                        out.push(0x1b);
                        out.push(b);
                        self.state = StripState::Normal;
                    }
                },
                StripState::InString => {
                    if b == 0x07 {
                        self.state = StripState::Normal;
                    } else if b == 0x1b {
                        self.state = StripState::InStringEsc;
                    }
                    // otherwise consume silently
                }
                StripState::InStringEsc => {
                    if b == b'\\' {
                        self.state = StripState::Normal;
                    } else if b == 0x1b {
                        // stay in InStringEsc
                    } else {
                        self.state = StripState::InString;
                    }
                }
            }
        }
        out
    }
}

fn log_bytes(tag: &str, data: &[u8]) {
    if LOG_FILE.get().is_none() {
        return;
    }
    let mut s = String::new();
    for &b in data {
        match b {
            0x1b => s.push_str("\\e"),
            b'\r' => s.push_str("\\r"),
            b'\n' => s.push_str("\\n"),
            b'\t' => s.push_str("\\t"),
            0x20..=0x7e => s.push(b as char),
            _ => s.push_str(&format!("\\x{:02x}", b)),
        }
    }
    log_msg(&format!("{} ({} bytes): {}", tag, data.len(), s));
}

use winapi::ctypes::c_void;
use winapi::shared::minwindef::{DWORD, FALSE};
use winapi::shared::winerror::S_OK;
use winapi::um::consoleapi::{
    AllocConsole, ClosePseudoConsole, CreatePseudoConsole, GetConsoleMode, ResizePseudoConsole,
    SetConsoleMode,
};

const ENABLE_PROCESSED_OUTPUT: DWORD = 0x0001;
const ENABLE_WRAP_AT_EOL_OUTPUT: DWORD = 0x0002;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: DWORD = 0x0004;
use winapi::um::fileapi::{CreateFileW, GetFileType, OPEN_EXISTING};
use winapi::um::processenv::{GetStdHandle, SetStdHandle};
use winapi::um::winbase::{STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use winapi::um::winnt::{FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GENERIC_WRITE};
use winapi::um::wincon::{AttachConsole, FreeConsole, GetConsoleWindow, ATTACH_PARENT_PROCESS};
use winapi::um::fileapi::{ReadFile, WriteFile};
use winapi::um::handleapi::CloseHandle;
use winapi::um::namedpipeapi::CreatePipe;
use winapi::um::processthreadsapi::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, PROCESS_INFORMATION,
};
use winapi::um::synchapi::WaitForSingleObject;
use winapi::um::winbase::{
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE, STARTUPINFOEXW,
};
use winapi::um::wincon::COORD;
use winapi::um::wincontypes::HPCON;

const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x00020016;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (cols, rows, shell, log_path) = parse_args(&args);

    if let Some(p) = log_path.as_deref() {
        log_init(p);
        log_msg(&format!(
            "=== emacs-conpty start: shell={:?} cols={} rows={} ===",
            shell, cols, rows
        ));
    }

    if let Err(e) = run_conpty(&shell, cols, rows) {
        eprintln!("Error: {}", e);
        log_msg(&format!("FATAL: {}", e));
        std::process::exit(1);
    }
}

fn parse_args(args: &[String]) -> (i16, i16, String, Option<String>) {
    let mut cols: i16 = 80;
    let mut rows: i16 = 24;
    let mut shell = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
    let mut log_path: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-c" | "--cols" => {
                if i + 1 < args.len() {
                    cols = args[i + 1].parse().unwrap_or(80);
                    i += 1;
                }
            }
            "-r" | "--rows" => {
                if i + 1 < args.len() {
                    rows = args[i + 1].parse().unwrap_or(24);
                    i += 1;
                }
            }
            "-s" | "--shell" => {
                if i + 1 < args.len() {
                    shell = args[i + 1].clone();
                    i += 1;
                }
            }
            "--log" => {
                if i + 1 < args.len() {
                    log_path = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "-h" | "--help" => {
                println!("emacs-conpty - ConPTY proxy for Emacs");
                println!();
                println!("Usage: emacs-conpty [OPTIONS]");
                println!();
                println!("Options:");
                println!("  -c, --cols <N>    Terminal columns (default: 80)");
                println!("  -r, --rows <N>    Terminal rows (default: 24)");
                println!("  -s, --shell <CMD> Shell to run (default: $COMSPEC or cmd.exe)");
                println!("  --log <FILE>      Append debug log to FILE");
                println!("  -h, --help        Show this help");
                std::process::exit(0);
            }
            _ => {
                shell = args[i..].join(" ");
                break;
            }
        }
        i += 1;
    }

    (cols, rows, shell, log_path)
}

fn diag_handle(name: &str, h: *mut c_void) {
    unsafe {
        let ft = GetFileType(h);
        let mut mode: DWORD = 0;
        let console_mode_ok = GetConsoleMode(h, &mut mode);
        let ft_name = match ft {
            0 => "UNKNOWN",
            1 => "DISK",
            2 => "CHAR",
            3 => "PIPE",
            _ => "OTHER",
        };
        log_msg(&format!(
            "{}: handle={:?} type={}({}) console_mode_ok={} mode=0x{:08x}",
            name, h, ft, ft_name, console_mode_ok, mode
        ));
    }
}

fn run_conpty(shell: &str, cols: i16, rows: i16) -> io::Result<()> {
    unsafe {
        log_msg(&format!("GetConsoleWindow before: {:?}", GetConsoleWindow()));
        diag_handle("STDIN  before", GetStdHandle(STD_INPUT_HANDLE));
        diag_handle("STDOUT before", GetStdHandle(STD_OUTPUT_HANDLE));
        diag_handle("STDERR before", GetStdHandle(STD_ERROR_HANDLE));
        for k in ["TERM", "PROMPT", "COMSPEC", "PATHEXT", "INSIDE_EMACS"] {
            if let Ok(v) = std::env::var(k) {
                log_msg(&format!("env {}={}", k, v));
            } else {
                log_msg(&format!("env {} (unset)", k));
            }
        }

        // Ensure we have a console. When emacs-conpty is launched from a
        // GUI Emacs via make-process, no console is attached, and
        // CreatePseudoConsole / cmd.exe behave erratically (cmd produces no
        // output). Detach any inherited console first, then allocate a fresh
        // hidden console so ConPTY has a stable environment to work against.
        FreeConsole();
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            let alloc_ok = AllocConsole();
            log_msg(&format!("AllocConsole result={}", alloc_ok));
        } else {
            log_msg("AttachConsole(ATTACH_PARENT_PROCESS) ok");
        }
        log_msg(&format!("GetConsoleWindow after: {:?}", GetConsoleWindow()));
        diag_handle("STDIN  after", GetStdHandle(STD_INPUT_HANDLE));
        diag_handle("STDOUT after", GetStdHandle(STD_OUTPUT_HANDLE));
        diag_handle("STDERR after", GetStdHandle(STD_ERROR_HANDLE));

        // Save original pipe handles for reader/writer threads — those still
        // need to talk to Emacs over the original pipes.
        let orig_stdin = GetStdHandle(STD_INPUT_HANDLE);
        let orig_stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        let orig_stderr = GetStdHandle(STD_ERROR_HANDLE);

        // Open the attached console's CONIN$/CONOUT$ and install them as the
        // process-wide standard handles. When CreatePseudoConsole spins up
        // conhost, it inspects these; if they're pipes (as they are when
        // launched from Emacs via make-process), the resulting ConPTY never
        // delivers cmd.exe's output. Swapping them to real console handles
        // makes ConPTY behave the same as a PowerShell-launched invocation.
        let conin_name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
        let conout_name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
        let conin = CreateFileW(
            conin_name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null_mut(),
            OPEN_EXISTING,
            0,
            null_mut(),
        );
        let conout = CreateFileW(
            conout_name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null_mut(),
            OPEN_EXISTING,
            0,
            null_mut(),
        );
        log_msg(&format!("opened CONIN$={:?} CONOUT$={:?}", conin, conout));
        SetStdHandle(STD_INPUT_HANDLE, conin);
        SetStdHandle(STD_OUTPUT_HANDLE, conout);
        SetStdHandle(STD_ERROR_HANDLE, conout);
        diag_handle("STDIN  swapped", GetStdHandle(STD_INPUT_HANDLE));
        diag_handle("STDOUT swapped", GetStdHandle(STD_OUTPUT_HANDLE));

        // Create pipes for PTY I/O
        let mut pty_input_read = null_mut();
        let mut pty_input_write = null_mut();
        let mut pty_output_read = null_mut();
        let mut pty_output_write = null_mut();

        if CreatePipe(&mut pty_input_read, &mut pty_input_write, null_mut(), 0) == FALSE {
            return Err(io::Error::last_os_error());
        }
        if CreatePipe(&mut pty_output_read, &mut pty_output_write, null_mut(), 0) == FALSE {
            return Err(io::Error::last_os_error());
        }

        // Create pseudo console
        let size = COORD { X: cols, Y: rows };
        let mut hpc: HPCON = null_mut();
        let hr = CreatePseudoConsole(size, pty_input_read, pty_output_write, 0, &mut hpc);
        if hr != S_OK {
            eprintln!("CreatePseudoConsole failed: HRESULT=0x{:08X}", hr as u32);
            return Err(io::Error::from_raw_os_error(hr));
        }

        // Close handles that are now owned by the pseudo console
        CloseHandle(pty_input_read);
        CloseHandle(pty_output_write);

        // Create process attribute list
        let mut attr_list_size: usize = 0;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_list_size);

        let mut attr_list_buf: Vec<u8> = vec![0; attr_list_size];
        let attr_list = attr_list_buf.as_mut_ptr() as *mut _;

        if InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_list_size) == FALSE {
            return Err(io::Error::last_os_error());
        }

        // Associate pseudo console with the process
        if UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
            hpc as *mut _,
            size_of::<HPCON>(),
            null_mut(),
            null_mut(),
        ) == FALSE
        {
            return Err(io::Error::last_os_error());
        }

        // Setup startup info
        let mut si: STARTUPINFOEXW = std::mem::zeroed();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as DWORD;
        si.lpAttributeList = attr_list;

        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

        // Quote the exe path in the command line so cmd.exe doesn't reinterpret
        // forward slashes (e.g. "C:/Windows/System32/cmd.exe") as switches.
        // Pass lpApplicationName=NULL so Windows performs its normal PATH search
        // on the first (quoted) token — that lets relative names like "wsl.exe"
        // resolve without forcing callers to provide absolute paths.
        let (exe_path, rest) = match shell.find(|c: char| c.is_whitespace()) {
            Some(idx) => (&shell[..idx], shell[idx..].trim_start()),
            None => (shell, ""),
        };
        let exe_path_win = exe_path.replace('/', "\\");
        let cmd_string = if rest.is_empty() {
            format!("\"{}\"", exe_path_win)
        } else {
            format!("\"{}\" {}", exe_path_win, rest)
        };
        log_msg(&format!("CreateProcessW: cmdline={:?}", cmd_string));

        let mut cmd: Vec<u16> = cmd_string.encode_utf16().chain(std::iter::once(0)).collect();

        // Build an explicit environment block so we can override TERM. Emacs
        // sets TERM=dumb on processes it spawns, which cascades into the shell
        // we start under ConPTY and disables colors / TUIs. Replace it with a
        // value that advertises a real VT-capable terminal.
        let mut env_pairs: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("TERM"))
            .collect();
        env_pairs.push(("TERM".to_string(), "xterm-256color".to_string()));
        let mut env_block: Vec<u16> = Vec::new();
        for (k, v) in &env_pairs {
            env_block.extend(format!("{}={}", k, v).encode_utf16());
            env_block.push(0);
        }
        env_block.push(0);

        // Create the process
        if CreateProcessW(
            null_mut(),
            cmd.as_mut_ptr(),
            null_mut(),
            null_mut(),
            FALSE,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_mut_ptr() as *mut _,
            null_mut(),
            &mut si.StartupInfo,
            &mut pi,
        ) == FALSE
        {
            let err = io::Error::last_os_error();
            eprintln!("CreateProcessW failed: {}", err);
            DeleteProcThreadAttributeList(attr_list);
            return Err(err);
        }
        eprintln!("Process started successfully: {:?}", shell);
        log_msg(&format!(
            "CreateProcessW ok: pid={} shell={:?}",
            pi.dwProcessId, shell
        ));

        DeleteProcThreadAttributeList(attr_list);
        CloseHandle(pi.hThread);

        // Restore the original (pipe) standard handles so reader/writer
        // threads talk back to Emacs over the pipes they were started with.
        SetStdHandle(STD_INPUT_HANDLE, orig_stdin);
        SetStdHandle(STD_OUTPUT_HANDLE, orig_stdout);
        SetStdHandle(STD_ERROR_HANDLE, orig_stderr);
        diag_handle("STDIN  restored", GetStdHandle(STD_INPUT_HANDLE));
        diag_handle("STDOUT restored", GetStdHandle(STD_OUTPUT_HANDLE));

        // If our stdout is a real console (e.g. launched from PowerShell or
        // cmd directly, not via Emacs's make-process pipes), ConPTY's output
        // assumes the receiver supports VT100 escapes and column-N+1
        // auto-wrap. After AttachConsole/AllocConsole, those modes may be
        // back at the legacy defaults — force them on so wrap-around lines
        // don't get concatenated into one long row.
        let mut out_mode: DWORD = 0;
        if GetConsoleMode(orig_stdout, &mut out_mode) != 0 {
            let new_mode = out_mode
                | ENABLE_PROCESSED_OUTPUT
                | ENABLE_WRAP_AT_EOL_OUTPUT
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
            SetConsoleMode(orig_stdout, new_mode);
            log_msg(&format!(
                "stdout console mode: old=0x{:x} new=0x{:x}",
                out_mode, new_mode
            ));
        }
        if !conin.is_null() {
            CloseHandle(conin);
        }
        if !conout.is_null() {
            CloseHandle(conout);
        }

        let running = Arc::new(AtomicBool::new(true));
        let shared_cols = Arc::new(AtomicUsize::new(cols as usize));

        // Reader thread: PTY output -> stdout
        let output_handle = pty_output_read as usize;
        let running_reader = running.clone();
        let shared_cols_reader = shared_cols.clone();
        let reader_thread = thread::spawn(move || {
            let output_handle = output_handle as *mut c_void;
            let mut buf = [0u8; 4096];
            let mut stdout = io::stdout();
            let mut stripper = OscStripper::new();
            let mut wrapper = WrapTracker::new(cols as usize);
            log_msg("reader: started");

            while running_reader.load(Ordering::Relaxed) {
                let mut bytes_read: DWORD = 0;
                let result = ReadFile(
                    output_handle,
                    buf.as_mut_ptr() as *mut _,
                    buf.len() as DWORD,
                    &mut bytes_read,
                    null_mut(),
                );

                if result == FALSE {
                    log_msg(&format!(
                        "reader: ReadFile failed err={}",
                        io::Error::last_os_error()
                    ));
                    break;
                }
                if bytes_read == 0 {
                    log_msg("reader: ReadFile returned 0 bytes (EOF)");
                    break;
                }

                log_bytes("reader: PTY raw", &buf[..bytes_read as usize]);
                let stripped = stripper.process(&buf[..bytes_read as usize]);
                wrapper.set_cols(shared_cols_reader.load(Ordering::Relaxed));
                let wrapped = wrapper.process(&stripped);
                log_bytes("reader: ->stdout", &wrapped);

                if wrapped.is_empty() {
                    continue;
                }

                if let Err(e) = stdout.write_all(&wrapped) {
                    log_msg(&format!("reader: stdout write failed: {}", e));
                    break;
                }
                let _ = stdout.flush();
            }
            log_msg("reader: exiting");
        });

        // Writer thread: stdin -> PTY input
        let input_handle = pty_input_write as usize;
        let hpc_copy = hpc as usize;
        let running_writer = running.clone();
        let shared_cols_writer = shared_cols.clone();
        let writer_thread = thread::spawn(move || {
            let input_handle = input_handle as *mut c_void;
            let hpc_copy = hpc_copy as HPCON;
            let mut stdin = io::stdin();
            let mut buf = [0u8; 4096];
            log_msg("writer: started");

            while running_writer.load(Ordering::Relaxed) {
                match stdin.read(&mut buf) {
                    Ok(0) => {
                        log_msg("writer: stdin EOF");
                        break;
                    }
                    Ok(n) => {
                        log_bytes("writer: stdin->", &buf[..n]);
                        if let Some(remaining) =
                            process_escape_sequences(&buf[..n], hpc_copy, &shared_cols_writer)
                        {
                            if !remaining.is_empty() {
                                let mut written: DWORD = 0;
                                let result = WriteFile(
                                    input_handle,
                                    remaining.as_ptr() as *const _,
                                    remaining.len() as DWORD,
                                    &mut written,
                                    null_mut(),
                                );
                                if result == FALSE {
                                    log_msg(&format!(
                                        "writer: WriteFile failed err={}",
                                        io::Error::last_os_error()
                                    ));
                                    break;
                                }
                                log_msg(&format!(
                                    "writer: WriteFile ok ({} of {} bytes)",
                                    written,
                                    remaining.len()
                                ));
                            } else {
                                log_msg("writer: all bytes consumed by escape parser");
                            }
                        }
                    }
                    Err(e) => {
                        log_msg(&format!("writer: stdin read error: {}", e));
                        break;
                    }
                }
            }
            log_msg("writer: exiting");
        });

        // Wait for process to exit
        WaitForSingleObject(pi.hProcess, INFINITE);

        let mut exit_code: DWORD = 0;
        GetExitCodeProcess(pi.hProcess, &mut exit_code);
        log_msg(&format!(
            "child exited: pid={} exit_code={} (0x{:08X})",
            pi.dwProcessId, exit_code, exit_code
        ));

        running.store(false, Ordering::Relaxed);

        ClosePseudoConsole(hpc);
        CloseHandle(pi.hProcess);
        CloseHandle(pty_input_write);
        CloseHandle(pty_output_read);

        let _ = reader_thread.join();
        let _ = writer_thread.join();

        std::process::exit(exit_code as i32);
    }
}

fn process_escape_sequences(
    data: &[u8],
    hpc: HPCON,
    shared_cols: &AtomicUsize,
) -> Option<Vec<u8>> {
    let mut result = Vec::new();
    let mut i = 0;

    while i < data.len() {
        // Check for resize sequence: ESC[8;rows;colst
        if data[i] == 0x1b && i + 1 < data.len() && data[i + 1] == b'[' {
            if let Some((cols, rows, end)) = parse_resize_sequence(&data[i..]) {
                log_msg(&format!("resize: {}x{}", cols, rows));
                shared_cols.store(cols as usize, Ordering::Relaxed);
                unsafe {
                    let size = COORD { X: cols, Y: rows };
                    ResizePseudoConsole(hpc, size);
                }
                i += end;
                continue;
            }
        }
        result.push(data[i]);
        i += 1;
    }

    Some(result)
}

fn parse_resize_sequence(data: &[u8]) -> Option<(i16, i16, usize)> {
    // ESC[8;rows;colst
    if data.len() < 6 || data[0] != 0x1b || data[1] != b'[' {
        return None;
    }

    if data[2] != b'8' || data[3] != b';' {
        return None;
    }

    let mut i = 4;
    let mut rows: i16 = 0;
    while i < data.len() && data[i].is_ascii_digit() {
        rows = rows * 10 + (data[i] - b'0') as i16;
        i += 1;
    }

    if i >= data.len() || data[i] != b';' {
        return None;
    }
    i += 1;

    let mut cols: i16 = 0;
    while i < data.len() && data[i].is_ascii_digit() {
        cols = cols * 10 + (data[i] - b'0') as i16;
        i += 1;
    }

    if i >= data.len() || data[i] != b't' {
        return None;
    }

    Some((cols, rows, i + 1))
}
