use std::time::{Duration, Instant};
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::settings::PromptTheme;

const SESSION_PREFIX: &str = "Autark/console";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobSpec {
    pub token: String,
    pub kind: String,
    pub inherit_env: bool,
    pub program: Vec<u16>,
    pub args: Vec<Vec<u16>>,
    pub cwd: Vec<u16>,
    pub env: Vec<(Vec<u16>, Vec<u16>)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobStatus {
    pub id: String,
    pub state: String,
    pub pid: Option<u32>,
    pub code: Option<i32>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateStatus {
    pub epoch: String,
    pub pid: u32,
    pub state: String,
}

pub fn valid_session_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn session_dir(session_id: &str) -> Result<PathBuf> {
    if !valid_session_id(session_id) {
        bail!("invalid_argument: invalid terminal session id");
    }
    let base = std::env::var_os("AUTARK_CONSOLE_BASE")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(SESSION_PREFIX));
    Ok(base.join(session_id))
}

pub fn session_path(session_id: &str) -> Result<PathBuf> {
    session_dir(session_id)
}

pub fn create_session(session_id: &str) -> Result<PathBuf> {
    let dir = session_dir(session_id)?;
    fs::create_dir_all(dir.parent().unwrap())?;
    fs::create_dir(&dir).with_context(|| "terminal session already exists")?;
    Ok(dir)
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    let ok = unsafe { SystemFunction036(bytes.as_mut_ptr(), bytes.len() as u32) };
    if ok == 0 {
        bail!("cannot generate terminal job token");
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn create_job(session_id: &str, command: &Command, kind: &str, inherit_env: bool) -> Result<JobSpec> {
    let dir = session_dir(session_id)?;
    let token = random_token()?;
    let mut env = if inherit_env {
        std::env::vars_os().collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    for (key, value) in command.get_envs() {
        let key_name = key.to_string_lossy().to_ascii_lowercase();
        env.retain(|(existing, _)| existing.to_string_lossy().to_ascii_lowercase() != key_name);
        if let Some(value) = value {
            env.push((key.to_os_string(), value.to_os_string()));
        }
    }
    let spec = JobSpec {
        token: token.clone(),
        kind: kind.to_string(),
        inherit_env,
        program: command.get_program().encode_wide().collect(),
        args: command.get_args().map(|arg| arg.encode_wide().collect()).collect(),
        cwd: command.get_current_dir().map(Path::to_path_buf).unwrap_or(std::env::current_dir()?).as_os_str().encode_wide().collect(),
        env: env.iter().map(|(key, value)| (key.encode_wide().collect(), value.encode_wide().collect())).collect(),
    };
    let path = dir.join(format!("{token}.spec"));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&path)?;
    serde_json::to_writer(&mut file, &spec)?;
    file.sync_all()?;
    let request = dir.join(format!("{token}.request"));
    let mut request_file = OpenOptions::new().write(true).create_new(true).open(request)?;
    request_file.write_all(token.as_bytes())?;
    request_file.sync_all()?;
    Ok(spec)
}

pub fn publish_status(session_id: &str, status: &JobStatus) -> Result<()> {
    let dir = session_dir(session_id)?;
    let target = dir.join(format!("{}.status", status.id));
    let temp = dir.join(format!("{}.{}.tmp", status.id, random_token()?));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    serde_json::to_writer(&mut file, status)?;
    file.sync_all()?;
    drop(file);
    let target_wide: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    replace_status_file(&temp, &target, &temp_wide, &target_wide)
}

pub fn read_status(session_id: &str, token: &str) -> Result<Option<JobStatus>> {
    if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid_argument: invalid terminal job token");
    }
    let dir = session_dir(session_id)?;
    match fs::read(dir.join(format!("{token}.status"))) {
        Ok(bytes) => return Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(None)
}

pub fn read_gate(session_id: &str) -> Result<Option<GateStatus>> {
    let path = session_dir(session_id)?.join("gate.status");
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn publish_gate(session_id: &str, status: &GateStatus) -> Result<()> {
    let dir = session_dir(session_id)?;
    let target = dir.join("gate.status");
    let temp = dir.join(format!("gate.{}.tmp", random_token()?));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    serde_json::to_writer(&mut file, status)?;
    file.sync_all()?;
    drop(file);
    let target_wide: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    replace_status_file(&temp, &target, &temp_wide, &target_wide)
}

fn replace_status_file(temp: &Path, target: &Path, temp_wide: &[u16], target_wide: &[u16]) -> Result<()> {
    for attempt in 0..20 {
        if unsafe { MoveFileExW(temp_wide.as_ptr(), target_wide.as_ptr(), 0x1 | 0x8) } != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        // Windows readers and antivirus can briefly block replacement of a status file.
        if attempt < 19 && matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        let _ = fs::remove_file(temp);
        return Err(error).with_context(|| format!("cannot publish terminal status {}", target.display()));
    }
    unreachable!()
}

fn publish_job(session_id: &str, token: &str, state: &str, pid: Option<u32>, code: Option<i32>, message: Option<String>) -> Result<()> {
    publish_status(session_id, &JobStatus {
        id: token.to_string(), state: state.to_string(), pid, code, message,
    })
}

fn next_request(dir: &Path) -> Result<Option<String>> {
    let mut requests = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "request"))
        .collect::<Vec<_>>();
    requests.sort_by_key(|entry| entry.metadata().and_then(|metadata| metadata.created()).ok());
    let Some(entry) = requests.into_iter().next() else { return Ok(None) };
    let path = entry.path();
    let token = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let _ = fs::remove_file(path);
        bail!("invalid terminal job request");
    }
    let _ = fs::remove_file(path);
    Ok(Some(token))
}

fn write_log_lines(dir: &Path) -> Result<()> {
    let mut logs = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
        .collect::<Vec<_>>();
    logs.sort_by_key(|entry| entry.metadata().and_then(|metadata| metadata.created()).ok());
    for entry in logs {
        let path = entry.path();
        let mut text = String::new();
        if let Ok(mut file) = fs::File::open(&path) {
            file.read_to_string(&mut text)?;
        }
        let _ = fs::remove_file(path);
        if !text.is_empty() {
            // The file already ends with CRLF; print it verbatim so the console
            // does not gain a blank row between queued lines.
            print!("{text}");
            let _ = std::io::stdout().flush();
        }
    }
    Ok(())
}

struct RunningJob {
    token: String,
    kind: String,
    child: Child,
    cancelled: bool,
}

fn run_requested_job(session_id: &str, token: &str) -> Result<Option<RunningJob>> {
    let dir = session_dir(session_id)?;
    let spec_path = dir.join(format!("{token}.spec"));
    let bytes = fs::read(&spec_path).context("terminal job specification is missing")?;
    fs::remove_file(&spec_path).context("cannot remove terminal job specification")?;
    let spec: JobSpec = serde_json::from_slice(&bytes)?;
    if spec.token != token || !matches!(spec.kind.as_str(), "operation" | "app" | "stop") {
        bail!("terminal job capability mismatch");
    }
    ensure_console_stdio()?;
    let mut command = Command::new(OsString::from_wide(&spec.program));
    command.args(spec.args.iter().map(|arg| OsString::from_wide(arg)));
    command.current_dir(OsString::from_wide(&spec.cwd));
    command.env_clear();
    for (key, value) in &spec.env {
        command.env(OsString::from_wide(key), OsString::from_wide(value));
    }
    // Only a finite operation may read the console; an app that inherited stdin
    // would swallow the user's keystrokes for the whole session.
    command.stdin(if spec.kind == "operation" { Stdio::inherit() } else { Stdio::null() })
        .stdout(Stdio::inherit()).stderr(Stdio::inherit());
    // Print the queued command echo (and any log lines) before the child starts,
    // so the console order matches the order the user sees in the UI.
    write_log_lines(&dir)?;
    match command.spawn() {
        Ok(child) => {
            publish_job(session_id, token, "Started", Some(child.id()), None, None)?;
            Ok(Some(RunningJob { token: token.to_string(), kind: spec.kind, child, cancelled: false }))
        }
        Err(error) => {
            publish_job(session_id, token, "SpawnFailed", None, None, Some(error.to_string()))?;
            Ok(None)
        }
    }
}

pub fn request_release(session_id: &str, epoch: &str) -> Result<()> {
    if epoch.len() != 32 || !epoch.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid_argument: invalid terminal gate epoch");
    }
    let path = session_dir(session_id)?.join(format!("{epoch}.release"));
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(epoch.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

pub fn write_log(session_id: &str, text: &str) -> Result<()> {
    let dir = session_dir(session_id)?;
    let token = random_token()?;
    // Write to a temporary file and rename it into place: the helper drains logs
    // every tick, and must never see a half-written line or remove a file that is
    // still being written.
    let partial = dir.join(format!("{token}.part"));
    let complete = dir.join(format!("{token}.log"));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&partial)?;
    file.write_all(text.as_bytes())?;
    file.write_all(b"\r\n")?;
    file.sync_all()?;
    drop(file);
    fs::rename(partial, complete)?;
    Ok(())
}

pub fn run_helper(session_id: &str, gate_mode: bool) -> Result<()> {
    let dir = session_dir(session_id)?;
    if !gate_mode {
        bail!("invalid_argument: console helper requires gate mode");
    }
    ensure_console_stdio()?;
    let epoch = random_token()?;
    let pid = std::process::id();
    let mut active: Vec<RunningJob> = Vec::new();
    let mut idle_since: Option<Instant> = None;
    publish_gate(session_id, &GateStatus { epoch: epoch.clone(), pid, state: "ready".into() })?;
    let mut published_state = "ready";
    loop {
        // The owning session is gone (page closed, app restart): never keep the console hostage.
        if !dir.exists() {
            return Ok(());
        }
        // Drain buffered command echoes and log lines every tick, including while
        // a job is running. Waiting for the next idle helper made the whole
        // operation print in one burst after it had already finished.
        write_log_lines(&dir)?;
        if active.is_empty() {
            // A takeover whose job never arrives must not hold the console hostage.
            if idle_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(10) {
                publish_gate(session_id, &GateStatus { epoch: epoch.clone(), pid, state: "released".into() })?;
                return Ok(());
            }
            if dir.join(format!("{epoch}.release")).exists() {
                let _ = fs::remove_file(dir.join(format!("{epoch}.release")));
                publish_gate(session_id, &GateStatus { epoch, pid, state: "released".into() })?;
                return Ok(());
            }
        }

        let mut index = 0;
        while index < active.len() {
            let token = active[index].token.clone();
            if dir.join(format!("{token}.cancel")).exists() {
                let _ = fs::remove_file(dir.join(format!("{token}.cancel")));
                kill_process_tree(active[index].child.id());
                active[index].cancelled = true;
            }
            if let Some(status) = active[index].child.try_wait()? {
                let pid = active[index].child.id();
                let job = active.remove(index);
                publish_job(session_id, &job.token, if job.cancelled { "Cancelled" } else { "Exited" }, Some(pid), status.code(), None)?;
                // Flush the last Autark lines before the prompt comes back; otherwise
                // they wait for the next helper and appear as a late burst.
                write_log_lines(&dir)?;
                if active.is_empty() {
                    // The takeover owns the console only while it runs a job. Releasing here,
                    // before the next tick, keeps the prompt and the next takeover deterministic.
                    publish_gate(session_id, &GateStatus { epoch: epoch.clone(), pid, state: "released".into() })?;
                    return Ok(());
                }
                continue;
            }
            index += 1;
        }

        let token = next_request(&dir)?;
        if let Some(token) = token {
            let app_active = active.iter().any(|job| job.kind == "app");
            if !active.is_empty() && !(app_active && active.iter().all(|job| job.kind == "app")) {
                publish_job(session_id, &token, "SpawnFailed", None, None, Some("terminal is busy with another foreground job".into()))?;
            } else if app_active {
                let spec = fs::read(dir.join(format!("{token}.spec"))).ok()
                    .and_then(|bytes| serde_json::from_slice::<JobSpec>(&bytes).ok());
                if !spec.as_ref().is_some_and(|spec| spec.kind == "stop") {
                    publish_job(session_id, &token, "SpawnFailed", None, None, Some("terminal is busy with a running app".into()))?;
                    let _ = fs::remove_file(dir.join(format!("{token}.spec")));
                } else {
                    if let Some(job) = run_requested_job(session_id, &token)? { active.push(job); }
                }
            } else {
                if let Some(job) = run_requested_job(session_id, &token)? { active.push(job); }
            }
        }

        if !active.is_empty() {
            idle_since = None;
        }

        let state = if active.iter().any(|job| job.kind == "app") { "app_running" } else if active.is_empty() { "ready" } else { "managed" };
        if state != published_state {
            publish_gate(session_id, &GateStatus { epoch: epoch.clone(), pid, state: state.into() })?;
            published_state = state;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn ensure_console_stdio() -> Result<()> {
    let handles = [-10, -11, -12].map(|kind| unsafe { GetStdHandle(kind) });
    let invalid = handles.iter().any(|handle| handle.is_null() || *handle as isize == -1);
    if !invalid {
        return Ok(());
    }
    if unsafe { AttachConsole(u32::MAX) } == 0 {
        bail!("cannot attach terminal helper to its parent console");
    }
    let input: Vec<u16> = OsStr::new("CONIN$").encode_wide().chain(Some(0)).collect();
    let output: Vec<u16> = OsStr::new("CONOUT$").encode_wide().chain(Some(0)).collect();
    let in_handle = unsafe { CreateFileW(input.as_ptr(), 0x8000_0000 | 0x4000_0000, 3, std::ptr::null_mut(), 3, 0, std::ptr::null_mut()) };
    let out_handle = unsafe { CreateFileW(output.as_ptr(), 0x8000_0000 | 0x4000_0000, 3, std::ptr::null_mut(), 3, 0, std::ptr::null_mut()) };
    if in_handle.is_null() || in_handle as isize == -1 || out_handle.is_null() || out_handle as isize == -1 {
        bail!("cannot open parent console input and output");
    }
    unsafe {
        SetStdHandle(-10, in_handle);
        SetStdHandle(-11, out_handle);
        SetStdHandle(-12, out_handle);
    }
    Ok(())
}

pub fn remove_session(session_id: &str) {
    if let Ok(dir) = session_dir(session_id) {
        let _ = fs::remove_dir_all(dir);
    }
}

pub fn cleanup_job_files(dir: &Path, token: &str) {
    for suffix in ["spec", "request", "status", "cancel"] {
        let _ = fs::remove_file(dir.join(format!("{token}.{suffix}")));
    }
}

pub fn process_exit_status(pid: u32) -> Result<Option<std::process::ExitStatus>> {
    let handle = unsafe { OpenProcess(0x1000 | 0x0010_0000, 0, pid) };
    if handle.is_null() {
        return Ok(Some(std::os::windows::process::ExitStatusExt::from_raw(1)));
    }
    let mut code = 259u32;
    let queried = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe { CloseHandle(handle); }
    if queried == 0 {
        bail!("cannot query app process status");
    }
    if code == 259 {
        Ok(None)
    } else {
        Ok(Some(std::os::windows::process::ExitStatusExt::from_raw(code)))
    }
}

pub fn kill_process_tree(pid: u32) {
    let pid = pid.to_string();
    let _ = Command::new("taskkill").args(["/PID", &pid, "/T", "/F"])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}


fn rgb(hex: &str, fallback: (u8, u8, u8)) -> (u8, u8, u8) {
    let hex = hex.trim();
    if hex.len() == 7 && hex.starts_with('#') {
        let channel = |range: std::ops::Range<usize>| u8::from_str_radix(&hex[range], 16).ok();
        if let (Some(r), Some(g), Some(b)) = (channel(1..3), channel(3..5), channel(5..7)) {
            return (r, g, b);
        }
    }
    fallback
}

fn sh_colour(hex: &str, fallback: (u8, u8, u8)) -> String {
    let (r, g, b) = rgb(hex, fallback);
    format!("\\[\\e[38;2;{r};{g};{b}m\\]")
}

fn cmd_colour(hex: &str, fallback: (u8, u8, u8)) -> String {
    let (r, g, b) = rgb(hex, fallback);
    format!("$E[38;2;{r};{g};{b}m")
}

fn ps_colour(hex: &str, fallback: (u8, u8, u8)) -> String {
    let (r, g, b) = rgb(hex, fallback);
    format!("$([char]27)[38;2;{r};{g};{b}m")
}

fn prompt_symbol(style: &PromptTheme) -> &str {
    let symbol = style.symbol.trim();
    if symbol.is_empty() { "$" } else { symbol }
}

/// The bash/sh PS1 body. Single quotes around it in the rc file keep the prompt escapes.
fn sh_prompt(style: &PromptTheme) -> String {
    let mut prompt = String::new();
    if style.blank_line {
        prompt.push_str("\\n");
    }
    prompt.push_str(&sh_colour(&style.user_color, (0, 205, 0)));
    prompt.push_str("\\u@\\h\\[\\e[0m\\] ");
    prompt.push_str(&sh_colour(&style.path_color, (122, 162, 247)));
    prompt.push_str("\\w\\[\\e[0m\\]");
    prompt.push_str(if style.symbol_new_line { "\\n" } else { " " });
    prompt.push_str(&sh_colour(&style.symbol_color, (255, 255, 255)));
    if prompt_symbol(style) == "$" {
        prompt.push_str("\\$");
    } else {
        prompt.push_str(prompt_symbol(style));
    }
    prompt.push_str("\\[\\e[0m\\] ");
    prompt
}

/// cmd reads PROMPT from the environment; the app sets it, so no batch escaping is needed.
pub fn cmd_prompt(session_id: &str, prompt: Option<&PromptTheme>) -> String {
    let marker = format!("$E]6973;R;{session_id}\x07");
    let Some(style) = prompt else { return format!("{marker}$P$G"); };
    // cmd already emits a newline before its prompt; moving up removes the blank row when
    // the user turns it off. With `blank_line` on, that inherited newline is the blank row.
    let mut out = marker;
    if !style.blank_line {
        out.push_str("$E[1A");
    }
    out.push_str(&cmd_colour(&style.user_color, (0, 205, 0)));
    // PROMPT from the environment is printed literally: %VAR% is not expanded there.
    let user = std::env::var("USERNAME").unwrap_or_default();
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    out.push_str(&format!("{user}@{host}$E[0m "));
    out.push_str(&cmd_colour(&style.path_color, (122, 162, 247)));
    out.push_str("$P$E[0m");
    out.push_str(if style.symbol_new_line { "$EE" } else { " " });
    out.push_str(&cmd_colour(&style.symbol_color, (255, 255, 255)));
    if prompt_symbol(style) == "$" {
        out.push_str("$$");
    } else {
        out.push_str(prompt_symbol(style));
    }
    out.push_str("$E[0m ");
    out
}

fn ps_prompt(style: &PromptTheme) -> String {
    let mut text = String::from("\"");
    if style.blank_line {
        text.push_str("`n");
    }
    text.push_str(&ps_colour(&style.user_color, (0, 205, 0)));
    text.push_str("$env:USERNAME@$env:COMPUTERNAME$([char]27)[0m ");
    text.push_str(&ps_colour(&style.path_color, (122, 162, 247)));
    text.push_str("$($executionContext.SessionState.Path.CurrentLocation)$([char]27)[0m");
    text.push_str(if style.symbol_new_line { "`n" } else { " " });
    text.push_str(&ps_colour(&style.symbol_color, (255, 255, 255)));
    for ch in prompt_symbol(style).chars() {
        match ch {
            '`' => text.push_str("``"),
            '$' => text.push_str("`$"),
            '"' => text.push_str("`\""),
            _ => text.push(ch),
        }
    }
    text.push_str("$([char]27)[0m ");
    text.push('"');
    text
}

pub fn bootstrap(shell: &str, exe: &Path, session_id: &str, _root: &Path, prompt: Option<&PromptTheme>) -> Result<PathBuf> {
    let base = session_dir(session_id)?;
    fs::create_dir_all(&base)?;
    let to_bash = |path: &Path| {
        let path = path.to_string_lossy().replace('\\', "/");
        if path.len() > 2 && path.as_bytes()[1] == b':' {
            format!("/{}{}", path[..1].to_ascii_lowercase(), &path[2..])
        } else {
            path
        }
    };
    let (name, text) = match shell {
        "bash" | "sh" => {
            let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
            let invocation = format!(
                "{} --console-helper {} --gate",
                quote(&to_bash(exe)),
                session_id
            );
            let alias = format!("alias autark-console={}", quote(&invocation));
            // A themed shell gets the configured PS1; shell default keeps the native one.
            let themed = prompt.map(|style| {
                let body = sh_prompt(style).replace('\'', "'\\''");
                format!("PS1='{body}'\n")
            });
            // The prompt marker tells the launcher the shell is idle and the rc file has run;
            // PS0 marks the moment a typed command starts, before its output can look idle.
            if shell == "bash" {
                let history = BASH_HISTORY.replace("__HIST__", &to_bash(&base.join("history.pending")));
                ("session.bash", format!(
                    "{alias}\n{history}{}PS1=\"${{PS1}}\\[\\e]6973;R;{session_id}\\a\\]\"\nPS0=\"\\[\\e]6973;C;{session_id}\\a\\]\"\n",
                    themed.unwrap_or_default()
                ))
            } else {
                ("session.sh", format!(
                    "{alias}\n{}PS1=\"${{PS1}}\\[\\e]6973;R;{session_id}\\a\\]\"\n",
                    themed.unwrap_or_default()
                ))
            }
        }
        "cmd" => {
            let invocation = format!(
                "call \"{}\" --console-helper {} --gate",
                exe.to_string_lossy(),
                session_id
            );
            ("session.cmd", format!(
                "@echo off\r\n\"%SystemRoot%\\System32\\doskey.exe\" autark-console={invocation} $*\r\n"
            ))
        }
        _ => {
            let prompt_text = match prompt {
                Some(style) => ps_prompt(style),
                None => "if ($global:__autarkPrompt) { & $global:__autarkPrompt } else { \"PS $($executionContext.SessionState.Path.CurrentLocation)> \" }".to_string(),
            };
            let template = POWERSHELL_BOOTSTRAP
                .replace("__EXE__", &exe.to_string_lossy().replace('\'', "''"))
                .replace("__SESSION__", session_id)
                .replace("__PROMPT__", &prompt_text)
                .replace("__HISTORY__", &format!("{session_id}\\history.pending"));
            ("session.ps1", template)
        }
    };
    let path = base.join(name);
    fs::write(&path, text)?;
    Ok(path)
}

// Launcher commands are queued here and consumed by the prompt hook, so they enter the
// shell's own history without typing anything into the console.
const BASH_HISTORY: &str = "__autark_hist() {\n  local __autark_file='__HIST__'\n  if [ -s \"$__autark_file\" ]; then\n    while IFS= read -r __autark_line; do history -s \"$__autark_line\"; done < \"$__autark_file\"\n    : > \"$__autark_file\"\n  fi\n}\ncase \"$PROMPT_COMMAND\" in *__autark_hist*) ;; *) PROMPT_COMMAND=\"__autark_hist${PROMPT_COMMAND:+; $PROMPT_COMMAND}\" ;; esac\n";

const POWERSHELL_BOOTSTRAP: &str = "if (-not $global:__autarkPrompt) { $global:__autarkPrompt = $function:prompt }\nfunction global:autark-console { Start-Process -FilePath '__EXE__' -ArgumentList @('--console-helper', '__SESSION__', '--gate') -NoNewWindow -Wait }\nfunction global:prompt {\n  try { $__autark_hist = Join-Path $env:AUTARK_CONSOLE_BASE '__HISTORY__'; if (Test-Path -LiteralPath $__autark_hist) { Get-Content -LiteralPath $__autark_hist | ForEach-Object { [Microsoft.PowerShell.PSConsoleReadLine]::AddToHistory($_) }; Clear-Content -LiteralPath $__autark_hist } } catch { }\n  $text = __PROMPT__\n  \"$text$([char]27)]6973;R;$env:AUTARK_SESSION$([char]7)\"\n}\n";

/// Queue one line for the shell's own history; the prompt hook consumes it.
pub fn append_history(session_id: &str, line: &str) -> Result<()> {
    let dir = session_dir(session_id)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("history.pending"))?;
    writeln!(file, "{}", line.replace(['\r', '\n'], " "))?;
    Ok(())
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn SystemFunction036(buffer: *mut u8, length: u32) -> u8;
    fn GetStdHandle(kind: i32) -> *mut std::ffi::c_void;
    fn SetStdHandle(kind: i32, handle: *mut std::ffi::c_void) -> i32;
    fn AttachConsole(process_id: u32) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut std::ffi::c_void,
        creation: u32,
        flags: u32,
        template: *mut std::ffi::c_void,
    ) -> *mut std::ffi::c_void;
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> *mut std::ffi::c_void;
    fn GetExitCodeProcess(process: *mut std::ffi::c_void, exit_code: *mut u32) -> i32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
}

#[cfg(test)]
mod prompt_tests {
    use super::*;

    fn style() -> PromptTheme {
        PromptTheme {
            blank_line: true,
            symbol_new_line: true,
            symbol: "$".to_string(),
            user_color: "#00cd00".to_string(),
            path_color: "#7aa2f7".to_string(),
            symbol_color: "#ffffff".to_string(),
        }
    }

    #[test]
    fn prompt_parts_follow_the_theme() {
        let style = style();
        let sh = sh_prompt(&style);
        assert!(sh.starts_with("\\n"));
        assert!(sh.contains("\\$"));
        let ps = ps_prompt(&style);
        assert!(ps.starts_with("\"`n"));
        assert!(ps.contains("`$"));
        let cmd = cmd_prompt("session", Some(&style));
        assert!(cmd.contains("$EE") && cmd.contains("$$"));
        assert!(!cmd.contains("%USERNAME%"));
        assert!(!cmd.contains("$E[1A"));
    }

    #[test]
    fn bootstrap_uses_the_custom_prompt() {
        let id = "7475d504-0c73-4cb9-bf7c-766e27061cf6";
        let root = std::env::temp_dir().join("autark-prompt-test");
        let style = style();
        let bash = bootstrap("bash", Path::new("C:\\autark.exe"), id, &root, Some(&style)).unwrap();
        let text = fs::read_to_string(&bash).unwrap();
        assert!(text.contains("PS1='\\n"));
        assert!(!text.contains("AUTARK_THEME"));
        let sh = bootstrap("sh", Path::new("C:\\autark.exe"), id, &root, Some(&style)).unwrap();
        assert!(fs::read_to_string(&sh).unwrap().contains("PS1='\\n"));
        let ps = bootstrap("powershell", Path::new("C:\\autark.exe"), id, &root, Some(&style)).unwrap();
        let text = fs::read_to_string(&ps).unwrap();
        assert!(text.contains("$text = \"`n"));
        assert!(!text.contains("__PROMPT__"));
        let cmd = bootstrap("cmd", Path::new("C:\\autark.exe"), id, &root, Some(&style)).unwrap();
        assert!(!fs::read_to_string(&cmd).unwrap().contains("set PROMPT"));
        let _ = fs::remove_dir_all(session_dir(id).unwrap());
    }

    #[test]
    fn bad_colours_fall_back() {
        assert_eq!(rgb("nope", (1, 2, 3)), (1, 2, 3));
        assert_eq!(rgb("#010203", (9, 9, 9)), (1, 2, 3));
    }
}
