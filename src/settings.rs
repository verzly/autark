use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const DEFAULT_FOLDER_NAME: &str = "Autark";
pub const MARKETPLACE_URL: &str = "https://github.com/verzly/autark-marketplace.git";

/// Values for the terminal prompt themes. To add a built-in theme later, provide a name,
/// whether a blank row precedes the prompt (`blank_line`), whether the symbol starts a
/// new line (`symbol_new_line`), the literal prompt symbol, and `#rrggbb` colours for
/// the user@host, the working directory and the symbol.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptTheme {
    pub blank_line: bool,
    pub symbol_new_line: bool,
    pub symbol: String,
    pub user_color: String,
    pub path_color: String,
    pub symbol_color: String,
}

impl PromptTheme {
    /// The first build shipped #0000ee as the path colour. Loading softens that exact
    /// old default so an existing Custom theme picks up the new blue as well.
    fn migrated(mut self) -> Self {
        if self.path_color.eq_ignore_ascii_case("#0000ee") {
            self.path_color = "#7aa2f7".to_string();
        }
        self
    }
}

impl Default for PromptTheme {
    fn default() -> Self {
        Self {
            blank_line: true,
            symbol_new_line: true,
            symbol: "$".to_string(),
            user_color: "#00cd00".to_string(),
            path_color: "#7aa2f7".to_string(),
            symbol_color: "#ffffff".to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub root: String,
    pub folder_name: String,
    pub force_local_mise: bool,
    pub mise_path: Option<String>,
    /// An existing bin.exe outside Autark's bin folder; installs still land in
    /// Autark's bin folder because Autark always points bin at its own config.
    pub bin_path: Option<String>,
    pub bin_in_path: bool,
    pub open_tabs: Vec<String>,
    pub active_tab: Option<String>,
    pub marketplace_last_refresh: Option<u64>,
    /// The remembered marketplace branch or pull request; empty means the default branch.
    pub marketplace_source: String,
    /// Which catalogue channel the shared clone follows: empty for the default
    /// branch (stable), or `insider` and `dev`.
    pub marketplace_channel: String,
    pub tray_enabled: bool,
    pub start_with_windows: bool,
    pub close_to_tray: bool,
    pub experimental_local_apps: bool,
    /// Whether the first-run wizard has been completed.
    pub wizard_complete: bool,
    /// Whether interface animations run. Off means a cheaper, static UI.
    #[serde(default = "default_animations")]
    pub animations: bool,
    /// Which shell the terminal button opens: system, powershell, cmd, sh or bash.
    #[serde(default = "default_terminal")]
    pub terminal: String,
    /// Prompt style: "shell" keeps the shell's own prompt, "autark" uses the built-in
    /// theme and "custom" uses `terminal_prompt`.
    #[serde(default = "default_terminal_theme")]
    pub terminal_theme: String,
    /// The values edited by the terminal menu's Custom prompt option.
    #[serde(default)]
    pub terminal_prompt: PromptTheme,
    /// Shows the app preview (branch or pull request) controls. Remembered once enabled.
    pub developer_mode: bool,
    /// Runs install, update and other commands in a separate terminal that stays open.
    pub force_terminal_operations: bool,
    /// Keeps the secondary actions a recipe declares in one menu on the app page.
    pub collapse_actions: bool,
    /// Day bucket (unix seconds / 86400) of the last successful update notification.
    pub marketplace_notified_window: Option<u64>,
}

fn default_animations() -> bool {
    true
}

fn default_terminal() -> String {
    "system".to_string()
}

fn default_terminal_theme() -> String {
    "shell".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            root: default_root().to_string_lossy().to_string(),
            folder_name: DEFAULT_FOLDER_NAME.to_string(),
            force_local_mise: false,
            mise_path: None,
            bin_path: None,
            bin_in_path: false,
            open_tabs: Vec::new(),
            active_tab: None,
            marketplace_last_refresh: None,
            marketplace_source: String::new(),
            marketplace_channel: String::new(),
            tray_enabled: false,
            start_with_windows: false,
            close_to_tray: false,
            experimental_local_apps: false,
            wizard_complete: false,
            animations: true,
            terminal: default_terminal(),
            terminal_theme: default_terminal_theme(),
            terminal_prompt: PromptTheme::default(),
            developer_mode: false,
            force_terminal_operations: false,
            collapse_actions: true,
            marketplace_notified_window: None,
        }
    }
}

impl Settings {
    pub fn load_or_default() -> Self {
        let path = settings_path();
        fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .map(|mut settings| {
                settings.terminal_prompt = settings.terminal_prompt.migrated();
                settings
            })
            .unwrap_or_default()
    }

    pub fn root_path(&self) -> PathBuf {
        PathBuf::from(self.root.trim())
    }

    /// A folder picked in the dialog is the parent: Autark keeps its files in `<picked>\<folder name>`.
    /// Returns the new `root` and `folder_name`; picking a folder already named that way keeps it as is.
    pub fn adopt_picked_folder(picked: &str, folder_name: &str) -> (String, String) {
        let trimmed = folder_name.trim();
        let name = if trimmed.is_empty() {
            DEFAULT_FOLDER_NAME
        } else {
            trimmed
        };
        let picked = PathBuf::from(picked.trim());
        let already_named = picked
            .file_name()
            .and_then(|part| part.to_str())
            .is_some_and(|part| part.eq_ignore_ascii_case(name));
        let root = if already_named {
            picked
        } else {
            picked.join(name)
        };
        (root.to_string_lossy().to_string(), name.to_string())
    }

    pub fn save(&self) -> Result<()> {
        let root = self.root_path();
        fs::create_dir_all(&root)
            .with_context(|| format!("cannot create root folder {}", root.display()))?;
        let text = serde_json::to_string_pretty(self)?;
        fs::write(root.join("launcher-settings.json"), text).context("cannot write launcher-settings.json")?;
        write_pointer(&root)?;
        Ok(())
    }

    /// Renames the root folder when requested and keeps `root` in sync with `folder_name`.
    pub fn apply_folder_name(&mut self, move_folder: bool) -> Result<()> {
        let folder_name = {
            let trimmed = self.folder_name.trim();
            if trimmed.is_empty() {
                DEFAULT_FOLDER_NAME.to_string()
            } else {
                trimmed.to_string()
            }
        };
        self.folder_name = folder_name.clone();

        let current = self.root_path();
        let parent = current
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(default_root);
        let target = parent.join(&folder_name);
        if target == current {
            self.root = target.to_string_lossy().to_string();
            return Ok(());
        }
        if move_folder && current.exists() {
            if target.exists() {
                anyhow::bail!("invalid_argument: target folder already exists");
            }
            fs::create_dir_all(&parent)?;
            fs::rename(&current, &target).context("cannot rename the root folder")?;
        }
        self.root = target.to_string_lossy().to_string();
        Ok(())
    }
}

fn default_root() -> PathBuf {
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(DEFAULT_FOLDER_NAME)
}

pub fn pointer_path() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        if let Ok(exe) = env::current_exe() {
            if let Some(dir) = exe.parent() {
                if is_writable(dir) {
                    return dir.join("launcher-root.json");
                }
            }
        }
        let fallback = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(env::temp_dir)
            .join("Autark");
        let _ = fs::create_dir_all(&fallback);
        fallback.join("launcher-root.json")
    })
}

fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(".autark-settings-probe");
    if fs::write(&probe, b"probe").is_err() {
        return false;
    }
    let _ = fs::remove_file(&probe);
    true
}

pub fn active_root() -> PathBuf {
    let Ok(text) = fs::read_to_string(pointer_path()) else {
        return Settings::default().root_path();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Settings::default().root_path();
    };
    value
        .get("root")
        .and_then(|root| root.as_str())
        .filter(|root| !root.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| Settings::default().root_path())
}

pub fn settings_path() -> PathBuf {
    active_root().join("launcher-settings.json")
}

pub fn write_pointer(root: &Path) -> Result<()> {
    let path = pointer_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "root": root.to_string_lossy(),
    }))?;
    fs::write(path, text).context("cannot write launcher-root.json")
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn a_picked_folder_becomes_the_parent_of_the_root() {
        let (root, name) = Settings::adopt_picked_folder(r"D:\program", "Autark");
        assert_eq!(root, r"D:\program\Autark");
        assert_eq!(name, "Autark");
    }

    #[test]
    fn the_old_default_blue_is_softened() {
        let mut settings = super::Settings::default();
        settings.terminal_prompt.path_color = "#0000ee".to_string();
        assert_eq!(settings.terminal_prompt.clone().migrated().path_color, "#7aa2f7");
        settings.terminal_prompt.path_color = "#123456".to_string();
        assert_eq!(settings.terminal_prompt.clone().migrated().path_color, "#123456");
    }

    #[test]
    fn a_picked_folder_already_named_autark_is_the_root() {
        let (root, _) = Settings::adopt_picked_folder(r"D:\program\autark", "");
        assert_eq!(root, r"D:\program\autark");
    }
}
