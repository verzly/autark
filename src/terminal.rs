use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use anyhow::{Context, bail, Result};
use tauri::Emitter;

use crate::tools;

/// Autark's own tools come first, so the shell has mise, git and every installed tool by name.
fn autark_path(root: &Path) -> OsString {
    let mut dirs = vec![
        root.join("bin"),
        root.join("runtime").join("mise-data").join("shims"),
    ];
    dirs.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(dirs).unwrap_or_default()
}

/// `system` is Autark's own default: bash when git brought one, PowerShell otherwise.
fn selected(requested: &str, shells: &tools::TerminalInfo) -> &'static str {
    match requested {
        "powershell" => "powershell",
        "cmd" => "cmd",
        "bash" if shells.bash.is_some() => "bash",
        "sh" if shells.sh.is_some() => "sh",
        _ if shells.bash.is_some() && requested == "system" => "bash",
        _ => "powershell",
    }
}

/// PowerShell prints the banner for every shell, so one code path colours all of them.
fn banner(root: &Path) -> Vec<String> {
    let line = |code: u8, text: String| {
        format!("Write-Host \"$e[38;5;{code}m{text}$e[0m\"")
    };
    vec![
        "$e=[char]27".to_string(),
        line(110, format!("Autark v{}", env!("CARGO_PKG_VERSION"))),
        line(245, format!("Autark terminal · {}", root.display())),
        line(245, "AGPL-3.0 · github.com/verzly/autark".to_string()),
        line(
            245,
            "© 2026 rozsazoltan · apps, tools and settings stay in this folder".to_string(),
        ),
        line(240, "Autark bin and mise shims are on PATH".to_string()),
    ]
}

/// A script file keeps the shell command out of nested cmd quoting.
fn launcher(root: &Path, shell: &str, shells: &tools::TerminalInfo) -> Result<PathBuf> {
    let dir = root.join("runtime").join("terminal");
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let path = dir.join("start.ps1");
    let mut lines = banner(root);
    match shell {
        "bash" | "sh" => {
            let exe = if shell == "bash" {
                shells.bash.clone()
            } else {
                shells.sh.clone()
            }
            .context("that shell is not available")?;
            // -i keeps the shell interactive; without it it may exit on the spot.
            lines.push(format!("& '{exe}' -i"));
        }
        "cmd" => {
            lines.push("Write-Host ''".to_string());
            lines.push("cmd.exe".to_string());
        }
        // bash and sh already leave a blank line before their prompt.
        _ => lines.push("Write-Host ''".to_string()),
    }
    // Windows PowerShell reads a .ps1 without a BOM as ANSI, which mangles · and ©.
    fs::write(&path, format!("\u{feff}{}\r\n", lines.join("\r\n")))
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

/// Opens a console window that prints the banner and then runs the chosen shell.
pub fn open(root: &Path, requested: &str, shells: &tools::TerminalInfo) -> Result<()> {
    let shell = selected(requested, shells);
    let script = launcher(root, shell, shells)?;
    let interactive = shell == "powershell";
    // `start` opens the console window with clean handles; Autark itself never needs one.
    let mut command = Command::new("cmd.exe");
    command.args(["/C", "start", "", "powershell.exe", "-NoLogo"]);
    if interactive {
        command.arg("-NoExit");
    }
    command.arg("-File").arg(&script);
    tools::environment(&mut command, root);
    command
        .env("PATH", autark_path(root))
        .env("AUTARK_ROOT", root)
        .current_dir(root)
        // cmd itself stays invisible; `start` gives the shell its own window.
        .creation_flags(0x0800_0000);
    command.spawn().context("cannot open the terminal")?;
    Ok(())
}

/// Banner and a clean environment: both windows look like the Autark terminal.
fn head(root: &Path, command: &Command) -> Vec<String> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let envs = command.get_envs().collect::<Vec<_>>();
    let mut lines = vec!["$ErrorActionPreference = 'Continue'".to_string()];
    lines.extend(banner(root));
    // A source-level empty line prints nothing; the terminal keeps a blank line here.
    lines.push("Write-Host ''".to_string());
    // apply_environment clears the environment and always sets PATH.
    // shortcut: a command that sets PATH without clearing loses nothing here.
    if envs
        .iter()
        .any(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("PATH"))
    {
        lines.push(
            "Get-ChildItem env: | ForEach-Object { Remove-Item \"env:$($_.Name)\" -ErrorAction SilentlyContinue }"
                .to_string(),
        );
    }
    for (key, value) in envs {
        let value = value.map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
        // SetEnvironmentVariable, because names such as ProgramFiles(x86) are not valid $env: names.
        lines.push(format!(
            "[Environment]::SetEnvironmentVariable({}, {}, 'Process')",
            quote(&key.to_string_lossy()),
            quote(&value)
        ));
    }
    if let Some(cwd) = command.get_current_dir() {
        lines.push(format!("Set-Location -LiteralPath {}", quote(&cwd.to_string_lossy())));
    }
    lines
}

/// The program and its arguments as one PowerShell call.
fn call(command: &Command) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let mut call = quote(&command.get_program().to_string_lossy());
    for arg in command.get_args() {
        call.push(' ');
        call.push_str(&quote(&arg.to_string_lossy()));
    }
    call
}

fn write_script(root: &Path, name: &str, lines: &[String]) -> Result<PathBuf> {
    let dir = root.join("runtime").join("terminal");
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let script = dir.join(format!("{name}.ps1"));
    fs::write(&script, format!("\u{feff}{}\r\n", lines.join("\r\n")))
        .with_context(|| format!("cannot write {}", script.display()))?;
    Ok(script)
}

fn window(root: &Path, script: &Path, keep_open: bool, label: &str) -> Result<std::process::Child> {
    let mut spawn = Command::new("powershell.exe");
    spawn.args(["-NoLogo", "-ExecutionPolicy", "Bypass", "-File"]);
    if keep_open {
        spawn.arg("-NoExit");
    }
    spawn.arg(script);
    tools::environment(&mut spawn, root);
    spawn
        .env("PATH", autark_path(root))
        .env("AUTARK_ROOT", root)
        .current_dir(root)
        // CREATE_NEW_CONSOLE: the window outlives Autark.
        .creation_flags(0x0000_0010);
    spawn
        .spawn()
        .with_context(|| format!("cannot open a terminal for `{label}`"))
}

/// A separate console window that runs the command and stays open afterwards.
///
/// Autark cannot read the child's status once its own window owns the process,
/// so the runner writes the exit code to `exit_file`.
pub fn run_detached(
    root: &Path,
    id: &str,
    label: &str,
    command: &Command,
    exit_file: &Path,
) -> Result<std::process::Child> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let mut lines = head(root, command);
    lines.push(format!(
        "Write-Host {} -ForegroundColor DarkGray",
        quote(&format!("$ {label}"))
    ));
    lines.extend([
        "$code = 1".to_string(),
        "try {".to_string(),
        format!("    & {}", call(command)),
        "    $code = if ($null -ne $LASTEXITCODE) { $LASTEXITCODE } else { 0 }".to_string(),
        "} catch {".to_string(),
        "    Write-Host $_ -ForegroundColor Red".to_string(),
        "} finally {".to_string(),
        format!(
            "    Set-Content -LiteralPath {} -Value $code -Encoding ascii",
            quote(&exit_file.to_string_lossy())
        ),
        "    Write-Host ''".to_string(),
        "    Write-Host \"exit code $code - this terminal stays open\" -ForegroundColor DarkGray"
            .to_string(),
        "}".to_string(),
    ]);
    let script = write_script(root, id, &lines)?;
    window(root, &script, true, label)
}

/// The app's own console: the same banner, then the app in the foreground.
/// The wrapper exits with the app, so the phase watcher still sees it end.
pub fn app_window(root: &Path, id: &str, label: &str, command: &Command) -> Result<std::process::Child> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let mut lines = head(root, command);
    lines.push(format!(
        "Write-Host {} -ForegroundColor DarkGray",
        quote(&format!("$ {label}"))
    ));
    lines.push(format!("& {}", call(command)));
    lines.push("exit $LASTEXITCODE".to_string());
    let script = write_script(root, &format!("{id}-app"), &lines)?;
    window(root, &script, false, label)
}

#[cfg(test)]
mod tests {
    use super::{append_scrollback, autark_path, launcher, selected, SCROLLBACK_BYTES};
    use crate::tools::TerminalInfo;
    use std::path::Path;

    fn temp_root() -> std::path::PathBuf {
        std::env::temp_dir().join("autark-terminal-test")
    }

    #[test]
    fn autark_tools_come_before_the_machine_path() {
        let parts: Vec<String> = std::env::split_paths(&autark_path(Path::new("C:\\Autark")))
            .map(|part| part.display().to_string())
            .collect();
        assert_eq!(parts[0], "C:\\Autark\\bin");
        assert_eq!(parts[1], "C:\\Autark\\runtime\\mise-data\\shims");
    }

    #[test]
    fn the_launcher_prints_a_colored_banner_then_the_shell() {
        let root = temp_root();
        let shells = TerminalInfo {
            bash: Some("C:\\git\\bin\\bash.exe".to_string()),
            sh: Some("C:\\git\\bin\\sh.exe".to_string()),
        };
        let text = std::fs::read_to_string(launcher(&root, "bash", &shells).unwrap()).unwrap();
        assert!(text.starts_with("\u{feff}"));
        assert!(text.contains("[38;5;110m"));
        assert!(text.contains(env!("CARGO_PKG_VERSION")));
        assert!(text.trim_end().ends_with("& 'C:\\git\\bin\\bash.exe' -i"));
        assert!(!text.contains("Write-Host ''"));
        let plain = std::fs::read_to_string(launcher(&root, "powershell", &shells).unwrap()).unwrap();
        assert!(!plain.contains("cmd.exe"));
        assert!(plain.trim_end().ends_with("Write-Host ''"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scrollback_keeps_only_the_tail_at_a_line_boundary() {
        let mut history = String::new();
        append_scrollback(&mut history, "first\n");
        assert_eq!(history, "first\n");
        append_scrollback(&mut history, &"x".repeat(SCROLLBACK_BYTES));
        assert!(history.len() <= SCROLLBACK_BYTES);
        assert!(history.starts_with('x'));
        history.clear();
        append_scrollback(&mut history, &format!("{}\nKEEP\n", "y".repeat(SCROLLBACK_BYTES)));
        assert_eq!(history, "KEEP\n");
    }

    #[test]
    fn the_default_shell_follows_git() {
        let without = TerminalInfo::default();
        assert_eq!(selected("system", &without), "powershell");
        let with = TerminalInfo {
            bash: Some("C:\\git\\bin\\bash.exe".to_string()),
            sh: Some("C:\\git\\bin\\sh.exe".to_string()),
        };
        assert_eq!(selected("system", &with), "bash");
        assert_eq!(selected("sh", &with), "sh");
        assert_eq!(selected("cmd", &with), "cmd");
    }
}

/// One live shell behind an app's output pane.
///
/// The pane is a real terminal: a ConPTY session that keeps the app environment,
/// so colours, prompts and interactive programs behave like the console window.
pub struct Session {
    master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Arc<Mutex<Box<dyn std::io::Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    reader: Option<Box<dyn Read + Send>>,
    session_id: String,
    app_id: String,
    shell: &'static str,
    gate: Arc<Mutex<Gate>>,
    alive: Arc<AtomicBool>,
    started: std::time::Instant,
    /// Tail of what the shell printed, replayed when a new renderer reattaches.
    scrollback: Arc<Mutex<String>>,
}

/// How much console output a reattaching renderer can get back.
const SCROLLBACK_BYTES: usize = 128 * 1024;

fn append_scrollback(buffer: &mut String, text: &str) {
    buffer.push_str(text);
    if buffer.len() <= SCROLLBACK_BYTES {
        return;
    }
    let mut cut = buffer.len() - SCROLLBACK_BYTES;
    while cut < buffer.len() && !buffer.is_char_boundary(cut) {
        cut += 1;
    }
    // Start the replay at a line boundary, so a half escape sequence is not shown.
    let tail = buffer[cut..].find('\n').map(|offset| cut + offset + 1).unwrap_or(cut);
    buffer.drain(..tail);
}

#[derive(Default)]
struct Gate {
    renderer_attached: bool,
    state: &'static str,
    epoch: Option<String>,
    helper_pid: Option<u32>,
    managed_token: Option<String>,
    app_token: Option<String>,
    active_jobs: Vec<String>,
    release_pending: bool,
    prompt_ready: bool,
    dirty: bool,
    auto_takeover: bool,
}

impl Session {
    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    pub fn shell(&self) -> &'static str {
        self.shell
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Launcher command echo also belongs in the shell's own history where it has one.
    pub fn record_history(&self, line: &str) {
        if matches!(self.shell, "bash" | "powershell") {
            let _ = crate::console::append_history(&self.session_id, line);
        }
    }

    pub fn is_ready(&self) -> bool {
        let gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        gate.epoch.is_some() && gate.state == "ready" && gate.active_jobs.is_empty() && !gate.release_pending
    }

    pub fn prompt_ready(&self) -> bool {
        self.gate.lock().unwrap_or_else(|error| error.into_inner()).prompt_ready
    }

    pub fn input_pending(&self) -> bool {
        self.gate.lock().unwrap_or_else(|error| error.into_inner()).dirty
    }

    pub fn can_take_over(&self) -> bool {
        // PowerShell needs a moment to finish module discovery; an immediate takeover
        // can land before Start-Process (and most cmdlets) are resolvable.
        if self.shell == "powershell" && self.started.elapsed() < std::time::Duration::from_millis(1500) {
            return false;
        }
        let gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        gate.auto_takeover
            && gate.prompt_ready
            && gate.epoch.is_none()
            && matches!(gate.state, "booting" | "interactive")
    }

    /// Runs the bootstrap alias in the shell, which puts a blocking helper in front.
    /// Only a verified prompt may be used: the alias exists after the rc file has run.
    pub fn start_gate(&mut self) -> Result<()> {
        {
            let mut gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
            if !(gate.auto_takeover
                && gate.prompt_ready
                && gate.epoch.is_none()
                && matches!(gate.state, "booting" | "interactive"))
            {
                bail!("terminal is not at an idle shell prompt");
            }
            if self.shell == "cmd" && gate.dirty {
                bail!("terminal is waiting for your input; finish the line or press Enter, then try again");
            }
            gate.prompt_ready = false;
            gate.state = "interactive";
        }
        let mut writer = self.writer.lock().unwrap_or_else(|error| error.into_inner());
        if self.shell == "cmd" {
            // The absolute call is long enough to wrap the typed line, which leaves a blank
            // row before cmd's next prompt. The short doskey macro from session.cmd avoids it.
            writer.write_all(b"autark-console\r")?;
        } else if self.shell == "powershell" {
            // Module autoload can still be settling when the first prompt marker appears.
            // cmd's start/wait is a built-in and needs no PowerShell module at all.
            let exe = std::env::current_exe()?.display().to_string().replace('\'', "''");
            writer.write_all(format!("& '{exe}' --console-helper {} --gate\r", self.session_id).as_bytes())?;
        } else {
            // A half-typed line must not stop a launcher action: clear it first, then take over.
            writer.write_all(b"\x15autark-console\r")?;
        }
        writer.flush()?;
        Ok(())
    }

    /// Hands the console back to the shell once a finite job has finished.

    pub fn write(&mut self, app: &tauri::AppHandle, data: &str) -> Result<()> {
        let mut gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        // Focus reports are generated by xterm, not a request for manual shell ownership.
        // They can arrive batched, so strip them all before deciding.
        let without_focus = data.replace("\u{1b}[I", "").replace("\u{1b}[O", "");
        if matches!(gate.state, "ready" | "releasing") && without_focus.is_empty() && !data.is_empty() {
            return Ok(());
        }
        // Colour, cursor and device queries are answered by xterm itself; the shell expects
        // those replies and they say nothing about who owns the foreground.
        let terminal_reply = data.strip_prefix("\u{1b}[").is_some_and(|reply| {
            let Some((last, body)) = reply.as_bytes().split_last() else { return false };
            matches!(last, b'R' | b'c' | b'n')
                && body.iter().all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b'?' | b'>'))
        });
        if !terminal_reply && !without_focus.is_empty() {
            // A half-typed line still sits at the prompt; only a submitted command leaves it.
            gate.dirty = true;
            if without_focus.contains('\r') || without_focus.contains('\n') {
                gate.prompt_ready = false;
            }
        }
        if matches!(gate.state, "ready" | "releasing") && gate.epoch.is_some() && !terminal_reply {
            // The shell is not reading yet, but the console keeps input in order until it
            // does. Writing now keeps the first keystroke off the helper-release wait.
            {
                let mut writer = self.writer.lock().unwrap_or_else(|error| error.into_inner());
                writer.write_all(without_focus.as_bytes())?;
                writer.flush()?;
            }
            if !gate.release_pending {
                crate::console::request_release(&self.session_id, gate.epoch.as_deref().unwrap())?;
                gate.release_pending = true;
                gate.state = "releasing";
                emit_state(app, &self.app_id, &self.session_id, "releasing", None);
            }
            return Ok(());
        }
        if matches!(gate.state, "managed" | "app_running") && data.as_bytes().contains(&0x03) {
            let token = gate.app_token.clone().or_else(|| gate.managed_token.clone())
                .ok_or_else(|| anyhow::anyhow!("terminal gate has no cancellable foreground job"))?;
            let cancel = crate::console::session_path(&self.session_id)?.join(format!("{token}.cancel"));
            let _ = fs::write(cancel, b"cancel");
            let remaining = data.replace('\u{3}', "");
            if !remaining.is_empty() {
                let mut writer = self.writer.lock().unwrap_or_else(|error| error.into_inner());
                writer.write_all(remaining.as_bytes())?;
                writer.flush()?;
            }
            gate.state = "cancelling";
            emit_state(app, &self.app_id, &self.session_id, "cancelling", None);
            return Ok(());
        }
        drop(gate);
        let mut writer = self.writer.lock().unwrap_or_else(|error| error.into_inner());
        writer.write_all(data.as_bytes())?;
        writer.flush()?;
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.master.resize(portable_pty::PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
    }

    pub fn start_output(&mut self, app: &tauri::AppHandle, app_id: String, session_id: String) {
        let Some(mut reader) = self.reader.take() else {
            return;
        };
        let handle = app.clone();
        emit_state(&handle, &app_id, &session_id, "booting", None);
        let _ = handle.emit("terminal-request", TerminalRequest { app_id: app_id.clone() });
        let gate = self.gate.clone();
        let alive = self.alive.clone();
        let monitor_handle = app.clone();
        let monitor_app_id = app_id.clone();
        let monitor_session_id = session_id.clone();
        let monitor_gate = gate.clone();
        std::thread::spawn(move || {
            // Emit only on change, so a one-off explanation is not erased by the next tick.
            let mut published_state = "booting";
            while alive.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(25));
                let tokens = monitor_gate.lock().unwrap_or_else(|error| error.into_inner()).active_jobs.clone();
                let mut finished = Vec::new();
                for token in tokens {
                    match crate::console::read_status(&monitor_session_id, &token) {
                        Ok(Some(status)) if matches!(status.state.as_str(), "Exited" | "SpawnFailed" | "Cancelled") => {
                            finished.push((token, status));
                        }
                        _ => {}
                    }
                }
                let status = crate::console::read_gate(&monitor_session_id);
                let mut gate = monitor_gate.lock().unwrap_or_else(|error| error.into_inner());
                for (token, status) in finished {
                    gate.active_jobs.retain(|active| active != &token);
                    if gate.managed_token.as_deref() == Some(&token) {
                        gate.managed_token = None;
                    }
                    if gate.app_token.as_deref() == Some(&token) {
                        gate.app_token = None;
                    }
                    if status.state == "SpawnFailed" {
                        gate.state = "error";
                    }
                }
                match status {
                    Ok(Some(status)) => {
                        gate.epoch = Some(status.epoch);
                        gate.helper_pid = Some(status.pid);
                        if status.state == "released" {
                            if crate::console::process_exit_status(status.pid).ok().flatten().is_some() {
                                gate.epoch = None;
                                gate.helper_pid = None;
                                gate.release_pending = false;
                                gate.managed_token = None;
                                gate.app_token = None;
                                gate.active_jobs.clear();
                                gate.state = "interactive";
                                // The prompt marker owns readiness: the shell repaints its
                                // prompt right after the helper exits. Clearing it here ate
                                // that marker before the next takeover could see it.
                            } else {
                                gate.state = "releasing";
                            }
                        } else if crate::console::process_exit_status(status.pid).ok().flatten().is_some() {
                            gate.epoch = None;
                            gate.helper_pid = None;
                            gate.state = "error";
                            emit_state(&monitor_handle, &monitor_app_id, &monitor_session_id, "error", Some("Console helper exited unexpectedly; reopen the console before running launcher operations.".into()));
                            published_state = "error";
                        } else if status.state == "ready" && gate.active_jobs.is_empty() && !gate.release_pending {
                            gate.state = "ready";
                        } else if status.state == "app_running" {
                            gate.state = "app_running";
                        } else if status.state == "managed" {
                            gate.state = "managed";
                        }
                    }
                    Ok(None) => {
                        // No helper owns this console: the shell itself is in front.
                        if gate.epoch.is_none() && gate.state == "booting" {
                            gate.state = "interactive";
                        }
                    }
                    Err(error) => {
                        gate.state = "error";
                        emit_state(&monitor_handle, &monitor_app_id, &monitor_session_id, "error", Some(error.to_string()));
                        published_state = "error";
                    }
                }
                if gate.state != published_state {
                    published_state = gate.state;
                    emit_state(&monitor_handle, &monitor_app_id, &monitor_session_id, gate.state, None);
                }
            }
        });
        let alive = self.alive.clone();
        let ready_marker = format!("\u{1b}]6973;R;{session_id}\u{7}");
        let busy_marker = format!("\u{1b}]6973;C;{session_id}\u{7}");
        let reader_gate = gate.clone();
        let reader_scrollback = self.scrollback.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            let mut carry: Vec<u8> = Vec::new();
            let mut pending = String::new();
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => {
                        // A replaced or detached session was already closed on purpose;
                        // its exit must not tear down the model that now owns this id.
                        if !alive.load(Ordering::Acquire) {
                            break;
                        }
                        alive.store(false, Ordering::Release);
                        let mut gate = gate.lock().unwrap_or_else(|error| error.into_inner());
                        gate.state = "exited";
                        emit_state(&handle, &app_id, &session_id, "exited", None);
                        break;
                    }
                    Ok(count) => {
                        carry.extend_from_slice(&buffer[..count]);
                        let (text, rest) = split_utf8(&carry);
                        carry = rest;
                        pending.push_str(&text);
                        let (text, rest) = split_prompt_markers(&pending, &ready_marker, &busy_marker, &reader_gate);
                        pending = rest;
                        if !text.is_empty() {
                            append_scrollback(&mut reader_scrollback.lock().unwrap_or_else(|error| error.into_inner()), &text);
                            let _ = handle.emit(
                                "terminal-output",
                                TerminalOutput {
                                    app_id: app_id.clone(),
                                    session_id: session_id.clone(),
                                    data: text,
                                },
                            );
                        }
                    }
                }
            }
        });
    }

    pub fn ready(&mut self, app: &tauri::AppHandle) -> Result<()> {
        let mut gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        gate.renderer_attached = true;
        emit_state(app, &self.app_id, &self.session_id, gate.state, None);
        Ok(())
    }

    pub fn detach(&mut self, app: &tauri::AppHandle) {
        let mut gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        gate.renderer_attached = false;
        emit_state(app, &self.app_id, &self.session_id, gate.state, None);
    }

    pub fn mark_detached(&mut self) {
        self.gate.lock().unwrap_or_else(|error| error.into_inner()).renderer_attached = false;
    }

    pub fn submit_operation(&mut self, command: &Command, kind: &str, inherit_env: bool, app: &tauri::AppHandle, app_id: &str) -> Result<String> {
        let mut gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        let can_stop = kind == "stop" && gate.state == "app_running";
        if gate.epoch.is_none() || gate.release_pending || (!can_stop && (gate.state != "ready" || !gate.active_jobs.is_empty())) {
            anyhow::bail!("terminal is not ready for a managed operation");
        }
        let spec = crate::console::create_job(&self.session_id, command, kind, inherit_env)?;
        gate.state = "managed";
        gate.managed_token = Some(spec.token.clone());
        gate.active_jobs.push(spec.token.clone());
        if kind == "app" {
            gate.app_token = Some(spec.token.clone());
        }
        emit_state(app, app_id, &self.session_id, "managed", None);
        Ok(spec.token)
    }

    pub fn queue_log(&self, text: &str) -> Result<()> {
        crate::console::write_log(&self.session_id, text)
    }

    pub fn recent_output(&self) -> String {
        self.scrollback.lock().unwrap_or_else(|error| error.into_inner()).clone()
    }

    pub fn gate_state(&self) -> &'static str {
        self.gate.lock().unwrap_or_else(|error| error.into_inner()).state
    }

    pub fn shutdown_idle(&mut self, app: &tauri::AppHandle) -> Result<()> {
        let mut gate = self.gate.lock().unwrap_or_else(|error| error.into_inner());
        if gate.state != "ready" || !gate.active_jobs.is_empty() || gate.release_pending {
            anyhow::bail!("terminal session is not idle; close or stop its foreground job first");
        }
        let epoch = gate.epoch.clone().context("terminal helper is not attached")?;
        crate::console::request_release(&self.session_id, &epoch)?;
        gate.release_pending = true;
        gate.state = "releasing";
        emit_state(app, &self.app_id, &self.session_id, "releasing", None);
        drop(gate);
        for _ in 0..50 {
            if crate::console::process_exit_status(self.gate.lock().unwrap_or_else(|error| error.into_inner()).helper_pid.unwrap_or_default())?.is_some() {
                self.alive.store(false, Ordering::Release);
                let _ = self.child.kill();
                emit_state(app, &self.app_id, &self.session_id, "exited", None);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        anyhow::bail!("terminal helper did not release its foreground console")
    }

}

impl Drop for Session {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.child.kill();
        crate::console::remove_session(&self.session_id);
    }
}

#[derive(Clone, serde::Serialize)]
struct TerminalOutput {
    app_id: String,
    session_id: String,
    data: String,
}

#[derive(Clone, serde::Serialize)]
struct TerminalRequest {
    app_id: String,
}

#[derive(Clone, serde::Serialize)]
struct TerminalState {
    app_id: String,
    session_id: String,
    state: String,
    message: Option<String>,
}

fn emit_state(app: &tauri::AppHandle, app_id: &str, session_id: &str, state: &str, message: Option<String>) {
    let _ = app.emit("terminal-state", TerminalState {
        app_id: app_id.to_string(),
        session_id: session_id.to_string(),
        state: state.to_string(),
        message,
    });
}

/// Splits what the shell wrote into text and the bytes of a character that is
/// still incomplete, so a multi-byte character is never mangled at a chunk edge.
fn split_prompt_markers(
    input: &str,
    ready: &str,
    busy: &str,
    gate: &Arc<Mutex<Gate>>,
) -> (String, String) {
    let mut output = String::new();
    let mut rest = input;
    loop {
        let next = match (rest.find(ready), rest.find(busy)) {
            (Some(ready_at), Some(busy_at)) if ready_at <= busy_at => Some((ready_at, true)),
            (_, Some(busy_at)) => Some((busy_at, false)),
            (Some(ready_at), None) => Some((ready_at, true)),
            (None, None) => None,
        };
        let Some((position, is_ready)) = next else { break };
        output.push_str(&rest[..position]);
        let marker = if is_ready { ready } else { busy };
        rest = &rest[position + marker.len()..];
        let mut gate = gate.lock().unwrap_or_else(|error| error.into_inner());
        if is_ready {
            gate.prompt_ready = true;
            gate.dirty = false;
        } else {
            // PS0 only says a command is running; it is not the user holding a line.
            gate.prompt_ready = false;
        }
    }
    // A marker can be split across reads; hold back a suffix that could still complete.
    let mut hold = 0;
    for marker in [ready, busy] {
        for length in (1..marker.len()).rev() {
            if rest.ends_with(&marker[..length]) {
                hold = hold.max(length);
                break;
            }
        }
    }
    let cut = rest.len() - hold;
    output.push_str(&rest[..cut]);
    (output, rest[cut..].to_string())
}

fn split_utf8(bytes: &[u8]) -> (String, Vec<u8>) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), Vec::new()),
        Err(error) => {
            let valid = error.valid_up_to();
            let text = String::from_utf8_lossy(&bytes[..valid]).into_owned();
            let rest = match error.error_len() {
                Some(length) => &bytes[valid + length..],
                None => &bytes[valid..],
            };
            (text, rest.to_vec())
        }
    }
}

/// Builds a shell session in the app folder; output streaming starts separately.
pub fn open_session(
    root: &Path,
    app_dir: &Path,
    app_id: &str,
    session_id: &str,
    requested: &str,
    shells: &tools::TerminalInfo,
    envs: &[(OsString, OsString)],
    isolated_env: bool,
    theme: &str,
    prompt: &crate::settings::PromptTheme,
    cols: u16,
    rows: u16,
) -> Result<Session> {
    // The Output tab opens before installation, so its working directory may not exist yet.
    fs::create_dir_all(app_dir).with_context(|| format!("cannot create {}", app_dir.display()))?;
    let session_dir = crate::console::create_session(session_id)?;
    let shell = selected(requested, shells);
    let mut program = match shell {
        "bash" => shells.bash.clone().unwrap_or_else(|| "bash".to_string()),
        "sh" => shells.sh.clone().unwrap_or_else(|| "sh".to_string()),
        "cmd" => "cmd.exe".to_string(),
        _ => "powershell.exe".to_string(),
    };
    if shell == "sh" {
        // Git's bin\sh.exe is a bash wrapper and ignores the POSIX ENV file. Prefer the
        // real sh next to it, which is also what the user's own `where sh` resolves to.
        let path = program.to_ascii_lowercase().replace('/', "\\");
        // Only the Git bin wrapper; the sibling usr\bin\sh.exe also ends in bin\sh.exe
        // but is the real POSIX sh and must be started with ENV, not --rcfile.
        if path.contains("\\git\\") && path.ends_with("\\bin\\sh.exe") && !path.contains("\\usr\\bin\\sh.exe") {
            let sibling = std::path::Path::new(&program)
                .parent()
                .and_then(|bin| bin.parent())
                .map(|git| git.join("usr").join("bin").join("sh.exe"));
            if let Some(sibling) = sibling.filter(|candidate| candidate.exists()) {
                program = sibling.to_string_lossy().into_owned();
            }
        }
    }
    let prompt_theme = match theme {
        "autark" => Some(crate::settings::PromptTheme::default()),
        "custom" => Some(prompt.clone()),
        _ => None,
    };
    let mut command = portable_pty::CommandBuilder::new(program.clone());
    let bootstrap = crate::console::bootstrap(shell, &std::env::current_exe()?, session_id, root, prompt_theme.as_ref())?;
    // Git for Windows ships a bin\sh.exe wrapper that is really bash and ignores the
    // POSIX ENV startup file. It accepts bash's --rcfile, which is how bash is started.
    let sh_is_bash = shell == "sh" && {
        let path = program.to_ascii_lowercase().replace('/', "\\");
        path.contains("\\git\\") && path.ends_with("\\bin\\sh.exe") && !path.contains("\\usr\\bin\\sh.exe")
    };
    match shell {
        "bash" | "sh" => {
            if shell == "bash" || sh_is_bash {
                command.arg("--rcfile");
                command.arg(&bootstrap);
                command.arg("-i");
            } else {
                command.arg("-i");
            }
        }
        "cmd" => {
            command.arg("/K");
            command.arg(&bootstrap);
        }
        _ => {
            command.args(["-NoLogo", "-NoExit", "-Command"]);
            command.arg(format!(". '{}'", bootstrap.display().to_string().replace('\'', "''")));
        }
    }
    if isolated_env {
        command.env_clear();
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    if shell == "sh" && !sh_is_bash {
        command.env("ENV", &bootstrap);
    }
    if shell == "powershell" {
        // The isolated app environment clears the inherited module path, which leaves
        // PowerShell without even Start-Process. Restore the standard module directories.
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        let programs = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".to_string());
        command.env("PSModulePath", format!("{root}\\system32\\WindowsPowerShell\\v1.0\\Modules;{programs}\\WindowsPowerShell\\Modules"));
    }
    command.cwd(app_dir);
    if !isolated_env {
        command.env("PATH", autark_path(root));
    }
    command.env("TERM", "xterm-256color");
    command.env("AUTARK_THEME", theme);
    if shell == "cmd" {
        command.env("PROMPT", crate::console::cmd_prompt(session_id, prompt_theme.as_ref()));
    }
    command.env("AUTARK_SESSION", session_id);
    // App TEMP differs from launcher TEMP; both sides must use the same control directory.
    command.env("AUTARK_CONSOLE_BASE", session_dir.parent().unwrap());
    let system = portable_pty::native_pty_system();
    let pair = system.openpty(portable_pty::PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let child = match pair.slave.spawn_command(command) {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_dir_all(session_dir);
            return Err(error.into());
        }
    };
    drop(pair.slave);
    let reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;
    Ok(Session {
        master: pair.master,
        writer: Arc::new(Mutex::new(writer)),
        child,
        reader: Some(reader),
        session_id: session_id.to_string(),
        app_id: app_id.to_string(),
        shell,
        gate: Arc::new(Mutex::new(Gate { state: "booting", auto_takeover: true, ..Gate::default() })),
        alive: Arc::new(AtomicBool::new(true)),
        started: std::time::Instant::now(),
        scrollback: Arc::new(Mutex::new(String::new())),
    })
}
