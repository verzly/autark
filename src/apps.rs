use crate::{
    prefs::{self, Prefs},
    manifest::{self, AppSetting, Manifest, Requirements},
    marketplace,
    local,
    settings::{self, Settings},
    tools::{self, MiseInfo},
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager};

static CANCEL: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub enum AppChild {
    Native(Child),
    Managed(u32),
}

impl AppChild {
    fn id(&self) -> u32 {
        match self {
            Self::Native(child) => child.id(),
            Self::Managed(pid) => *pid,
        }
    }

    fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        match self {
            Self::Native(child) => Ok(child.try_wait()?),
            Self::Managed(pid) => crate::console::process_exit_status(*pid),
        }
    }

    fn kill(&mut self) {
        match self {
            Self::Native(child) => { let _ = child.kill(); }
            Self::Managed(pid) => crate::console::kill_process_tree(*pid),
        }
    }

    fn wait(&mut self) {
        if let Self::Native(child) = self {
            let _ = child.wait();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    NotInstalled,
    Installing,
    Installed,
    Starting,
    Running,
    Stopping,
    Updating,
    Removing,
    Failed,
}

impl Phase {
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            Phase::Installing
                | Phase::Starting
                | Phase::Stopping
                | Phase::Updating
                | Phase::Removing
        )
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
}

impl ErrorInfo {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }

    pub fn from_error(error: &anyhow::Error) -> Self {
        let text = format!("{error:#}");
        const CODES: [&str; 8] = [
            "operation_in_progress",
            "dependency_conflict",
            "approval_required",
            "confirm_required",
            "invalid_argument",
            "marketplace_missing",
            "app_not_found",
            "cancelled",
        ];
        for code in CODES {
            let prefix = format!("{code}: ");
            if let Some(message) = text.strip_prefix(&prefix) {
                return Self::new(code, message.to_string());
            }
        }
        if text.contains("cancelled by user") {
            return Self::new("cancelled", "operation cancelled");
        }
        Self::new("internal", text)
    }
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct StepInfo {
    pub index: u32,
    pub total: u32,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppState {
    pub id: String,
    pub local: bool,
    pub name: String,
    pub description: String,
    pub version_installed: Option<String>,
    pub version_app: Option<String>,
    pub version_latest: Option<String>,
    pub upstream: Option<String>,
    pub update_available: bool,
    /// The installed recipe's settings schema is older than the catalogue recipe.
    pub settings_update_available: bool,
    pub installed: bool,
    pub phase: Phase,
    /// A child process is still registered for this app, even if the phase says otherwise.
    pub running: bool,
    pub settings: Map<String, Value>,
    pub prefs: Prefs,
    pub settings_schema: Vec<AppSetting>,
    /// Settings the machine environment owns, with the value that wins.
    pub settings_locked: Vec<SettingsLock>,
    /// Buttons the manifest declares for this app.
    pub actions: Vec<AppAction>,
    /// Whether the manifest declares a start command.
    pub can_start: bool,
    pub url: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub icon_path: Option<String>,
    pub icon_data: Option<String>,
    pub requirements: Requirements,
    pub faq: Vec<manifest::FaqItem>,
    pub last_error: Option<ErrorInfo>,
    pub step: Option<StepInfo>,
    pub started_at: Option<u64>,
    pub elapsed_secs: Option<u64>,
    /// The preview branch or pull request this installation came from; None means stable.
    pub preview: Option<String>,
    /// True when the app came from a preview and the marketplace is back on its default branch.
    pub restore_available: bool,
    pub latest_upstream: Option<String>,
    pub source_ref: Option<String>,
    pub source_branch: Option<String>,
    pub source_releases: bool,
    pub installed_source_ref: Option<String>,
    pub source_reinstall_required: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsLock {
    pub key: String,
    pub var: String,
    pub value: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppAction {
    pub id: String,
    pub label: String,
    pub confirm: bool,
}

/// Settings the machine environment owns: any listed variable already set wins.
fn settings_locks(manifest: &Manifest) -> Vec<SettingsLock> {
    let mut locks = Vec::new();
    for setting in &manifest.settings {
        for name in &setting.locked_by {
            if let Ok(value) = std::env::var(name) {
                locks.push(SettingsLock {
                    key: setting.key.clone(),
                    var: name.clone(),
                    value,
                });
                break;
            }
        }
    }
    locks
}

#[derive(Clone, Debug)]
pub struct AppRecord {
    pub manifest: Manifest,
    pub local: bool,
    pub manifest_dir: PathBuf,
    pub settings: Map<String, Value>,
    pub prefs: Prefs,
    pub installed_version: Option<String>,
    pub app_version: Option<String>,
    pub version_latest: Option<String>,
    pub settings_update_available: bool,
    pub installed: bool,
    pub phase: Phase,
    pub url: Option<String>,
    pub last_error: Option<ErrorInfo>,
    pub step: Option<StepInfo>,
    pub started_at: Option<u64>,
    pub icon_data: Option<String>,
    pub preview: Option<String>,
    pub latest_upstream: Option<String>,
    pub installed_source_ref: Option<String>,
}

impl AppRecord {
    fn from_manifest(root: &Path, manifest_dir: &Path, catalogue: Manifest, in_catalogue: bool, local: bool) -> Self {
        let app_dir = manifest::app_dir(root, &catalogue.id);
        let installed_record = manifest::read_installed(&app_dir);
        let installed_preview = installed_record.as_ref().and_then(|record| record.source.clone());
        let installed_source_ref = installed_record.as_ref().and_then(|record| record.source_ref.clone());
        let version_latest = (in_catalogue && !local).then(|| catalogue.version.clone());
        let mut catalogue = catalogue;
        manifest::ensure_advanced_env(&mut catalogue);
        let mut local_recipe = Manifest::load(&app_dir).ok();
        if let Some(local) = &mut local_recipe {
            manifest::ensure_advanced_env(local);
        }
        // A recipe that only changes the settings schema is not applied on reload:
        // the app page offers it as a separate action next to Update.
        let (mut manifest, preview) = match (installed_record.is_some(), local_recipe) {
            (true, Some(local_recipe)) => (local_recipe, installed_preview),
            _ => (catalogue.clone(), None),
        };
        manifest::ensure_advanced_env(&mut manifest);
        let values = manifest::load_settings(&app_dir, &manifest);
        let prefs = prefs::load(&app_dir);
        let check = manifest
            .setup
            .installed_check
            .as_ref()
            .and_then(|template| manifest::expand(template, root, &app_dir, &values).ok())
            .map(|path| PathBuf::from(path).exists());
        let installed = installed_record.is_some() && check.unwrap_or(true);
        let settings_update_available = installed
            && in_catalogue
            && !local
            && preview.is_none()
            && !newer(&manifest.version, &catalogue.version)
            && (manifest.settings != catalogue.settings
                || manifest.env != catalogue.env
                || manifest.env_keep_parent != catalogue.env_keep_parent);
        // Setup copies a preview icon next to the installed recipe under its file
        // name, so the marketplace folder may not hold it any more.
        let icon_data = if preview.is_some() {
            manifest
                .icon
                .as_deref()
                .and_then(|icon| Path::new(icon).file_name())
                .and_then(|name| icon_data_url(&app_dir.join(name)))
                .or_else(|| read_icon_data(&manifest, manifest_dir))
        } else {
            read_icon_data(&manifest, manifest_dir)
        };
        Self {
            installed_version: installed_record
                .as_ref()
                .map(|record| record.version.clone())
                .filter(|_| installed),
            app_version: installed_record
                .as_ref()
                .and_then(|record| record.app_version.clone())
                .filter(|_| installed),
            version_latest,
            settings_update_available,
            installed,
            phase: if installed {
                Phase::Installed
            } else {
                Phase::NotInstalled
            },
            url: None,
            last_error: None,
            step: None,
            started_at: None,
            settings: values,
            prefs,
            manifest_dir: manifest_dir.to_path_buf(),
            icon_data,
            preview: preview.filter(|_| installed),
            latest_upstream: None,
            installed_source_ref,
            manifest,
            local,
        }
    }

    fn update_available(&self) -> bool {
        !self.local && self.installed
            && matches!(
                (&self.app_version, &self.latest_upstream),
                (Some(installed), Some(latest)) if upstream_newer(latest, installed)
            )
    }

    fn wire(&self, running: bool) -> AppState {
        let elapsed_secs = self
            .started_at
            .map(|started| now().saturating_sub(started));
        let source = self.manifest.setup.source.as_ref();
        let source_releases = source.and_then(crate::releases::github_repo).is_some();
        let branch = source.map(|source| source.branch.as_str());
        let source_ref = resolve_source_ref(self.prefs.source_ref.as_deref(), branch.filter(|_| !source_releases));
        let source_reinstall_required = self.installed && source_ref.is_some()
            && self.installed_source_ref != source_ref;
        AppState {
            id: self.manifest.id.clone(),
            local: self.local,
            name: self.manifest.name.clone(),
            description: self.manifest.description.clone(),
            version_installed: self.installed_version.clone(),
            version_app: self.app_version.clone(),
            version_latest: self.version_latest.clone(),
            upstream: self.manifest.upstream.clone(),
            update_available: self.update_available(),
            settings_update_available: self.settings_update_available,
            installed: self.installed,
            phase: self.phase,
            running,
            settings: self.settings.clone(),
            prefs: self.prefs.clone(),
            settings_schema: self.manifest.settings.clone(),
            settings_locked: settings_locks(&self.manifest),
            actions: self.manifest.actions.iter().map(|action| AppAction {
                id: action.id.clone(),
                label: action.label.clone(),
                confirm: action.confirm,
            }).collect(),
            can_start: !self.manifest.launch.run.is_empty(),
            url: self.url.clone(),
            homepage: self.manifest.homepage.clone(),
            license: self.manifest.license.clone(),
            icon_path: self.manifest.icon_path(&self.manifest_dir),
            icon_data: self.icon_data.clone(),
            requirements: self.manifest.requirements.clone(),
            faq: self.manifest.faq.clone(),
            last_error: self.last_error.clone(),
            step: self.step.clone(),
            started_at: self.started_at,
            elapsed_secs,
            preview: self.preview.clone(),
            restore_available: self.preview.is_some(),
            latest_upstream: self.latest_upstream.clone(),
            source_ref,
            source_branch: branch.map(str::to_string),
            source_releases,
            installed_source_ref: self.installed_source_ref.clone(),
            source_reinstall_required,
        }
    }
}

fn resolve_source_ref(preference: Option<&str>, branch: Option<&str>) -> Option<String> {
    preference.filter(|value| !value.trim().is_empty())
        .or(branch)
        .map(str::to_string)
}
fn setup_source_ref(
    source: Option<&manifest::Source>,
    preference: Option<&str>,
    latest_tag: impl FnOnce(&str) -> Result<Option<String>>,
) -> Result<Option<String>> {
    let Some(source) = source else { return Ok(None) };
    if let Some(selected) = resolve_source_ref(preference, None) {
        return Ok(Some(selected));
    }
    if let Some(repo) = crate::releases::github_repo(source) {
        if let Some(tag) = latest_tag(&repo)? {
            let reference = format!("refs/tags/{tag}");
            validate_source_ref(Some(&reference))?;
            return Ok(Some(reference));
        }
    }
    Ok(Some(source.branch.clone()))
}

pub fn app_releases(shared: &Shared, id: &str, page: u32) -> Result<crate::releases::ReleasePage> {
    let record = find_record(shared, id)?;
    let repo = record.manifest.setup.source.as_ref().and_then(crate::releases::github_repo)
        .context("invalid_argument: this app has no GitHub source repository")?;
    crate::releases::list(&repo, page)
}

#[cfg(test)]
mod source_ref_tests {
    use super::*;

    #[test]
    fn setup_prefers_latest_release_unless_the_user_pins_a_ref() {
        let mut source = manifest::Source { url: "https://github.com/alice/app.git".into(), branch: "main".into() };
        assert_eq!(setup_source_ref(Some(&source), None, |repo| {
            assert_eq!(repo, "alice/app");
            Ok(Some("v2".into()))
        }).unwrap().as_deref(), Some("refs/tags/v2"));
        for selected in ["refs/tags/v1", "main", "custom"] {
            assert_eq!(setup_source_ref(Some(&source), Some(selected), |_| {
                panic!("an explicit ref must not query GitHub")
            }).unwrap().as_deref(), Some(selected));
        }
        assert_eq!(setup_source_ref(Some(&source), None, |_| Ok(None)).unwrap().as_deref(), Some("main"));
        assert!(setup_source_ref(Some(&source), None, |_| bail!("rate limited")).is_err());
        source.url = "https://gitlab.com/alice/app.git".into();
        assert_eq!(setup_source_ref(Some(&source), None, |_| {
            panic!("a non-GitHub source must not query GitHub")
        }).unwrap().as_deref(), Some("main"));
    }

    fn write_recipe(dir: &Path, recipe: &Manifest, source: Option<&str>) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("app.json"), serde_json::to_vec(recipe).unwrap()).unwrap();
        manifest::write_installed(dir, &recipe.version, Some("5.0"), source.unwrap_or(""), None).unwrap();
        fs::write(dir.join("settings.json"), r#"{"old":7}"#).unwrap();
    }

    fn test_setting(key: &str) -> manifest::AppSetting {
        serde_json::from_value(serde_json::json!({
            "key": key, "label": key, "kind": "number", "default": 1
        })).unwrap()
    }

    #[test]
    fn source_ref_prefers_nonempty_preference_then_manifest_branch() {
        assert_eq!(resolve_source_ref(Some("v1.2"), Some("main")).as_deref(), Some("v1.2"));
        assert_eq!(resolve_source_ref(None, Some("main")).as_deref(), Some("main"));
        assert_eq!(resolve_source_ref(Some(" "), Some("main")).as_deref(), Some("main"));
    }

    #[test]
    fn app_bin_names_only_claims_files_directly_in_autark_bin() {
        assert_eq!(
            claimed_bin_names(Some("{root}/bin/mntwatch.exe"), Some("{root}/bin/mntwatch.exe")),
            vec!["mntwatch.exe"]
        );
        assert_eq!(
            claimed_bin_names(Some("{root}\\bin\\tool.exe"), Some("{root}/app/tool.exe")),
            vec!["tool.exe"]
        );
        assert!(claimed_bin_names(Some("{root}/apps/x/tool.exe"), None).is_empty());
        assert!(claimed_bin_names(Some("{root}/bin/sub/tool.exe"), None).is_empty());
    }

    #[test]
    fn metadata_only_recipe_bump_skips_setup_changes() {
        let mut local = Manifest::default();
        local.version = "1.0.0".into();
        let mut catalogue = local.clone();
        catalogue.version = "1.0.1".into();
        assert!(recipe_can_apply(&local, &catalogue, "1.0.0", "1.0.1"));
        assert!(!recipe_can_apply(&local, &catalogue, "1.0.1", "1.0.1"));
        catalogue.setup.tools.insert("git".into(), "latest".into());
        assert!(!recipe_can_apply(&local, &catalogue, "1.0.0", "1.0.1"));
    }

    #[test]
    fn versions_file_requires_schema_one_and_reinstall_compares_refs() {
        let versions: VersionsFile = serde_json::from_str(r#"{"schema":1,"updated":"2026-01-01","apps":{"demo":"v2"}}"#).unwrap();
        assert_eq!(versions.apps.get("demo").map(String::as_str), Some("v2"));
        let broken = serde_json::from_str::<VersionsFile>(r#"{"schema":2,"apps":{}}"#).unwrap();
        assert_ne!(broken.schema, 1);
        assert_ne!(Some("v1").map(str::to_string), resolve_source_ref(None, Some("main")));
    }

    #[test]
    fn upstream_comparison_normalizes_prefix_and_installed_detail_suffix() {
        assert!(!upstream_newer("v0.11.1", "0.11.1"));
        assert!(!upstream_newer("V0.11.1", "v0.11.1 | build detail"));
        assert!(!upstream_newer("0.11.0", "0.11.1 | detail"));
        assert!(upstream_newer("v0.11.2", "0.11.1 | detail"));
    }

    #[test]
    fn source_ref_validation_allows_empty_and_common_refs_but_rejects_unsafe_values() {
        for value in [None, Some(""), Some("v1.2.3"), Some("main"), Some("feature/foo"), Some("0123456789abcdef")] {
            assert!(validate_source_ref(value).is_ok(), "{value:?}");
        }
        for value in [Some("-option"), Some("feature branch"), Some("bad\nref"), Some("path..ref")] {
            assert!(validate_source_ref(value).is_err(), "{value:?}");
        }
    }

    #[test]
    fn update_available_uses_upstream_app_version_not_recipe_version() {
        let mut record = AppRecord::from_manifest(
            Path::new("."),
            Path::new("."),
            Manifest::default(),
            true,
            false,
        );
        record.installed = true;
        record.installed_version = Some("1.0.0".into());
        record.version_latest = Some("2.0.0".into());
        record.app_version = Some("1.0.0".into());
        record.latest_upstream = Some("1.0.0".into());
        assert!(!record.update_available());
        record.latest_upstream = Some("1.0.1".into());
        assert!(record.update_available());
    }

    #[test]
    fn reload_keeps_installed_schema_and_settings_when_catalogue_is_newer() {
        let dir = std::env::temp_dir().join(format!("autark-reload-schema-{}", now()));
        let app_dir = manifest::app_dir(&dir, "demo");
        let mut installed = Manifest::default();
        installed.id = "demo".into();
        installed.name = "Demo".into();
        installed.description = "Fixture".into();
        installed.version = "1.0".into();
        installed.settings = vec![test_setting("old")];
        write_recipe(&app_dir, &installed, None);
        assert_eq!(Manifest::load(&app_dir).unwrap().settings[0].key, "old");
        let mut catalogue = installed.clone();
        catalogue.version = "2.0".into();
        catalogue.settings = vec![test_setting("new")];
        let snapshot = fs::read(app_dir.join("app.json")).unwrap();
        let values = fs::read(app_dir.join("settings.json")).unwrap();
        let record = AppRecord::from_manifest(&dir, &dir, catalogue.clone(), true, false);
        assert!(record.manifest.settings.iter().any(|setting| setting.key == "old"), "{:?}", record.manifest.settings.iter().map(|setting| &setting.key).collect::<Vec<_>>());
        assert!(!record.manifest.settings.iter().any(|setting| setting.key == "new"));
        assert!(record.settings_update_available);
        assert_eq!(fs::read(app_dir.join("app.json")).unwrap(), snapshot);
        assert_eq!(fs::read(app_dir.join("settings.json")).unwrap(), values);
        catalogue.version = "1.0".into();
        let same_version = AppRecord::from_manifest(&dir, &dir, catalogue, true, false);
        assert!(same_version.settings_update_available);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reload_suppresses_older_catalogue_preview_and_failed_install_check() {
        let dir = std::env::temp_dir().join(format!("autark-reload-gates-{}", now()));
        let app_dir = manifest::app_dir(&dir, "demo");
        let mut installed = Manifest::default();
        installed.id = "demo".into();
        installed.name = "Demo".into();
        installed.description = "Fixture".into();
        installed.version = "2.0".into();
        installed.settings = vec![test_setting("old")];
        write_recipe(&app_dir, &installed, None);
        let mut older = installed.clone();
        older.version = "1.0".into();
        older.settings = vec![test_setting("new")];
        let record = AppRecord::from_manifest(&dir, &dir, older, true, false);
        assert!(!record.settings_update_available);
        let mut preview = installed.clone();
        preview.version = "3.0".into();
        write_recipe(&app_dir, &preview, Some("feature"));
        assert_eq!(manifest::read_installed(&app_dir).unwrap().source.as_deref(), Some("feature"));
        let record = AppRecord::from_manifest(&dir, &dir, installed.clone(), true, false);
        assert!(!record.settings_update_available);
        assert_eq!(record.preview.as_deref(), Some("feature"));
        let mut broken = installed.clone();
        broken.setup.installed_check = Some("missing".into());
        write_recipe(&app_dir, &broken, None);
        let mut changed_catalogue = installed;
        changed_catalogue.version = "3.0".into();
        changed_catalogue.settings = vec![test_setting("new")];
        let record = AppRecord::from_manifest(&dir, &dir, changed_catalogue, true, false);
        assert!(!record.installed);
        assert!(!record.settings_update_available);
        fs::remove_dir_all(dir).unwrap();
    }
}

/// Only a strictly newer recipe may overwrite an installed app.
fn newer(latest: &str, installed: &str) -> bool {
    fn parts(value: &str) -> Vec<String> {
        value
            .trim()
            .trim_start_matches(|c| c == 'v' || c == 'V')
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|part| !part.is_empty())
            .map(str::to_ascii_lowercase)
            .collect()
    }
    let (left, right) = (parts(latest), parts(installed));
    for (a, b) in left.iter().zip(right.iter()) {
        let order = match (a.parse::<u64>(), b.parse::<u64>()) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            _ => a.cmp(b),
        };
        if !order.is_eq() {
            return order.is_gt();
        }
    }
    left.len() > right.len()
}

fn upstream_newer(latest: &str, installed: &str) -> bool {
    let installed = installed.split_once(" | ").map_or(installed, |(version, _)| version).trim();
    let latest = latest.trim().trim_start_matches(['v', 'V']);
    let installed = installed.trim_start_matches(['v', 'V']);
    newer(latest, installed)
}

fn read_icon_data(manifest: &Manifest, manifest_dir: &Path) -> Option<String> {
    icon_data_url(Path::new(&manifest.icon_path(manifest_dir)?))
}

fn icon_data_url(path: &Path) -> Option<String> {
    use base64::Engine;
    let bytes = std::fs::read(path).ok()?;
    let mime = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "image/png",
    };
    Some(format!(
        "data:{};base64,{}",
        mime,
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct MarketplaceInfo {
    pub path: String,
    pub url: String,
    pub exists: bool,
    pub refreshing: bool,
    pub last_refresh: Option<u64>,
    pub error: Option<ErrorInfo>,
    /// The catalogue channel the clone follows; empty means the default branch.
    pub source: String,
    #[serde(skip)]
    pub latest_versions: HashMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Operation {
    pub app_id: String,
    pub kind: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct State {
    pub settings: Settings,
    pub settings_path: String,
    pub settings_exists: bool,
    pub marketplace: MarketplaceInfo,
    pub apps: Vec<AppState>,
    pub operations: Vec<Operation>,
    pub busy: bool,
    pub mise: MiseInfo,
    pub bin: tools::BinInfo,
    pub git: tools::GitInfo,
    pub terminal: tools::TerminalInfo,
    pub pg0: tools::Pg0Info,
}

#[derive(Clone, Debug, Serialize)]
pub struct LogLine {
    pub app_id: String,
    pub line: String,
}

pub struct Core {
    pub settings: Settings,
    pub records: Vec<AppRecord>,
    pub marketplace: MarketplaceInfo,
    pub mise: MiseInfo,
    pub bin: tools::BinInfo,
    pub git: tools::GitInfo,
    pub terminal: tools::TerminalInfo,
    pub pg0: tools::Pg0Info,
}

pub struct Shared {
    pub core: Mutex<Core>,
    pub operations: Mutex<HashMap<String, Operation>>,
    pub children: Mutex<HashMap<String, AppChild>>,
    /// Live shells behind the output pane, one per open app page.
    pub terminals: Mutex<HashMap<String, crate::terminal::Session>>,
}

impl Shared {
    pub fn new() -> Self {
        let settings = Settings::load_or_default();
        let root = settings.root_path();
        let mut core = Core {
            settings: settings.clone(),
            mise: tools::probe(&settings),
            bin: tools::probe_bin(&settings, &settings.root_path()),
            git: tools::probe_git(&settings),
            terminal: tools::probe_terminal(&root),
            pg0: tools::probe_pg0(&root),
            records: Vec::new(),
            marketplace: MarketplaceInfo {
                path: marketplace::dir(&root).to_string_lossy().to_string(),
                url: settings::MARKETPLACE_URL.to_string(),
                exists: false,
                refreshing: false,
                last_refresh: settings.marketplace_last_refresh,
                error: None,
                source: String::new(),
                latest_versions: HashMap::new(),
            },
        };
        // Preview sources are picked per app now; the shared clone follows the
        // selected channel. A source left by an older build is dropped here.
        core.settings.marketplace_source.clear();
        let channel = core.settings.marketplace_channel.clone();
        core.marketplace.source = channel.clone();
        if marketplace::applied_source(&root) != channel {
            if let Err(error) = marketplace::sync(&root, &channel) {
                core.marketplace.error = Some(ErrorInfo::from_error(&error));
            }
        }
        load_catalogue(&mut core);
        Self {
            core: Mutex::new(core),
            operations: Mutex::new(HashMap::new()),
            children: Mutex::new(HashMap::new()),
            terminals: Mutex::new(HashMap::new()),
        }
    }

    pub fn root(&self) -> PathBuf {
        self.core
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .settings
            .root_path()
    }

    pub fn plugin_settings(&self) -> Settings {
        self.core
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .settings
            .clone()
    }
}

/// Quotes a logged argument so a multi-line payload cannot swallow the flags after it.
fn echo_arg(arg: &str) -> String {
    if !arg.contains([' ', '\t', '\n', '"']) {
        return arg.to_string();
    }
    let quoted = format!("\"{}\"", arg.replace('"', "\\\""));
    if arg.contains('\n') {
        format!("{quoted}\n")
    } else {
        quoted
    }
}

/// Frees the app's port when the listener is an orphaned process from the app folder.
/// A process outside the app folder is left alone, so an unrelated service is never killed.
fn reclaim_own_port(url: &str, app_dir: &Path, app_id: &str) -> Result<Option<u16>> {
    let parsed = url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .and_then(|host| host.rsplit(':').next())
        .and_then(|port| port.parse::<u16>().ok());
    let Some(port) = parsed else {
        return Ok(None);
    };
    let script = format!(
        "$c=Get-NetTCPConnection -LocalPort {port} -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1; if ($c) {{ $p=Get-Process -Id $c.OwningProcess -ErrorAction SilentlyContinue; $w=Get-CimInstance Win32_Process -Filter \"ProcessId=$($c.OwningProcess)\" -ErrorAction SilentlyContinue; Write-Output \"$($c.OwningProcess)|$($p.Path)|$($w.CommandLine)\" }}"
    );
    let Ok(output) = crate::tools::new_command("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
    else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let mut parts = text.split('|');
    let Some(pid) = parts.next() else {
        return Ok(None);
    };
    if pid.trim().is_empty() {
        return Ok(None);
    }
    let path = parts.next().unwrap_or("").to_lowercase();
    let command_line = parts.next().unwrap_or("").to_lowercase();
    let dir = app_dir.to_string_lossy().to_lowercase();
    let app = app_id.to_lowercase();
    // Only app-specific evidence proves ownership; an unknown owner is reported, never killed.
    let owned = !dir.is_empty()
        && (path.starts_with(&dir)
            || command_line.contains(&dir)
            || (!app.is_empty() && command_line.contains(&app)));
    if !owned {
        let name = if path.is_empty() { "unknown process".to_string() } else { path.clone() };
        bail!(
            "port {port} is held by PID {pid} ({name}). Stop it or change the port in the app settings."
        );
    }
    let _ = crate::tools::new_command("taskkill")
        .args(["/PID", pid, "/F"])
        .output();
    Ok(Some(port))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn backup_settings(app_dir: &std::path::Path) -> Result<Option<String>> {
    let current = app_dir.join("settings.json");
    if !current.is_file() {
        return Ok(None);
    }
    for suffix in 0u32.. {
        let name = if suffix == 0 {
            format!("settings.json.bak-{}", now())
        } else {
            format!("settings.json.bak-{}-{suffix}", now())
        };
        let mut backup = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(app_dir.join(&name));
        match backup {
            Ok(ref mut file) => {
                std::io::copy(&mut std::fs::File::open(&current)?, file)?;
                return Ok(Some(name));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    unreachable!()
}

fn read_settings_strict(app_dir: &Path) -> Result<Map<String, Value>> {
    let path = app_dir.join("settings.json");
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| format!("cannot parse {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn write_settings_schema_files(
    app_dir: &Path,
    recipe: &Manifest,
    values: &Map<String, Value>,
) -> Result<()> {
    let settings_path = app_dir.join("settings.json");
    let recipe_path = app_dir.join("app.json");
    let settings_bytes = serde_json::to_vec_pretty(values)?;
    let recipe_bytes = serde_json::to_vec_pretty(recipe)?;
    let old_settings = match fs::read(&settings_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("cannot read existing settings before schema update"),
    };
    let old_recipe = fs::read(&recipe_path).context("cannot read installed app.json before schema update")?;
    if let Err(error) = fs::write(&settings_path, settings_bytes) {
        if let Some(bytes) = old_settings {
            fs::write(&settings_path, bytes).context("cannot roll back settings after settings write failure")?;
        } else {
            fs::remove_file(&settings_path)
                .or_else(|remove_error| {
                    if remove_error.kind() == std::io::ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(remove_error)
                    }
                })
                .context("cannot remove partial settings after settings write failure")?;
        }
        return Err(error).context("cannot write migrated settings");
    }
    if let Err(error) = fs::write(&recipe_path, recipe_bytes) {
        let recipe_rollback = fs::write(&recipe_path, &old_recipe);
        let settings_rollback = match old_settings {
            Some(bytes) => fs::write(&settings_path, bytes),
            None => {
                fs::remove_file(&settings_path).or_else(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
                })
            }
        };
        if let Err(rollback) = recipe_rollback {
            return Err(rollback).context("cannot roll back app.json after snapshot write failure");
        }
        if let Err(rollback) = settings_rollback {
            return Err(rollback).context("cannot roll back settings after snapshot write failure");
        }
        return Err(error).context("cannot write updated app.json snapshot");
    }
    Ok(())
}

/// Moves values whose setting the new recipe dropped into the Advanced
/// environment textbox, and returns what has no environment form.
fn migrate_removed_settings(
    old: &Manifest,
    new: &Manifest,
    stored: &Map<String, Value>,
    values: &mut Map<String, Value>,
) -> (Vec<String>, Vec<String>) {
    let new_keys: std::collections::HashSet<&str> =
        new.settings.iter().map(|setting| setting.key.as_str()).collect();
    let mut migrated = Vec::new();
    let mut dropped = Vec::new();
    for setting in &old.settings {
        if new_keys.contains(setting.key.as_str()) {
            continue;
        }
        let Some(value) = stored.get(&setting.key) else {
            continue;
        };
        let name = old.env.iter().find_map(|(name, template)| {
            (template.trim() == format!("{{settings.{}}}", setting.key)).then(|| name.clone())
        });
        let Some(text) = manifest::env_text(value) else {
            dropped.push(setting.key.clone());
            continue;
        };
        let Some(name) = name else {
            dropped.push(setting.key.clone());
            continue;
        };
        if let Some(template) = new.env.get(&name) {
            if template.contains("{settings.") {
                dropped.push(setting.key.clone());
                continue;
            }
            if template.trim() == text {
                continue;
            }
        }
        migrated.push(format!("{name}={text}"));
    }
    if !migrated.is_empty() {
        let current = values
            .get(manifest::ADVANCED_ENV)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_end()
            .to_string();
        let mut text = current.clone();
        let mut used: Vec<String> = current
            .lines()
            .filter_map(|line| line.split('=').next())
            .map(|name| name.trim().to_string())
            .collect();
        for line in &migrated {
            let name = line.split('=').next().unwrap_or("").trim().to_string();
            if used.contains(&name) {
                continue;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
            used.push(name);
        }
        values.insert(manifest::ADVANCED_ENV.to_string(), Value::String(text));
    }
    (migrated, dropped)
}

fn with_settings_schema(mut installed: Manifest, catalogue: &Manifest) -> Manifest {
    installed.settings = catalogue.settings.clone();
    installed.env = catalogue.env.clone();
    installed.env_keep_parent = catalogue.env_keep_parent.clone();
    manifest::ensure_advanced_env(&mut installed);
    installed
}

fn app_update_manifest(
    installed: Manifest,
    catalogue: Option<Manifest>,
    preview: Option<String>,
) -> (Manifest, Option<String>) {
    let update_catalogue =
        catalogue.filter(|candidate| newer(&candidate.version, &installed.version));
    let mut recipe = update_catalogue.unwrap_or_else(|| installed.clone());
    recipe = with_settings_schema(recipe, &installed);
    manifest::ensure_advanced_env(&mut recipe);
    let preview = if recipe.version != installed.version && preview.is_some() {
        None
    } else {
        preview
    };
    (recipe, preview)
}

/// Rebuilds the catalogue from the marketplace clone plus installed app snapshots.
pub fn load_catalogue(core: &mut Core) -> Vec<String> {
    let root = core.settings.root_path();
    let market_dir = marketplace::dir(&root);
    core.marketplace.path = market_dir.to_string_lossy().to_string();
    core.marketplace.url = settings::MARKETPLACE_URL.to_string();
    core.marketplace.exists = market_dir.join("marketplace.json").exists();
    core.marketplace.latest_versions = fs::read_to_string(market_dir.join("versions.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<VersionsFile>(&text).ok())
        .filter(|versions| versions.schema == 1)
        .map(|versions| versions.apps)
        .unwrap_or_default();

    let mut warnings = Vec::new();
    let mut discovered: Vec<(PathBuf, Manifest, bool, bool)> = Vec::new();
    if core.marketplace.exists {
        match marketplace::scan(&root) {
            Ok(result) => {
                warnings = result.warnings;
                core.marketplace.error = None;
                for scanned in result.manifests {
                    discovered.push((scanned.dir, scanned.manifest, true, scanned.local));
                }
            }
            Err(error) => core.marketplace.error = Some(ErrorInfo::from_error(&error)),
        }
    }

    let apps_root = root.join("apps");
    if let Ok(entries) = fs::read_dir(&apps_root) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if discovered.iter().any(|(_, manifest, _, _)| manifest.id == id) {
                continue;
            }
            match Manifest::load(&entry.path()) {
                Ok(manifest) => {
                    let local = local::dir(&root).join(&id).is_dir();
                    discovered.push((entry.path(), manifest, false, local));
                }
                Err(_) => continue,
            }
        }
    }

    // Local apps must stay visible even when the marketplace clone is missing.
    if let Ok(entries) = fs::read_dir(local::dir(&root)) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if discovered.iter().any(|(_, manifest, _, _)| manifest.id == id) {
                continue;
            }
            match Manifest::load(&entry.path()) {
                Ok(manifest) => discovered.push((entry.path(), manifest, false, true)),
                Err(error) => warnings.push(format!("{id}: {error:#}")),
            }
        }
    }

    // One marketplace list: the list keeps the order the user already sees, and an app
    // known from a previously selected source stays visible when the current one omits it.
    let order: Vec<String> = core
        .records
        .iter()
        .map(|record| record.manifest.id.clone())
        .collect();
    let mut previous: HashMap<String, AppRecord> = core
        .records
        .drain(..)
        .map(|record| (record.manifest.id.clone(), record))
        .collect();
    let mut records = Vec::with_capacity(discovered.len() + previous.len());
    for (dir, manifest, in_catalogue, local) in discovered {
        let mut record = AppRecord::from_manifest(&root, &dir, manifest, in_catalogue, local);
        record.latest_upstream = core.marketplace.latest_versions.get(&record.manifest.id).cloned();
        if let Some(old) = previous.remove(&record.manifest.id) {
            if old.phase.is_busy() || old.phase == Phase::Running {
                record.phase = old.phase;
                record.url = old.url.clone();
                record.last_error = old.last_error.clone();
                record.step = old.step.clone();
                record.started_at = old.started_at;
                record.installed = old.installed;
                record.installed_version = old.installed_version.clone();
                record.app_version = old.app_version.clone();
            }
        }
        records.push(record);
    }
    for id in &order {
        if let Some(record) = previous.remove(id) {
            // An uninstalled leftover exists only in the old recipe. It cannot be
            // installed from the current catalogue, so it is dropped instead of
            // running a recipe whose source is no longer known.
            if record.installed {
                records.push(record);
            }
        }
    }
    // Retained apps take their previous slot instead of moving to the end.
    records.sort_by_key(|record| {
        order
            .iter()
            .position(|id| id == &record.manifest.id)
            .unwrap_or(usize::MAX)
    });
    core.records = records;
    warnings
}

#[cfg(test)]
fn recipe_can_apply(local: &Manifest, catalogue: &Manifest, installed: &str, latest: &str) -> bool {
    catalogue.version == latest && newer(latest, installed) && local.setup == catalogue.setup
}
#[derive(Deserialize)]
struct VersionsFile {
    schema: u32,
    #[serde(default)]
    apps: HashMap<String, String>,
}

/// Binary file names in Autark's bin that an app manifest claims as its own.
/// They belong to the marketplace app, not to the built-in tools.
fn app_bin_names(manifest: &Manifest) -> Vec<String> {
    claimed_bin_names(
        manifest.setup.installed_check.as_deref(),
        manifest.setup.version_check.as_deref().and_then(|argv| argv.first()).map(String::as_str),
    )
}

fn claimed_bin_names(installed_check: Option<&str>, version_program: Option<&str>) -> Vec<String> {
    fn add(names: &mut Vec<String>, template: Option<&str>) {
        let Some(rest) = template
            .and_then(|value| value.strip_prefix("{root}/bin/").or_else(|| value.strip_prefix("{root}\\bin\\")))
        else {
            return;
        };
        if rest.is_empty() || rest.contains(['/', '\\']) {
            return;
        }
        if !names.iter().any(|name| name.eq_ignore_ascii_case(rest)) {
            names.push(rest.to_string());
        }
    }
    let mut names = Vec::new();
    add(&mut names, installed_check);
    add(&mut names, version_program);
    names
}

pub fn wire(shared: &Shared) -> State {
    let operations: Vec<Operation> = shared
        .operations
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .values()
        .cloned()
        .collect();
    let live: Vec<String> = shared
        .children
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .keys()
        .cloned()
        .collect();
    let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    let mut pg0 = core.pg0.clone();
    pg0.used_by = installed_pg0_names(core.records.iter().map(|record| (
        record.manifest.name.as_str(),
        record.installed,
        record.manifest.requirements.pg0,
    )));
    let busy = !operations.is_empty() || core.marketplace.refreshing;
    // App binaries live in the same folder as the built-in tools but belong to
    // their marketplace app, so the built-in list must not offer them.
    let app_bins: Vec<String> = core
        .records
        .iter()
        .flat_map(|record| app_bin_names(&record.manifest))
        .collect();
    let mut mise = core.mise.clone();
    mise.bin
        .retain(|entry| !app_bins.iter().any(|name| name.eq_ignore_ascii_case(&entry.name)));
    State {
        settings: core.settings.clone(),
        settings_path: settings::settings_path().to_string_lossy().to_string(),
        settings_exists: settings::settings_path().exists(),
        marketplace: core.marketplace.clone(),
        apps: core.records.iter().map(|record| record.wire(live.iter().any(|id| *id == record.manifest.id))).collect(),
        operations,
        busy,
        mise,
        bin: core.bin.clone(),
        git: core.git.clone(),
        terminal: core.terminal.clone(),
        pg0,
    }
}

pub fn emit_state(app: &AppHandle, shared: &Shared) {
    let _ = app.emit("state", wire(shared));
}

pub fn log(app: &AppHandle, app_id: &str, line: impl Into<String>) {
    let line = line.into();
    if let Some(shared) = app.try_state::<Arc<Shared>>() {
        let terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(session) = terminals.values().find(|session| session.app_id() == app_id) {
            let _ = session.queue_log(&line);
            return;
        }
    }
    let _ = app.emit(
        "log",
        LogLine {
            app_id: app_id.to_string(),
            line,
        },
    );
}

fn mutate(app: &AppHandle, shared: &Shared, id: &str, update: impl FnOnce(&mut AppRecord)) {
    {
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(record) = core
            .records
            .iter_mut()
            .find(|record| record.manifest.id == id)
        {
            update(record);
        }
    }
    emit_state(app, shared);
}

fn find_record(shared: &Shared, id: &str) -> Result<AppRecord> {
    let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    core.records
        .iter()
        .find(|record| record.manifest.id == id)
        .cloned()
        .with_context(|| format!("app_not_found: {id}"))
}

pub fn reserve(shared: &Shared, app_id: &str, kind: &str) -> Result<()> {
    let mut operations = shared
        .operations
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    reserve_in(&mut operations, app_id, kind)?;
    clear_cancel(app_id);
    Ok(())
}

fn reserve_in(
    operations: &mut HashMap<String, Operation>,
    app_id: &str,
    kind: &str,
) -> Result<()> {
    let setup = matches!(kind, "install" | "update");
    if operations.contains_key("pg0.exe") {
        bail!("operation_in_progress: a pg0 operation is running");
    }
    if operations.contains_key(app_id) {
        bail!("operation_in_progress: this app is already busy");
    }
    if matches!(kind, "settings_update" | "marketplace")
        && operations.values().any(|op| {
            matches!(kind, "settings_update") && op.kind == "marketplace"
                || kind == "marketplace" && op.kind == "settings_update"
        })
    {
        bail!("operation_in_progress: marketplace or settings schema update is running");
    }
    if kind == "update_all" || setup {
        if operations.values().any(|op| {
            op.kind == "update_all" || matches!(op.kind.as_str(), "install" | "update")
        }) {
            bail!("operation_in_progress: another setup is running");
        }
    }
    operations.insert(
        app_id.to_string(),
        Operation {
            app_id: app_id.to_string(),
            kind: kind.to_string(),
        },
    );
    Ok(())
}

pub fn pg0_dependents(shared: &Shared) -> Vec<String> {
    let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    installed_pg0_names(core.records.iter().map(|record| (
        record.manifest.name.as_str(),
        record.installed,
        record.manifest.requirements.pg0,
    )))
}

pub fn pg0_removal_preflight(shared: &Shared) -> Result<()> {
    let names = pg0_dependents(shared);
    let mut operations = shared.operations.lock().unwrap_or_else(|error| error.into_inner());
    pg0_preflight_in(&mut operations, &names)
}

fn installed_pg0_names<'a>(records: impl Iterator<Item = (&'a str, bool, bool)>) -> Vec<String> {
    let mut names: Vec<String> = records
        .filter(|(_, installed, requires_pg0)| *installed && *requires_pg0)
        .map(|(name, _, _)| name.to_string())
        .collect();
    names.sort();
    names.dedup();
    names
}

pub fn reserve_pg0_removal(shared: &Shared) -> Result<()> {
    let mut operations = shared.operations.lock().unwrap_or_else(|error| error.into_inner());
    reserve_pg0_in(&mut operations)
}

fn reserve_pg0_in(operations: &mut HashMap<String, Operation>) -> Result<()> {
    if !operations.is_empty() {
        bail!("operation_in_progress: another operation is running");
    }
    operations.insert("pg0.exe".to_string(), Operation {
        app_id: "pg0.exe".to_string(),
        kind: "pg0_remove".to_string(),
    });
    Ok(())
}

fn pg0_preflight_in(
    operations: &mut HashMap<String, Operation>,
    names: &[String],
) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    operations.remove("pg0.exe");
    bail!("dependency_conflict: pg0 cannot be uninstalled while these apps are installed: {}", names.join(", "))
}

#[cfg(test)]
mod pg0_tests {
    use super::*;

    #[test]
    fn pg0_names_include_installed_stopped_apps_only_and_sort_multiple_names() {
        let names = installed_pg0_names(
            [
                ("Running", true, true),
                ("Stopped B", true, true),
                ("Stopped A", true, true),
                ("Not installed", false, true),
                ("Private pg0", true, false),
            ]
            .into_iter(),
        );
        assert_eq!(names, ["Running", "Stopped A", "Stopped B"]);
    }

    #[test]
    fn pg0_removal_reservation_conflicts_with_all_recipe_setup_kinds_both_ways() {
        for kind in ["install", "update", "reinstall", "update_all", "marketplace", "refresh"] {
            let mut operations = HashMap::new();
            reserve_pg0_in(&mut operations).unwrap();
            assert!(reserve_in(&mut operations, "app", kind).is_err(), "{kind}");

            let mut operations = HashMap::new();
            reserve_in(&mut operations, "app", kind).unwrap();
            assert!(reserve_pg0_in(&mut operations).is_err(), "{kind}");
        }
    }

    #[test]
    fn settings_schema_reservation_conflicts_with_marketplace_and_same_app_settings_save() {
        let mut operations = HashMap::new();
        reserve_in(&mut operations, "app", "settings_update").unwrap();
        assert!(reserve_in(&mut operations, "", "marketplace").is_err());
        assert!(reserve_in(&mut operations, "app", "save_settings").is_err());

        let mut operations = HashMap::new();
        reserve_in(&mut operations, "", "marketplace").unwrap();
        assert!(reserve_in(&mut operations, "app", "settings_update").is_err());

        let mut operations = HashMap::new();
        reserve_in(&mut operations, "app", "save_settings").unwrap();
        assert!(reserve_in(&mut operations, "app", "settings_update").is_err());
    }

    #[test]
    fn pg0_rejected_preflight_releases_and_empty_preflight_keeps_reservation() {
        let mut operations = HashMap::new();
        reserve_pg0_in(&mut operations).unwrap();
        let error = pg0_preflight_in(
            &mut operations,
            &["App A".to_string(), "App B".to_string()],
        );
        assert!(error.unwrap_err().to_string().contains("App A, App B"));
        assert!(!operations.contains_key("pg0.exe"));

        reserve_pg0_in(&mut operations).unwrap();
        pg0_preflight_in(&mut operations, &[]).unwrap();
        assert!(operations.contains_key("pg0.exe"));
    }
}

pub fn release(shared: &Shared, app_id: &str) {
    if let Ok(mut operations) = shared.operations.lock() {
        operations.remove(app_id);
    }
    clear_cancel(app_id);
}

pub fn cancel(app_id: &str) {
    let mut cancelled = CANCEL.lock().unwrap_or_else(|error| error.into_inner());
    if !cancelled.iter().any(|id| id == app_id) {
        cancelled.push(app_id.to_string());
    }
}

fn clear_cancel(app_id: &str) {
    let mut cancelled = CANCEL.lock().unwrap_or_else(|error| error.into_inner());
    cancelled.retain(|id| id != app_id);
}

fn is_cancelled(app_id: &str) -> bool {
    CANCEL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .any(|id| id == app_id)
}

fn check_cancel(app_id: &str) -> Result<()> {
    if is_cancelled(app_id) {
        bail!("cancelled: operation cancelled");
    }
    Ok(())
}

fn set_phase(app: &AppHandle, shared: &Shared, id: &str, phase: Phase) {
    mutate(app, shared, id, |record| {
        record.phase = phase;
        if phase != Phase::Running && !phase.is_busy() {
            record.step = None;
        }
        if phase == Phase::Failed {
            record.url = None;
            record.started_at = None;
        }
    });
}

fn step_begin(app: &AppHandle, shared: &Shared, id: &str, index: u32, total: u32, name: &str) {
    mutate(app, shared, id, |record| {
        record.step = Some(StepInfo {
            index,
            total,
            name: name.to_string(),
        })
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SetupKind {
    Install,
    Update,
}

impl SetupKind {
    fn phase(self) -> Phase {
        match self {
            SetupKind::Install => Phase::Installing,
            SetupKind::Update => Phase::Updating,
        }
    }
}

pub fn setup(app: &AppHandle, shared: &Shared, id: &str, kind: SetupKind) -> Result<()> {
    let snapshot = find_record(shared, id)?;
    if snapshot.phase == Phase::Running || snapshot.phase == Phase::Starting {
        bail!("stop the app before running setup");
    }
    require_terminal_gate(app, shared, id, false)?;
    // Setup writes app files and installs tools; it does not delete the app folder,
    // so keep the existing console instead of ending it and losing its scrollback.
    let mut manifest = snapshot.manifest.clone();
    let mut preview = snapshot.preview.clone();
    let core_settings = shared
        .core
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .settings
        .clone();
    let root = core_settings.root_path();
    let force_local_mise = core_settings.force_local_mise;
    let app_dir = manifest::app_dir(&root, id);
    if kind == SetupKind::Update {
        let installed_recipe = Manifest::load(&app_dir)?;
        let catalogue = Manifest::load(&marketplace::dir(&root).join("apps").join(id)).ok();
        (manifest, preview) = app_update_manifest(installed_recipe, catalogue, preview);
    }
    manifest::ensure_advanced_env(&mut manifest);
    let values = manifest::load_settings(&app_dir, &manifest);
    let target_source_ref = setup_source_ref(
        manifest.setup.source.as_ref(),
        snapshot.prefs.source_ref.as_deref(),
        crate::releases::latest_tag,
    )?;

    set_phase(app, shared, id, kind.phase());
    mutate(app, shared, id, |record| {
        record.last_error = None;
        record.url = None;
        record.started_at = None;
    });

    let mut total = 2u32 + manifest.setup.steps.len() as u32;
    if !manifest.setup.tools.is_empty() {
        total += 2;
    }
    if manifest.setup.source.is_some() {
        total += 1;
    }
    let mut index = 0u32;

    index += 1;
    step_begin(app, shared, id, index, total, "Preparing folders");
    let runtime = root.join("runtime");
    for sub in [
        "tmp",
        "mise-data",
        "mise-config",
        "mise-cache",
        "mise-state",
        "bin",
    ] {
        fs::create_dir_all(runtime.join(sub))?;
    }
    fs::create_dir_all(tools::bin_dir(&root))?;
    for sub in [
        "app",
        "user-data/roaming",
        "user-data/local",
        "runtime/tmp",
        "runtime/uv-cache",
    ] {
        fs::create_dir_all(app_dir.join(sub))?;
    }
    if let Some(name) = backup_settings(&app_dir)? {
        log(app, id, format!("settings backed up to {name}"));
    }
    manifest::save_settings(&app_dir, &values)?;
    manifest::snapshot_manifest(&app_dir, &manifest)?;
    // Copy the recipe icon into the app folder so the card keeps it when the
    // marketplace clone switches to another source.
    if let Some(icon) = manifest.icon_path(&snapshot.manifest_dir) {
        let icon = PathBuf::from(icon);
        if let Some(name) = icon.file_name() {
            let target = app_dir.join(name);
            if icon.is_file() && icon != target {
                fs::copy(&icon, &target)?;
            }
        }
    }
    check_cancel(id)?;

    if !manifest.setup.tools.is_empty() {
        index += 1;
        step_begin(app, shared, id, index, total, "Writing mise.toml");
        write_mise_toml(&app_dir, &manifest)?;
        check_cancel(id)?;

        index += 1;
        step_begin(app, shared, id, index, total, "Installing tools");
        ensure_mise(app, shared, id, &root, force_local_mise)?;
        let mut command = mise_command(&root, force_local_mise);
        command.arg("--cd").arg(&app_dir).arg("install");
        apply_environment(&mut command, &root, &app_dir, &manifest, &values)?;
        command.current_dir(&app_dir);
        run_streaming(app, shared, id, "mise install".to_string(), command, "operation", false)?;
    }

    if let Some(source) = manifest.setup.source.clone() {
        index += 1;
        step_begin(app, shared, id, index, total, "Fetching source");
        sync_source(app, shared, id, &root, &app_dir, &manifest, &values, &source, target_source_ref.as_deref())?;
    }

    for step in manifest.setup.steps.clone() {
        if let Some(key) = &step.when_setting {
            if values.get(key) != Some(&Value::Bool(true)) {
                log(app, id, format!("skipping setup step `{}`: {key} is off", step.name));
                continue;
            }
        }
        index += 1;
        step_begin(app, shared, id, index, total, &step.name);
        match run_step(
            app,
            shared,
            id,
            &root,
            &app_dir,
            &manifest,
            &values,
            &step,
            force_local_mise,
        ) {
            Ok(()) => {}
            Err(error) if step.optional => {
                log(app, id, format!("optional step failed: {error:#}"));
            }
            Err(error) => return Err(error),
        }
    }

    index += 1;
    step_begin(app, shared, id, index, total, "Finishing");
    let app_version = read_app_version(app, id, &root, &app_dir, &manifest, &values, force_local_mise);
    if let Some(check) = &manifest.setup.installed_check {
        let path = PathBuf::from(manifest::expand(check, &root, &app_dir, &values)?);
        if !path.exists() {
            bail!(
                "the app did not land in its folder: {} is missing. A system environment variable may have redirected the installer.",
                path.display()
            );
        }
    }
    manifest::write_installed(
        &app_dir,
        &manifest.version,
        app_version.as_deref(),
        preview.as_deref().unwrap_or(""),
        target_source_ref.as_deref(),
    )?;
    let version = manifest.version.clone();
    mutate(app, shared, id, |record| {
        record.manifest = manifest.clone();
        record.installed = true;
        record.installed_version = Some(version);
        record.app_version = app_version;
        record.preview = preview;
        record.installed_source_ref = target_source_ref.clone();
        record.phase = Phase::Installed;
        record.step = None;
        record.last_error = None;
        record.url = None;
        record.started_at = None;
    });
    log(app, id, "app is ready");
    Ok(())
}

pub fn install(app: &AppHandle, shared: &Shared, id: &str, kind: SetupKind) -> Result<()> {
    // An update can run while the app still holds its Python environment. Stop the
    // app and its leftover process tree before setup replaces files under it.
    if kind == SetupKind::Update {
        stop_inner(app, shared, id)?;
    }
    let result = setup(app, shared, id, kind);
    if let Err(error) = &result {
        let info = ErrorInfo::from_error(error);
        mutate(app, shared, id, |record| {
            // A refused or failed setup must not hide a live app: keep the run phase
            // so Stop stays available, otherwise the process is unreachable.
            if !matches!(record.phase, Phase::Running | Phase::Starting) {
                record.phase = Phase::Failed;
            }
            record.last_error = Some(info);
            record.step = None;
        });
    }
    result
}

pub fn update_settings_schema(app: &AppHandle, shared: &Shared, id: &str) -> Result<()> {
    let record = find_record(shared, id)?;
    if !record.installed || record.local || record.preview.is_some() {
        bail!("invalid_argument: settings schema update requires a stable installed marketplace app");
    }
    if record.phase.is_busy() || record.phase == Phase::Running || record.phase == Phase::Starting {
        bail!("operation_in_progress: stop the app before updating settings");
    }
    let settings = shared.core.lock().unwrap_or_else(|error| error.into_inner()).settings.clone();
    let root = settings.root_path();
    let app_dir = manifest::app_dir(&root, id);
    let catalogue_dir = marketplace::dir(&root).join("apps").join(id);
    let mut catalogue = Manifest::load(&catalogue_dir)?;
    manifest::ensure_advanced_env(&mut catalogue);
    let mut old = Manifest::load(&app_dir)?;
    manifest::ensure_advanced_env(&mut old);
    if newer(&old.version, &catalogue.version) {
        bail!("invalid_argument: catalogue settings schema is older than installed recipe");
    }
    if old.settings == catalogue.settings
        && old.env == catalogue.env
        && old.env_keep_parent == catalogue.env_keep_parent
    {
        bail!("invalid_argument: no settings schema update is available");
    }
    let updated = with_settings_schema(old.clone(), &catalogue);
    let stored = read_settings_strict(&app_dir)?;
    let mut values = stored.clone();
    let (migrated, dropped) = migrate_removed_settings(&old, &updated, &stored, &mut values);
    values.retain(|key, _| updated.settings.iter().any(|setting| &setting.key == key));
    let values = manifest::validate_settings(&updated, &values, &app_dir)?;
    let backup = backup_settings(&app_dir)?;
    write_settings_schema_files(&app_dir, &updated, &values)?;
    if let Some(name) = backup {
        log(app, id, format!("settings backed up to {name}"));
    }
    if !migrated.is_empty() {
        let names: Vec<&str> = migrated.iter().map(|line| line.split('=').next().unwrap_or("")).collect();
        log(app, id, format!("settings moved into Advanced environment: {}", names.join(", ")));
    }
    if !dropped.is_empty() {
        log(app, id, format!("settings dropped by the new recipe with no environment form: {}", dropped.join(", ")));
    }
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(record) = core.records.iter_mut().find(|record| record.manifest.id == id) {
        record.manifest = updated;
        record.settings = values;
        record.settings_update_available = false;
    }
    drop(core);
    emit_state(app, shared);
    Ok(())
}


fn write_mise_toml(app_dir: &Path, manifest: &Manifest) -> Result<()> {
    let mut text =
        String::from("# Managed by Autark. Change tools in the marketplace manifest instead.\n[tools]\n");
    for (tool, version) in &manifest.setup.tools {
        text.push_str(&format!("{tool} = \"{version}\"\n"));
    }
    fs::write(app_dir.join("mise.toml"), text).context("cannot write mise.toml")
}

fn run_step(
    app: &AppHandle,
    shared: &Shared,
    id: &str,
    root: &Path,
    app_dir: &Path,
    manifest: &Manifest,
    values: &Map<String, Value>,
    step: &manifest::Step,
    force_local_mise: bool,
) -> Result<()> {
    let program = manifest::expand(&step.run[0], root, app_dir, values)?;
    let args = step.run[1..]
        .iter()
        .map(|arg| manifest::expand(arg, root, app_dir, values))
        .collect::<Result<Vec<_>>>()?;
    let mut command = if manifest.setup.tools.is_empty() {
        tools::new_command(&program)
    } else {
        let mut command = mise_command(root, force_local_mise);
        command
            .arg("--cd")
            .arg(app_dir)
            .arg("exec")
            .arg("--")
            .arg(&program);
        command
    };
    command.args(&args);
    apply_environment(&mut command, root, app_dir, manifest, values)?;
    command.current_dir(app_dir);
    let mut label = program;
    if !args.is_empty() {
        label.push(' ');
        label.push_str(&args.join(" "));
    }
    run_streaming(app, shared, id, label, command, "operation", false)
}

fn sync_source(
    app: &AppHandle,
    shared: &Shared,
    id: &str,
    root: &Path,
    app_dir: &Path,
    manifest: &Manifest,
    values: &Map<String, Value>,
    source: &manifest::Source,
    target_ref: Option<&str>,
) -> Result<()> {
    let dir = app_dir.join("source");
    let checkout = dir.join(".git").exists();
    let target_ref = target_ref.filter(|target_ref| *target_ref != source.branch);
    // Fetch a requested ref before the branch reset. A missing ref must fail while
    // the existing checkout is still intact, not after it has been switched.
    let target_commit = if checkout {
        target_ref
            .map(|target_ref| -> Result<String> {
                let mut command = tools::new_command("git");
                command
                    .arg("-C")
                    .arg(&dir)
                    .args(["fetch", "--depth", "1", "origin", target_ref]);
                apply_environment(&mut command, root, app_dir, manifest, values)?;
                run_streaming(
                    app,
                    shared,
                    id,
                    format!("git fetch --depth 1 origin {target_ref}"),
                    command,
                    "operation",
                    false,
                )
                .with_context(|| {
                    format!(
                        "invalid_argument: source ref `{target_ref}` is not available from {}",
                        source.url
                    )
                })?;
                let mut command = tools::new_command("git");
                command.arg("-C").arg(&dir).args(["rev-parse", "FETCH_HEAD"]);
                apply_environment(&mut command, root, app_dir, manifest, values)?;
                let output = command.output().context("cannot read the fetched source commit")?;
                if !output.status.success() {
                    bail!("invalid_argument: source ref `{target_ref}` does not resolve to a commit");
                }
                let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if commit.is_empty() {
                    bail!("invalid_argument: source ref `{target_ref}` does not resolve to a commit");
                }
                Ok(commit)
            })
            .transpose()?
    } else {
        None
    };
    if checkout {
        for args in [
            vec!["fetch", "--depth", "1", "origin", source.branch.as_str()],
            vec!["reset", "--hard", "FETCH_HEAD"],
            vec!["clean", "-fd"],
        ] {
            let mut command = tools::new_command("git");
            command.arg("-C").arg(&dir).args(&args);
            apply_environment(&mut command, root, app_dir, manifest, values)?;
            run_streaming(app, shared, id, format!("git {}", args.join(" ")), command, "operation", false)?;
        }
    } else {
        if dir.exists() {
            fs::remove_dir_all(&dir).context("cannot clear a partial source checkout")?;
        }
        let target = dir.to_string_lossy().to_string();
        let mut command = tools::new_command("git");
        command.args([
            "clone",
            "--depth",
            "1",
            "--branch",
            source.branch.as_str(),
            source.url.as_str(),
            target.as_str(),
        ]);
        apply_environment(&mut command, root, app_dir, manifest, values)?;
        run_streaming(app, shared, id, "git clone".to_string(), command, "operation", false)?;
    }
    if let Some(target_ref) = target_ref {
        if let Some(commit) = target_commit {
            for args in [
                vec!["checkout", "--detach", commit.as_str()],
                vec!["clean", "-fd"],
            ] {
                let mut command = tools::new_command("git");
                command.arg("-C").arg(&dir).args(&args);
                apply_environment(&mut command, root, app_dir, manifest, values)?;
                let label = format!("git checkout --detach {target_ref}");
                run_streaming(app, shared, id, label, command, "operation", false)?;
            }
        } else {
            for args in [
                vec!["fetch", "--depth", "1", "origin", target_ref],
                vec!["checkout", "--detach", "FETCH_HEAD"],
                vec!["clean", "-fd"],
            ] {
                let mut command = tools::new_command("git");
                command.arg("-C").arg(&dir).args(&args);
                apply_environment(&mut command, root, app_dir, manifest, values)?;
                run_streaming(app, shared, id, format!("git {}", args.join(" ")), command, "operation", false)?;
            }
        }
    }
    Ok(())
}

fn read_app_version(
    app: &AppHandle,
    id: &str,
    root: &Path,
    app_dir: &Path,
    manifest: &Manifest,
    values: &Map<String, Value>,
    force_local_mise: bool,
) -> Option<String> {
    let check = manifest.setup.version_check.as_ref()?;
    let program = manifest::expand(&check[0], root, app_dir, values).ok()?;
    let args = check[1..]
        .iter()
        .map(|arg| manifest::expand(arg, root, app_dir, values).ok())
        .collect::<Option<Vec<_>>>()?;
    let mut command = if manifest.setup.tools.is_empty() {
        tools::new_command(&program)
    } else {
        let mut command = mise_command(root, force_local_mise);
        command
            .arg("--cd")
            .arg(app_dir)
            .arg("exec")
            .arg("--")
            .arg(&program);
        command
    };
    command.args(&args);
    apply_environment(&mut command, root, app_dir, manifest, values).ok()?;
    command.current_dir(app_dir).stdin(Stdio::null());
    let output = command.output().ok()?;
    if !output.status.success() {
        log(app, id, "reading the app version failed");
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .next_back()?
        .to_string();
    log(app, id, format!("app version {version}"));
    Some(version)
}

fn mise_command(root: &Path, force_local: bool) -> Command {
    let settings = Settings { root: root.to_string_lossy().to_string(), force_local_mise: force_local, ..Settings::load_or_default() };
    tools::new_command(tools::resolve(&settings, root).unwrap_or_else(|| PathBuf::from("mise")))
}

fn mise_available(root: &Path, force_local: bool) -> bool {
    let settings = Settings { root: root.to_string_lossy().to_string(), force_local_mise: force_local, ..Settings::load_or_default() };
    tools::probe(&settings).available
}

fn ensure_mise(app: &AppHandle, shared: &Shared, id: &str, root: &Path, force_local: bool) -> Result<()> {
    if mise_available(root, force_local) {
        return Ok(());
    }
    if std::env::var_os("MISE_BIN").is_some() && !force_local {
        bail!("invalid_argument: MISE_BIN does not point to a working mise");
    }
    log(app, id, "mise was not found, downloading a local copy");
    tools::install_local(app, shared, id, root)
}

pub fn run_tool_streaming(app: &AppHandle, shared: &Shared, id: &str, label: String, command: Command) -> Result<()> {
    run_streaming(app, shared, id, label, command, "operation", true)
}

pub fn refresh_mise(shared: &Arc<Shared>) {
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    core.mise = tools::probe(&core.settings);
    core.bin = tools::probe_bin(&core.settings, &core.settings.root_path());
    core.git = tools::probe_git(&core.settings);
    core.terminal = tools::probe_terminal(&core.settings.root_path());
}

fn apply_environment(
    command: &mut Command,
    root: &Path,
    app_dir: &Path,
    manifest: &Manifest,
    values: &Map<String, Value>,
) -> Result<()> {
    command.env_clear();
    const PASSTHROUGH: [&str; 15] = [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "PATHEXT",
        "SystemDrive",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "NUMBER_OF_PROCESSORS",
        "USERNAME",
        "PROCESSOR_ARCHITECTURE",
    ];
    for key in PASSTHROUGH {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let runtime = root.join("runtime");
    let user_data = app_dir.join("user-data");
    let temp = app_dir.join("runtime").join("tmp");
    command
        .env("HOME", app_dir.join("app"))
        .env("APPDATA", user_data.join("roaming"))
        .env("LOCALAPPDATA", user_data.join("local"))
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("UV_CACHE_DIR", app_dir.join("runtime").join("uv-cache"))
        .env("MISE_DATA_DIR", runtime.join("mise-data"))
        .env("MISE_CONFIG_DIR", runtime.join("mise-config"))
        .env("MISE_CACHE_DIR", runtime.join("mise-cache"))
        .env("MISE_STATE_DIR", runtime.join("mise-state"))
        .env("MISE_TMP_DIR", runtime.join("tmp"))
        // bin keeps one install and one config for every shell, app and tool.
        .env("BIN_INSTALL_DIR", crate::tools::bin_dir(root))
        .env("BIN_CONFIG", crate::tools::ensure_bin_config(root));
    // Autark's bin folder comes first, so recipes and the apps they launch call
    // the tools installed there by name, the way the terminal already does.
    let mut path_entries = vec![crate::tools::bin_dir(root)];
    path_entries.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    if let Ok(path) = std::env::join_paths(path_entries) {
        command.env("PATH", path);
    }
    // A var listed in `env_keep_parent` keeps the parent value when the machine
    // defines that exact name, so a machine-wide HF_HOME is never shadowed while
    // the other listed names still come from the manifest.
    let kept: Vec<&String> = manifest
        .env_keep_parent
        .iter()
        .filter(|name| std::env::var_os(name).is_some())
        .collect();
    for name in &kept {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for (key, value) in &manifest.env {
        if kept.iter().any(|name| *name == key) {
            continue;
        }
        command.env(key, manifest::expand(value, root, app_dir, values)?);
    }
    // The Advanced environment textbox is applied last, so a line there wins
    // over a mapped setting, a constant or a inherited variable.
    if let Some(text) = values.get(manifest::ADVANCED_ENV).and_then(Value::as_str) {
        for (name, value) in manifest::parse_advanced_env(text)? {
            command.env(name, value);
        }
    }
    Ok(())
}

/// The command line as the shell would show it: quotes only where needed.
fn render_command(command: &Command) -> String {
    let quote = |text: &std::ffi::OsStr| {
        let text = text.to_string_lossy();
        if text.contains(' ') || text.contains('"') {
            format!("\"{}\"", text.replace('"', "\\\""))
        } else {
            text.into_owned()
        }
    };
    let mut parts = vec![quote(command.get_program())];
    parts.extend(command.get_args().map(quote));
    parts.join(" ")
}

/// A bash-safe version of the command for the shell's own history: quote everything
/// that the shell would otherwise split or unescape, including Windows paths.
fn render_shell_command(command: &Command) -> String {
    let quote = |text: &std::ffi::OsStr| {
        let text = text.to_string_lossy();
        if text.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=+,".contains(c)) {
            text.into_owned()
        } else {
            format!("'{}'", text.replace('\'', "'\\''"))
        }
    };
    let mut parts = vec![quote(command.get_program())];
    parts.extend(command.get_args().map(quote));
    parts.join(" ")
}

fn run_streaming(
    app: &AppHandle,
    shared: &Shared,
    id: &str,
    label: String,
    command: Command,
    kind: &str,
    inherit_env: bool,
) -> Result<()> {
    let started = std::time::Instant::now();
    let echo = render_command(&command);
    let mut taking_over = false;
    let mut requested = false;
    let (session_id, token) = loop {
        if is_cancelled(id) {
            bail!("cancelled: operation cancelled");
        }
        let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(session) = terminals.values_mut().find(|session| session.app_id() == id) {
            let state = session.gate_state();
            if session.is_ready() || (kind == "stop" && state == "app_running") {
                let session_id = session.session_id().to_string();
                session.queue_log(&format!("$ {echo}"))?;
                // Write the entry before the job starts. A fast job can finish and print
                // its prompt before this caller resumes, and that prompt reads the file.
                if kind != "app" {
                    // bash strips backslashes from an unquoted history entry, so its own
                    // recalled Windows paths would fail. Quoting keeps the entry runnable.
                    let history = if session.shell() == "bash" {
                        render_shell_command(&command)
                    } else {
                        echo.clone()
                    };
                    session.record_history(&history);
                }
                let token = session.submit_operation(&command, kind, inherit_env, app, id)?;
                break (session_id, token);
            } else if session.can_take_over() {
                if !taking_over {
                    session.start_gate()?;
                    taking_over = true;
                }
            } else if matches!(state, "managed" | "app_running" | "cancelling") && kind != "stop" {
                bail!("terminal is busy with a foreground job");
            }
        } else if !requested {
            // The UI retries a failed console on this request. Emit it once so a
            // failed mount cannot be restarted on every 250 ms poll.
            let _ = app.emit("terminal-request", TerminalRequest { app_id: id.to_string() });
            requested = true;
        }
        if started.elapsed() > Duration::from_secs(30) {
            bail!("terminal is unavailable; open its console and try again");
        }
        drop(terminals);
        thread::sleep(Duration::from_millis(250));
    };
    let dir = crate::console::session_path(&session_id)?;
    let wait_started = std::time::Instant::now();
    let mut release_started: Option<std::time::Instant> = None;
    loop {
        {
            let terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
            let session = terminals.get(&session_id)
                .ok_or_else(|| anyhow::anyhow!("terminal session ended while waiting for the job"))?;
            if matches!(session.gate_state(), "error" | "exited") {
                bail!("terminal helper became unavailable while waiting for the job");
            }
        }
        if is_cancelled(id) {
            let _ = std::fs::write(dir.join(format!("{token}.cancel")), b"cancel");
        }
        if let Some(status) = crate::console::read_status(&session_id, &token)? {
            if matches!(status.state.as_str(), "Exited" | "Cancelled" | "SpawnFailed") {
                let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
                let session = terminals.get_mut(&session_id)
                    .ok_or_else(|| anyhow::anyhow!("terminal session ended before job completion"))?;
                let state = session.gate_state();
                if state == "error" || state == "exited" {
                    bail!("terminal helper became unavailable during job completion");
                }
                // A finite takeover ends when the helper hands the console back to the shell.
                if kind != "app" && state != "interactive" {
                    let started = *release_started.get_or_insert_with(std::time::Instant::now);
                    if started.elapsed() > Duration::from_secs(20) {
                        bail!("terminal helper did not release the completed job");
                    }
                    drop(terminals);
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
            }
            match status.state.as_str() {
                "Exited" => {
                    let code = status.code.unwrap_or(-1);
                    if code != 0 {
                        bail!("child command failed: exited with code {code}");
                    }
                    return Ok(());
                }
                "Cancelled" => {
                    bail!("cancelled: operation cancelled");
                }
                "SpawnFailed" => {
                    bail!("cannot start `{label}`: {}", status.message.unwrap_or_default());
                }
                "Started" => {
                    if kind == "app" {
                        return Ok(());
                    }
                }
                _ => bail!("terminal helper returned an unknown job status"),
            }
        } else if wait_started.elapsed() > Duration::from_secs(20) {
            bail!("terminal helper did not publish job status");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Clone, serde::Serialize)]
struct TerminalRequest {
    app_id: String,
}

fn stream_lines<R: Read>(stream: R, is_error: bool, app: &AppHandle, app_id: &str) {
    let mut reader = BufReader::new(stream);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&buffer).to_string();
        for line in text.split(['\r', '\n']) {
            let line = strip_ansi(line);
            let line = line.trim_end();
            if line.trim().is_empty() {
                continue;
            }
            log(
                app,
                app_id,
                if is_error {
                    format!("! {line}")
                } else {
                    line.to_string()
                },
            );
        }
    }
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.next() == Some('[') {
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn kill_child(shared: &Shared, id: &str) {
    let child = shared
        .children
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(id);
    if let Some(mut child) = child {
        let pid = child.id().to_string();
        let _ = tools::new_command("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .output();
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub fn start(app: &AppHandle, shared: &Arc<Shared>, id: &str) -> Result<()> {
    reserve(shared, id, "start")?;
    let result = require_terminal_gate(app, shared, id, false).and_then(|_| start_inner(app, shared, id));
    release(shared, id);
    result
}

pub fn run_action(app: &AppHandle, shared: &Arc<Shared>, id: &str, action_id: &str) -> Result<()> {
    let record = find_record(shared, id)?;
    let action = record.manifest.actions.iter().find(|action| action.id == action_id)
        .cloned().ok_or_else(|| anyhow::anyhow!("invalid_argument: unknown action"))?;
    reserve(shared, id, "action")?;
    let result = (|| {
        require_terminal_gate(app, shared, id, false)?;
        let settings = shared.plugin_settings();
        let root = settings.root_path();
        let app_dir = manifest::app_dir(&root, id);
        let values = record.settings.clone();
        let args = action.run.iter()
            .map(|arg| manifest::expand(arg, &root, &app_dir, &values))
            .collect::<Result<Vec<_>>>()?;
        let (program, args) = args.split_first()
            .ok_or_else(|| anyhow::anyhow!("invalid_argument: unknown action"))?;
        let mut command = if record.manifest.setup.tools.is_empty() {
            let mut command = tools::new_command(program);
            command.args(args);
            command
        } else {
            let mut command = mise_command(&root, settings.force_local_mise);
            command.arg("--cd").arg(&app_dir).arg("exec").arg("--").arg(program).args(args);
            command
        };
        apply_environment(&mut command, &root, &app_dir, &record.manifest, &values)?;
        command.current_dir(&app_dir);
        let mut label = program.clone();
        if !args.is_empty() {
            label.push(' ');
            label.push_str(&args.join(" "));
        }
        run_streaming(app, shared, id, label, command, "operation", false)?;
        if let Some(url) = action.url {
            let url = manifest::expand(&url, &root, &app_dir, &values)?;
            if let Err(error) = tauri_plugin_opener::open_url(&url, None::<&str>) {
                log(app, id, format!("could not open action URL: {error}"));
            }
        }
        Ok(())
    })();
    release(shared, id);
    emit_state(app, shared);
    result
}

/// What a renderer needs to show a console: the live session it must use, its pane header,
/// the tail of the earlier output, and whether it attached to a console that was already open.
#[derive(serde::Serialize)]
pub struct OpenedTerminal {
    pub session_id: String,
    pub header: Vec<String>,
    pub output: String,
    pub attached: bool,
}

/// Opens a shell session behind an app's output pane.
/// A live console can serve a new renderer. A booting/error helper and an unmanaged
/// foreground job have no usable prompt, so they are replaced.
fn console_attach(state: &str) -> bool {
    !matches!(state, "interactive" | "booting" | "error")
}

pub fn open_terminal(
    app: &AppHandle,
    shared: &Arc<Shared>,
    id: &str,
    session_id: &str,
    cols: u16,
    rows: u16,
) -> Result<OpenedTerminal> {
    let prior_session = {
        let terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
        if terminals.contains_key(session_id) {
            bail!("invalid_argument: terminal session already exists");
        }
        terminals.iter().find(|(_, session)| session.app_id() == id)
            .map(|(old_id, session)| (old_id.clone(), session.gate_state()))
    };
    if let Some((old_id, state)) = prior_session {
        // Every live console is adopted: a webview reload must not lose its scrollback
        // or the running app. Only a helper that never finished booting, an unmanaged
        // foreground job, or a failed helper starts over.
        if console_attach(&state) {
            let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(session) = terminals.get_mut(&old_id) {
                session.ready(app)?;
                return Ok(OpenedTerminal {
                    session_id: old_id.clone(),
                    header: Vec::new(),
                    output: session.recent_output(),
                    attached: true,
                });
            }
            // The console ended between the two looks: fall through and start one.
        }
        let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mut old) = terminals.remove(&old_id) {
            if state == "ready" {
                old.shutdown_idle(app)?;
            }
        }
    }
    let settings = shared.plugin_settings();
    let root = settings.root_path();
    let (record, shells, builtin) = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        let record = core.records.iter().find(|record| record.manifest.id == id).cloned();
        let builtin = if record.is_none() {
            let version = match id.to_ascii_lowercase().as_str() {
                "mise.exe" => Some(core.mise.version.clone()),
                "git.exe" => Some(core.git.version.clone()),
                "pg0.exe" => Some(core.pg0.version.clone()),
                "bin.exe" => Some(None),
                _ => {
                    let entry = core.mise.bin.iter().find(|entry| entry.name.eq_ignore_ascii_case(id) && Path::new(&entry.path).is_file());
                    entry.map(|entry| entry.version.clone())
                }
            };
            version.map(|version| (id.to_string(), version))
        } else {
            None
        };
        (record, core.terminal.clone(), builtin)
    };
    let (app_dir, app_name, app_version, isolated_env, probe) = if let Some(record) = record {
        let app_dir = manifest::app_dir(&root, id);
        // Git Bash mounts the app's temporary directory as /tmp at startup.
        let temp = app_dir.join("runtime").join("tmp");
        fs::create_dir_all(&temp).with_context(|| format!("cannot create {}", temp.display()))?;
        let mut probe = tools::new_command("cmd.exe");
        apply_environment(&mut probe, &root, &app_dir, &record.manifest, &record.settings)?;
        (app_dir, record.manifest.name, record.manifest.version, true, probe)
    } else if let Some((name, version)) = builtin {
        let mut probe = tools::new_command("cmd.exe");
        tools::environment(&mut probe, &root);
        (root.clone(), name, version.unwrap_or_default(), false, probe)
    } else {
        bail!("invalid_argument: unknown app or built-in console target");
    };
    let envs: Vec<(OsString, OsString)> = probe
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                (key.to_os_string(), value.to_os_string())
            })
        })
        .collect::<Vec<_>>();
    // Return the pane header separately from shell output.
    let header = vec![
        if app_version.is_empty() { app_name } else { format!("{app_name} v{app_version}") },
        app_dir.display().to_string(),
        "Autark bin and mise shims are on PATH".to_string(),
    ];
    let session =
        crate::terminal::open_session(&root, &app_dir, id, session_id, &settings.terminal, &shells, &envs, isolated_env, &settings.terminal_theme, &settings.terminal_prompt, cols, rows)?;
    let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
    if terminals.contains_key(session_id) {
        bail!("invalid_argument: terminal session already exists");
    }
    terminals.insert(session_id.to_string(), session);
    terminals.get_mut(session_id).unwrap().start_output(app, id.to_string(), session_id.to_string());
    Ok(OpenedTerminal { session_id: session_id.to_string(), header, output: String::new(), attached: false })
}

/// Replace an idle console's shell with the current terminal setting, keeping its session id
/// so the renderer can reuse the same terminal model.
pub fn restart_terminal(
    app: &AppHandle,
    shared: &Arc<Shared>,
    session_id: &str,
    cols: u16,
    rows: u16,
) -> Result<Vec<String>> {
    let (app_id, state) = {
        let terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
        let session = terminals
            .get(session_id)
            .ok_or_else(|| anyhow::anyhow!("invalid_argument: terminal session not found"))?;
        (session.app_id().to_string(), session.gate_state())
    };
    if !matches!(state, "ready" | "interactive" | "booting" | "error") {
        bail!("terminal session is {state}; finish or cancel the running job, then switch the terminal type");
    }
    {
        let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
        // Dropping the old session closes its shell before the new one starts.
        terminals.remove(session_id);
    }
    let terminal = open_terminal(app, shared, &app_id, session_id, cols, rows)?;
    if terminal.attached {
        bail!("terminal is busy with a foreground job");
    }
    Ok(terminal.header)
}

pub fn write_terminal(app: &AppHandle, shared: &Shared, id: &str, data: &str) -> Result<()> {
    let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
    let session = terminals.get_mut(id).ok_or_else(|| anyhow::anyhow!("invalid_argument: terminal session not found"))?;
    session.write(app, data)
}

pub fn resize_terminal(shared: &Shared, id: &str, cols: u16, rows: u16) -> Result<()> {
    let terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
    let session = terminals.get(id).ok_or_else(|| anyhow::anyhow!("invalid_argument: terminal session not found"))?;
    session.resize(cols, rows)
}

pub fn close_terminal(app: &AppHandle, shared: &Shared, id: &str) -> Result<()> {
    let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
    let Some(session) = terminals.get_mut(id) else { return Ok(()) };
    if session.gate_state() == "ready" {
        let mut session = terminals.remove(id).unwrap();
        session.shutdown_idle(app)?;
    } else {
        session.mark_detached();
    }
    Ok(())
}

pub fn ready_terminal(app: &AppHandle, shared: &Shared, session_id: &str) -> Result<()> {
    let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
    let session = terminals.get_mut(session_id).ok_or_else(|| anyhow::anyhow!("invalid_argument: terminal session not found"))?;
    session.ready(app)?;
    Ok(())
}

pub fn require_terminal_gate(app: &AppHandle, shared: &Shared, id: &str, allow_app: bool) -> Result<()> {
    let started = std::time::Instant::now();
    let mut requested = false;
    // PowerShell repaints its prompt while accepting the takeover line, so the marker can
    // look idle again. One takeover per call keeps a second helper from being spawned.
    let mut taking_over = false;
    loop {
        {
            let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(session) = terminals.values_mut().find(|session| session.app_id() == id) {
                if session.is_ready() {
                    return Ok(());
                }
                if allow_app && session.gate_state() == "app_running" {
                    return Ok(());
                }
                if session.can_take_over() {
                    if !taking_over {
                        session.start_gate()?;
                        taking_over = true;
                    }
                } else {
                    match session.gate_state() {
                        "booting" | "interactive" => {}
                        "error" => bail!("terminal foreground gate failed; close and reopen its console"),
                        "managed" | "app_running" | "cancelling" | "releasing" => {
                            bail!("terminal is busy with a foreground job")
                        }
                        _ => {}
                    }
                }
            } else if !requested {
                let _ = app.emit("terminal-request", TerminalRequest { app_id: id.to_string() });
                requested = true;
            }
        }
        if started.elapsed() > Duration::from_secs(30) {
            bail!("terminal foreground gate did not become ready");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn close_idle_terminal_for_mutation(app: &AppHandle, shared: &Shared, id: &str) -> Result<()> {
    let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
    let Some(session_id) = terminals.iter().find(|(_, session)| session.app_id() == id)
        .map(|(session_id, _)| session_id.clone()) else { return Ok(()) };
    let session = terminals.get(&session_id).unwrap();
    if session.gate_state() != "ready" {
        bail!("terminal session is {}; refusing to remove its working directory", session.gate_state());
    }
    let mut session = terminals.remove(&session_id).unwrap();
    session.shutdown_idle(app)
}

pub fn detach_terminal(app: &AppHandle, shared: &Shared, session_id: &str) -> Result<()> {
    let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
    let session = terminals.get_mut(session_id).ok_or_else(|| anyhow::anyhow!("invalid_argument: terminal session not found"))?;
    session.detach(app);
    Ok(())
}

fn start_managed_app(app: &AppHandle, shared: &Shared, id: &str, command: Command) -> Result<u32> {
    let began = std::time::Instant::now();
    let mut taking_over = false;
    let (session_id, token) = loop {
        if is_cancelled(id) {
            bail!("cancelled: operation cancelled");
        }
        let mut terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((session_id, session)) = terminals.iter_mut().find(|(_, session)| session.app_id() == id) {
            if session.is_ready() {
                let session_id = session_id.clone();
                let token = session.submit_operation(&command, "app", false, app, id)?;
                break (session_id, token);
            } else if session.can_take_over() {
                if !taking_over {
                    session.start_gate()?;
                    taking_over = true;
                }
            } else if matches!(session.gate_state(), "managed" | "app_running" | "cancelling") {
                bail!("terminal is busy with a foreground job");
            }
        } else {
            let _ = app.emit("terminal-request", TerminalRequest { app_id: id.to_string() });
        }
        if began.elapsed() > Duration::from_secs(30) {
            bail!("terminal is unavailable; open its console and try again");
        }
        drop(terminals);
        thread::sleep(Duration::from_millis(250));
    };
    let dir = crate::console::session_path(&session_id)?;
    let wait_started = std::time::Instant::now();
    loop {
        {
            let terminals = shared.terminals.lock().unwrap_or_else(|error| error.into_inner());
            let session = terminals.get(&session_id)
                .ok_or_else(|| anyhow::anyhow!("terminal session ended during app startup"))?;
            if matches!(session.gate_state(), "error" | "exited") {
                bail!("terminal helper became unavailable during app startup");
            }
        }
        if is_cancelled(id) {
            let _ = fs::write(dir.join(format!("{token}.cancel")), b"cancel");
        }
        if let Some(status) = crate::console::read_status(&session_id, &token)? {
            match status.state.as_str() {
                "Started" => {
                    let pid = status.pid.context("terminal helper omitted the app process id")?;
                    return Ok(pid);
                }
                "SpawnFailed" => {
                    bail!("cannot start app: {}", status.message.unwrap_or_default());
                }
                "Cancelled" => {
                    bail!("cancelled: operation cancelled");
                }
                "Exited" => {
                    bail!("app exited during startup with code {}", status.code.unwrap_or(-1));
                }
                _ => bail!("terminal helper returned an unknown app startup status"),
            }
        } else if wait_started.elapsed() > Duration::from_secs(20) {
            bail!("terminal helper did not publish app startup status");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn start_inner(app: &AppHandle, shared: &Arc<Shared>, id: &str) -> Result<()> {
    let record = find_record(shared, id)?;
    if !record.installed {
        bail!("invalid_argument: install the app first");
    }
    if record.phase == Phase::Running {
        return Ok(());
    }
    if record.manifest.launch.run.is_empty() {
        bail!("invalid_argument: this app has no start command");
    }
    let settings = shared.plugin_settings();
    let root = settings.root_path();
    let force_local_mise = settings.force_local_mise;
    let app_dir = manifest::app_dir(&root, id);
    let manifest = record.manifest.clone();
    let values = record.settings.clone();

    let program = manifest::expand(&manifest.launch.run[0], &root, &app_dir, &values)?;
    let args = manifest.launch.run[1..]
        .iter()
        .map(|arg| manifest::expand(arg, &root, &app_dir, &values))
        .collect::<Result<Vec<_>>>()?;
    let mut command = if manifest.setup.tools.is_empty() {
        tools::new_command(&program)
    } else {
        let mut command = mise_command(&root, force_local_mise);
        command
            .arg("--cd")
            .arg(&app_dir)
            .arg("exec")
            .arg("--")
            .arg(&program);
        command
    };
    command.args(&args);
    apply_environment(&mut command, &root, &app_dir, &manifest, &values)?;
    command.current_dir(&app_dir);

    let mut echo = program.clone();
    for arg in &args {
        if !echo.ends_with('\n') {
            echo.push(' ');
        }
        echo.push_str(&echo_arg(arg));
    }
    // The console opens like the Autark terminal: the app and its folder first.
    log(app, id, format!("{} v{}", manifest.name, manifest.version));
    log(app, id, app_dir.display().to_string());
    log(app, id, String::new());
    log(app, id, format!("$ {echo}"));

    if let Some(template) = manifest.launch.url.clone() {
        if let Ok(url) = manifest::expand(&template, &root, &app_dir, &values) {
            match reclaim_own_port(&url, &app_dir, id) {
                Ok(Some(port)) => log(app, id, format!("released port {port} from a stale app process")),
                Ok(None) => {}
                Err(error) => return Err(error),
            }
        }
    }

    set_phase(app, shared, id, Phase::Starting);
    let pid = start_managed_app(app, shared, id, command)?;
    shared
        .children
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(id.to_string(), AppChild::Managed(pid));

    let url = manifest
        .launch
        .url
        .as_ref()
        .map(|template| manifest::expand(template, &root, &app_dir, &values))
        .transpose()?;
    mutate(app, shared, id, |record| {
        record.phase = Phase::Running;
        record.url = url;
        record.last_error = None;
        record.step = None;
        record.started_at = Some(now());
    });
    log(app, id, "app started");
    spawn_watcher(app.clone(), Arc::clone(shared), id.to_string());
    Ok(())
}

fn spawn_watcher(app: AppHandle, shared: Arc<Shared>, id: String) {
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(500));
        let exited = {
            let mut children = shared
                .children
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match children.get_mut(&id) {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => {
                        children.remove(&id);
                        Some(status)
                    }
                    Ok(None) => None,
                    Err(_) => {
                        children.remove(&id);
                        Some(std::process::ExitStatus::default())
                    }
                },
                None => return,
            }
        };
        if let Some(status) = exited {
            mutate(&app, &shared, &id, |record| {
                if record.phase == Phase::Running || record.phase == Phase::Starting {
                    // A self-exit is not a broken install: Start stays available.
                    record.phase = if record.installed {
                        Phase::Installed
                    } else {
                        Phase::NotInstalled
                    };
                    record.url = None;
                    record.started_at = None;
                    record.last_error = None;
                }
            });
            log(&app, &id, format!("app exited ({status})"));
            return;
        }
    });
}

pub fn stop(app: &AppHandle, shared: &Arc<Shared>, id: &str) -> Result<()> {
    reserve(shared, id, "stop")?;
    let result = stop_inner(app, shared, id);
    release(shared, id);
    result
}

/// Runs the manifest shutdown command before the process tree is killed.
fn run_stop_command(app: &AppHandle, shared: &Shared, id: &str) {
    let record = match find_record(shared, id) {
        Ok(record) => record,
        Err(_) => return,
    };
    let stop = record.manifest.launch.stop.clone();
    if stop.is_empty() {
        return;
    }
    let settings = shared.plugin_settings();
    let root = settings.root_path();
    let force_local_mise = settings.force_local_mise;
    let app_dir = manifest::app_dir(&root, id);
    let values = record.settings.clone();
    let expanded = stop
        .iter()
        .map(|arg| manifest::expand(arg, &root, &app_dir, &values))
        .collect::<Result<Vec<_>>>();
    let expanded = match expanded {
        Ok(expanded) => expanded,
        Err(error) => {
            log(app, id, format!("shutdown command skipped: {error:#}"));
            return;
        }
    };
    let program = &expanded[0];
    let args = &expanded[1..];
    let mut command = if record.manifest.setup.tools.is_empty() {
        tools::new_command(program)
    } else {
        let mut command = mise_command(&root, force_local_mise);
        command
            .arg("--cd")
            .arg(&app_dir)
            .arg("exec")
            .arg("--")
            .arg(program);
        command
    };
    command.args(args);
    if let Err(error) = apply_environment(&mut command, &root, &app_dir, &record.manifest, &values)
    {
        log(app, id, format!("shutdown command skipped: {error:#}"));
        return;
    }
    command.current_dir(&app_dir);
    let mut label = program.clone();
    if !args.is_empty() {
        label.push(' ');
        label.push_str(&args.join(" "));
    }
    if let Err(error) = run_streaming(app, shared, id, label, command, "stop", false) {
        log(app, id, format!("shutdown command failed: {error:#}"));
    }
}

/// Stops every process running from this app's folder, including orphaned helpers
/// that no longer belong to the tracked child tree.
fn kill_app_processes(app: &AppHandle, id: &str, app_dir: &Path) {
    let root = format!("{}\\", app_dir.to_string_lossy().replace('\'', "''"));
    let current = std::process::id();
    let script = format!(
        "$dir='{root}'; Get-CimInstance Win32_Process | Where-Object {{ $_.ProcessId -ne {current} -and $_.ExecutablePath -and $_.ExecutablePath.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) }} | ForEach-Object {{ try {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction Stop; Write-Output $_.ProcessId }} catch {{ }} }}"
    );
    let Ok(output) = tools::new_command("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
    else {
        return;
    };
    let pids = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>();
    if !pids.is_empty() {
        log(app, id, format!("stopped leftover process {}", pids.join(", ")));
    }
}

/// Kills a listener left behind by a rebuilt or hard-killed Autark, when it belongs to this app.
fn kill_leftovers(app: &AppHandle, shared: &Shared, id: &str) {
    let (root, manifest, values, app_dir) = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        let record = match core.records.iter().find(|record| record.manifest.id == id) {
            Some(record) => record,
            None => return,
        };
        let root = core.settings.root_path();
        (
            root.clone(),
            record.manifest.clone(),
            record.settings.clone(),
            manifest::app_dir(&root, id),
        )
    };
    // Kill every process running from the app folder, not only the one on the
    // configured launch port: older instances can listen on other ports.
    kill_app_processes(app, id, &app_dir);
    let Some(template) = manifest.launch.url.clone() else {
        return;
    };
    let Ok(url) = manifest::expand(&template, &root, &app_dir, &values) else {
        return;
    };
    if let Ok(Some(port)) = reclaim_own_port(&url, &app_dir, id) {
        log(app, id, format!("released port {port} left by an earlier run"));
    }
}

fn stop_inner(app: &AppHandle, shared: &Shared, id: &str) -> Result<()> {
    set_phase(app, shared, id, Phase::Stopping);
    run_stop_command(app, shared, id);
    kill_child(shared, id);
    // A rebuild or a hard exit can leave the old process listening; the port is the proof.
    kill_leftovers(app, shared, id);
    mutate(app, shared, id, |record| {
        record.phase = if record.installed {
            Phase::Installed
        } else {
            Phase::NotInstalled
        };
        record.url = None;
        record.started_at = None;
        record.step = None;
    });
    log(app, id, "app stopped");
    Ok(())
}

pub fn remove(app: &AppHandle, shared: &Arc<Shared>, id: &str, confirm: &str) -> Result<()> {
    if confirm != "REMOVE" {
        bail!("confirm_required: type REMOVE to confirm removal");
    }
    reserve(shared, id, "remove")?;
    let result = require_terminal_gate(app, shared, id, false)
        .and_then(|_| close_idle_terminal_for_mutation(app, shared, id))
        .and_then(|_| remove_inner(app, shared, id));
    release(shared, id);
    result
}

/// Removes a binary the app installed into Autark's bin. bin drops its own
/// record; when bin cannot run, the file is deleted directly.
fn remove_app_binary(app: &AppHandle, settings: &Settings, root: &Path, id: &str, name: &str) {
    let path = tools::bin_dir(root).join(name);
    if !path.is_file() {
        return;
    }
    if let Some(bin) = tools::resolve_bin(settings, root) {
        let output = Command::new(bin)
            .arg("remove")
            .arg(&path)
            .env("BIN_INSTALL_DIR", tools::bin_dir(root))
            .env("BIN_CONFIG", tools::ensure_bin_config(root))
            .output();
        match output {
            Ok(output) if output.status.success() => {
                log(app, id, format!("removed {name} with bin"));
                return;
            }
            Ok(output) => log(
                app,
                id,
                format!("bin could not remove {name}: {}", String::from_utf8_lossy(&output.stderr).trim()),
            ),
            Err(error) => log(app, id, format!("bin could not remove {name}: {error}")),
        }
    }
    match fs::remove_file(&path) {
        Ok(()) => log(app, id, format!("removed {name} from Autark's bin")),
        Err(error) => log(app, id, format!("could not remove {name}: {error}")),
    }
}

fn remove_inner(app: &AppHandle, shared: &Shared, id: &str) -> Result<()> {
    set_phase(app, shared, id, Phase::Removing);
    kill_child(shared, id);
    let root = shared.root();
    let settings = shared.plugin_settings();
    if let Ok(record) = find_record(shared, id) {
        for name in app_bin_names(&record.manifest) {
            remove_app_binary(app, &settings, &root, id, &name);
        }
    }
    let app_dir = manifest::app_dir(&root, id);
    if app_dir.exists() {
        for entry in fs::read_dir(&app_dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "user-data" || name == "settings.json" {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
    }
    mutate(app, shared, id, |record| {
        record.installed = false;
        record.installed_version = None;
        record.phase = Phase::NotInstalled;
        record.url = None;
        record.last_error = None;
        record.step = None;
        record.started_at = None;
    });
    log(app, id, "app removed, settings and user data kept");
    Ok(())
}

pub fn save_app_settings(
    app: &AppHandle,
    shared: &Shared,
    id: &str,
    values: Map<String, Value>,
) -> Result<()> {
    reserve(shared, id, "save_settings")?;
    let result = save_app_settings_reserved(app, shared, id, values);
    release(shared, id);
    result
}

fn save_app_settings_reserved(
    app: &AppHandle,
    shared: &Shared,
    id: &str,
    values: Map<String, Value>,
) -> Result<()> {
    let record = find_record(shared, id)?;
    if record.phase.is_busy() || record.phase == Phase::Running {
        bail!("operation_in_progress: stop the app before changing its settings");
    }
    let clean = manifest::validate_settings(&record.manifest, &values, &manifest::app_dir(&shared.root(), id))?;
    for lock in settings_locks(&record.manifest) {
        if clean.get(&lock.key) != record.settings.get(&lock.key) {
            bail!(
                "invalid_argument: setting `{}` is owned by the system environment ({}), Autark cannot change it",
                lock.key,
                lock.var
            );
        }
    }
    let root = shared.root();
    let app_dir = manifest::app_dir(&root, id);
    manifest::save_settings(&app_dir, &clean)?;
    mutate(app, shared, id, |record| record.settings = clean);
    Ok(())
}

pub fn save_app_prefs(app: &AppHandle, shared: &Shared, id: &str, prefs: Prefs) -> Result<()> {
    find_record(shared, id)?;
    validate_source_ref(prefs.source_ref.as_deref())?;
    let app_dir = manifest::app_dir(&shared.root(), id);
    prefs::save(&app_dir, &prefs)?;
    mutate(app, shared, id, |record| {
        record.prefs = prefs;
    });
    Ok(())
}

fn validate_source_ref(value: Option<&str>) -> Result<()> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    if value.starts_with('-')
        || value.contains("..")
        || value.chars().any(char::is_whitespace)
        || value.chars().any(char::is_control)
    {
        bail!("invalid_argument: source_ref must not start with '-', contain whitespace/control characters, or contain '..'");
    }
    Ok(())
}

pub fn app_record(shared: &Shared, id: &str) -> Result<AppRecord> {
    find_record(shared, id)
}

pub fn open_tab(app: &AppHandle, shared: &Shared, id: &str) -> Result<()> {
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    if !core.records.iter().any(|record| record.manifest.id == id) {
        bail!("app_not_found: {id}");
    }
    if !core.settings.open_tabs.iter().any(|tab| tab == id) {
        core.settings.open_tabs.push(id.to_string());
    }
    core.settings.active_tab = Some(id.to_string());
    core.settings.save()?;
    drop(core);
    emit_state(app, shared);
    Ok(())
}

pub fn close_tab(app: &AppHandle, shared: &Shared, id: &str) -> Result<()> {
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    core.settings.open_tabs.retain(|tab| tab != id);
    if core.settings.active_tab.as_deref() == Some(id) {
        core.settings.active_tab = core.settings.open_tabs.last().cloned();
    }
    core.settings.save()?;
    drop(core);
    emit_state(app, shared);
    Ok(())
}

pub fn set_active_tab(app: &AppHandle, shared: &Shared, id: Option<String>) -> Result<()> {
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(id) = &id {
        if !core.settings.open_tabs.iter().any(|tab| tab == id) {
            core.settings.open_tabs.push(id.clone());
        }
    }
    core.settings.active_tab = id;
    core.settings.save()?;
    drop(core);
    emit_state(app, shared);
    Ok(())
}

pub fn refresh_marketplace(app: &AppHandle, shared: &Arc<Shared>) -> Result<()> {
    reserve(shared, "", "marketplace")?;
    let result = refresh_inner(app, shared);
    release(shared, "");
    emit_state(app, shared);
    result
}

/// Switches the shared clone to another catalogue channel and reloads the catalogue.
pub fn set_marketplace_channel(
    app: &AppHandle,
    shared: &Arc<Shared>,
    requested: &str,
    acknowledge: bool,
) -> Result<()> {
    let (current, developer) = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        (
            core.settings.marketplace_channel.clone(),
            core.settings.developer_mode,
        )
    };
    // Developer mode is the only place an arbitrary marketplace branch is allowed.
    let channel = marketplace::channel(requested, developer)?;
    if channel == current {
        return Ok(());
    }
    // A preview catalogue can carry recipes that are not published yet, so leaving
    // the default branch asks first unless developer mode was explicitly enabled.
    if !channel.is_empty() && current.is_empty() && !developer && !acknowledge {
        bail!("confirmation_required: enabling the preview catalogue needs confirmation");
    }
    reserve(shared, "", "marketplace")?;
    let result = switch_channel_inner(app, shared, &channel);
    release(shared, "");
    emit_state(app, shared);
    result
}

fn switch_channel_inner(app: &AppHandle, shared: &Shared, channel: &str) -> Result<()> {
    let root = shared.root();
    {
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        core.marketplace.refreshing = true;
        core.marketplace.error = None;
    }
    emit_state(app, shared);
    let result = marketplace::sync(&root, channel);
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    core.marketplace.refreshing = false;
    match result {
        Ok(message) => {
            log(app, "marketplace", message);
            core.settings.marketplace_channel = channel.to_string();
            core.marketplace.source = channel.to_string();
            core.settings.marketplace_last_refresh = Some(now());
            let warnings = load_catalogue(&mut core);
            for warning in warnings {
                log(app, "marketplace", format!("manifest warning: {warning}"));
            }
            core.marketplace.error = None;
            let _ = core.settings.save();
        }
        Err(error) => {
            let info = ErrorInfo::from_error(&error);
            log(
                app,
                "marketplace",
                format!("channel change failed: {}", info.message),
            );
            core.marketplace.error = Some(info);
        }
    }
    drop(core);
    emit_state(app, shared);
    Ok(())
}

/// Restoring is only meaningful for an installed app.
pub fn restore_guard(shared: &Shared, id: &str) -> Result<()> {
    let installed = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        core.records
            .iter()
            .find(|record| record.manifest.id == id)
            .map(|record| record.installed)
            .unwrap_or(false)
    };
    if !installed {
        bail!("invalid_argument: the app is not installed");
    }
    Ok(())
}

fn refresh_inner(app: &AppHandle, shared: &Shared) -> Result<()> {
    let root = shared.root();
    let channel = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        core.settings.marketplace_channel.clone()
    };
    {
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        core.marketplace.refreshing = true;
        core.marketplace.error = None;
    }
    emit_state(app, shared);
    let result = marketplace::sync(&root, &channel);
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    core.marketplace.refreshing = false;
    match result {
        Ok(message) => {
            log(app, "marketplace", message);
            let warnings = load_catalogue(&mut core);
            for warning in warnings {
                log(app, "marketplace", format!("manifest warning: {warning}"));
            }
            core.marketplace.source = channel;
            core.marketplace.last_refresh = Some(now());
            core.settings.marketplace_last_refresh = Some(now());
            core.marketplace.error = None;
            let _ = core.settings.save();
        }
        Err(error) => {
            let info = ErrorInfo::from_error(&error);
            log(app, "marketplace", format!("refresh failed: {}", info.message));
            core.marketplace.error = Some(info);
        }
    }
    drop(core);
    emit_state(app, shared);
    Ok(())
}

pub fn check_updates(app: &AppHandle, shared: &Shared) -> Result<()> {
    let root = shared.root();
    if marketplace::dir(&root).join("marketplace.json").exists() {
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        load_catalogue(&mut core);
    }
    emit_state(app, shared);
    Ok(())
}

pub fn daily_update_check(app: &AppHandle, shared: &Shared) -> Result<()> {
    let (root, last_refresh) = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        (core.settings.root_path(), core.settings.marketplace_last_refresh)
    };
    if last_refresh.is_none_or(|timestamp| now().saturating_sub(timestamp) >= 24 * 60 * 60) {
        if marketplace::dir(&root).join("marketplace.json").exists() {
            refresh_inner(app, shared)?;
        }
    } else {
        check_updates(app, shared)?;
    }
    let names = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        let mut names: Vec<_> = core.records.iter().filter(|record| {
            record.installed && (
                matches!((&record.installed_version, &record.version_latest), (Some(installed), Some(latest)) if newer(latest, installed))
                || matches!((&record.app_version, &record.latest_upstream), (Some(installed), Some(latest)) if upstream_newer(latest, installed))
            )
        }).map(|record| record.manifest.name.clone()).collect();
        names.sort();
        names.dedup();
        names
    };
    if !names.is_empty() {
        let window = now() / (24 * 60 * 60);
        let already_notified = {
            let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
            core.settings.marketplace_notified_window == Some(window)
        };
        if already_notified {
            return Ok(());
        }
        use tauri_plugin_notification::NotificationExt;
        app.notification().builder()
            .title("Autark updates available")
            .body(format!("Updates available for: {}", names.join(", ")))
            .show()?;
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        core.settings.marketplace_notified_window = Some(window);
        let _ = core.settings.save();
    }
    emit_state(app, shared);
    Ok(())
}

pub fn add_local_app(app: &AppHandle, shared: &Arc<Shared>, path: &str) -> Result<()> {
    let (root, enabled) = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        (core.settings.root_path(), core.settings.experimental_local_apps)
    };
    if !enabled {
        bail!("local apps are experimental and turned off in settings");
    }
    let key = local::add(&root, Path::new(path))?;
    let warnings = {
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        load_catalogue(&mut core)
    };
    for warning in warnings {
        log(app, "marketplace", format!("manifest warning: {warning}"));
    }
    log(app, &key, "local app added");
    emit_state(app, shared);
    Ok(())
}

pub fn replace_local_app(app: &AppHandle, shared: &Arc<Shared>, id: &str, path: &str) -> Result<()> {
    let record = find_record(shared, id).ok();
    if !record.is_some_and(|record| record.local) {
        bail!("the app is not a local app");
    }
    local::replace(&shared.root(), id, Path::new(path))?;
    let warnings = {
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        load_catalogue(&mut core)
    };
    for warning in warnings {
        log(app, "marketplace", format!("manifest warning: {warning}"));
    }
    log(app, id, "local app replaced");
    emit_state(app, shared);
    Ok(())
}

/// Loads one app's recipe from its own source: a branch, a pull request, or the
/// default branch. The shared clone stays on the default branch, so no other app moves.
pub fn refresh_app_source(
    app: &AppHandle,
    shared: &Arc<Shared>,
    id: &str,
    requested: Option<&str>,
) -> Result<()> {
    let (root, app_dir, installed_source) = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        let record = match core.records.iter().find(|record| record.manifest.id == id) {
            Some(record) => record,
            None => bail!("unknown app: {id}"),
        };
        if !record.installed {
            bail!("the app is not installed");
        }
        let root = core.settings.root_path();
        (root.clone(), manifest::app_dir(&root, id), record.preview.clone())
    };
    let request = match requested {
        Some(value) => value.trim().to_string(),
        None => installed_source.unwrap_or_default(),
    };
    reserve(shared, id, "refresh")?;
    let result = refresh_app_source_inner(app, shared, id, &root, &app_dir, &request);
    release(shared, id);
    result
}

fn refresh_app_source_inner(
    app: &AppHandle,
    shared: &Shared,
    id: &str,
    root: &Path,
    app_dir: &Path,
    request: &str,
) -> Result<()> {
    let label = if request.is_empty() {
        // The clone may be stale, and this branch reports success: fetch the active
        // channel first so a remote recipe change is visible without a full reload.
        let channel = shared
            .core
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .settings
            .marketplace_channel
            .clone();
        marketplace::sync(root, &channel)?;
        let source_dir = marketplace::dir(root).join("apps").join(id);
        // Validate before the installed recipe is touched, so a broken recipe in the
        // catalogue cannot replace a working one.
        let manifest = Manifest::load(&source_dir)
            .context("the default branch has no valid recipe for this app")?;
        fs::copy(source_dir.join("app.json"), app_dir.join("app.json"))?;
        if let Some(icon) = manifest.icon_path(&source_dir) {
            let icon = PathBuf::from(icon);
            if let Some(name) = icon.file_name() {
                fs::copy(&icon, app_dir.join(name))?;
            }
        }
        String::new()
    } else {
        marketplace::export_app_source(root, id, request, app_dir)?
    };
    let installed = manifest::read_installed(app_dir)
        .context("cannot read the installed record of this app")?;
    manifest::write_installed(app_dir, &installed.version, installed.app_version.as_deref(), &label, installed.source_ref.as_deref())?;
    let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
    load_catalogue(&mut core);
    drop(core);
    emit_state(app, shared);
    if label.is_empty() {
        log(app, id, "recipe refreshed from the active catalogue".to_string());
    } else {
        log(app, id, format!("recipe refreshed from preview {label}"));
    }
    Ok(())
}

pub fn update_all(app: &AppHandle, shared: &Arc<Shared>) -> Result<()> {
    reserve(shared, "", "update_all")?;
    let ids: Vec<String> = {
        let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        core.records
            .iter()
            // Global update is version-gated: it never overwrites a preview build
            // with an equal or older recipe. A single app is force reloaded instead.
            .filter(|record| record.installed && record.update_available())
            .map(|record| record.manifest.id.clone())
            .collect()
    };
    if ids.is_empty() {
        log(app, "marketplace", "every installed app is up to date");
    }
    for id in ids {
        let active = {
            let core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
            core.records
                .iter()
                .find(|record| record.manifest.id == id)
                .map(|record| record.phase.is_busy() || record.phase == Phase::Running)
                .unwrap_or(false)
        };
        if active {
            // setup refuses a running app, and the stop path also updates the phase.
            if let Err(error) = stop(app, shared, &id) {
                log(app, &id, format!("update skipped: {error:#}"));
                continue;
            }
        }
        log(app, &id, "starting update");
        if let Err(error) = install(app, shared, &id, SetupKind::Update) {
            log(app, &id, format!("update failed: {error:#}"));
        }
    }
    release(shared, "");
    emit_state(app, shared);
    Ok(())
}

pub fn reload_settings(shared: &Shared, settings: Settings) -> Result<()> {
    {
        let mut core = shared.core.lock().unwrap_or_else(|error| error.into_inner());
        core.settings = settings;
        load_catalogue(&mut core);
    }
    Ok(())
}

/// Copies a directory tree, which fs::copy does not do.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("cannot create {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("cannot read {}", from.display()))? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)
                .with_context(|| format!("cannot copy {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// A pg0 installation holds one folder per PostgreSQL version.
fn pg0_has_installation(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.path().is_dir())
        })
        .unwrap_or(false)
}

const PG0_MIGRATION_MARKER: &str = ".autark-migration";

fn migration_marker_matches(target: &Path, id: &str) -> bool {
    fs::read_to_string(target.join(PG0_MIGRATION_MARKER))
        .is_ok_and(|marker| marker == id)
}

/// Keeps a path relocatable: root and app prefixes become placeholders.
fn portable_path(path: &Path, root: &Path, app_dir: &Path) -> String {
    let text = path.to_string_lossy().to_string();
    let app = app_dir.to_string_lossy().to_string();
    let base = root.to_string_lossy().to_string();
    let rest = |prefix: &str| text.strip_prefix(prefix).map(|rest| rest.replace('\\', "/"));
    if let Some(rest) = rest(&app) {
        return format!("{{app}}{rest}");
    }
    if let Some(rest) = rest(&base) {
        return format!("{{root}}{rest}");
    }
    text
}

/// Copies the pg0 PostgreSQL binaries between the app folder and Autark's shared
/// folder. The instances (the databases) are never touched, and the source stays.
pub fn migrate_pg0(app: &AppHandle, shared: &Arc<Shared>, id: &str, to_shared: bool) -> Result<()> {
    // One copy at a time, so two apps cannot publish into the shared folder together.
    static PG0_MIGRATE: Mutex<()> = Mutex::new(());
    let _guard = PG0_MIGRATE.lock().unwrap_or_else(|error| error.into_inner());
    reserve(shared, id, "migrate")?;
    let result = migrate_pg0_inner(app, shared, id, to_shared);
    release(shared, id);
    result
}

fn migrate_pg0_inner(app: &AppHandle, shared: &Arc<Shared>, id: &str, to_shared: bool) -> Result<()> {
    let record = find_record(shared, id)?;
    if !record.installed {
        bail!("invalid_argument: install the app first");
    }
    if matches!(record.phase, Phase::Running | Phase::Starting) {
        stop_inner(app, shared, id)?;
    }
    let settings = shared.plugin_settings();
    let root = settings.root_path();
    let app_dir = manifest::app_dir(&root, id);
    let local = app_dir.join("pg0").join("installation");
    let shared_dir = tools::pg0_installation(&root);
    let (source, target) = if to_shared {
        (local, shared_dir)
    } else {
        (shared_dir, local)
    };
    if !pg0_has_installation(&source) {
        bail!("invalid_argument: there is no pg0 installation at {}", source.display());
    }
    let marker = target.join(PG0_MIGRATION_MARKER);
    let resuming = migration_marker_matches(&target, id) && pg0_has_installation(&target);
    if pg0_has_installation(&target) && !resuming {
        bail!("invalid_argument: {} already holds a pg0 installation", target.display());
    }
    let backup = root.join("backups").join("pg0").join(format!("{id}-{}", now()));
    if !resuming {
        log(app, id, format!("copying pg0 binaries to {}", target.display()));
        copy_dir(&source, &backup)?;
        let parent = target.parent().context("pg0 target has no parent")?;
        fs::create_dir_all(parent)?;
        let staging = parent.join(format!(".pg0-migration-{id}-{}", now()));
        if let Err(error) = copy_dir(&source, &staging) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
        if let Err(error) = fs::write(staging.join(PG0_MIGRATION_MARKER), id) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error).with_context(|| "cannot write pg0 migration marker");
        }
        if let Err(error) = fs::rename(&staging, &target) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error).with_context(|| format!("cannot publish {}", target.display()));
        }
    }
    let mut values = manifest::load_settings(&app_dir, &record.manifest);
    values.insert(
        "pg0_installation_dir".to_string(),
        Value::String(portable_path(&target, &root, &app_dir)),
    );
    manifest::save_settings(&app_dir, &values)?;
    let _ = fs::remove_file(&marker);
    mutate(app, shared, id, |record| record.settings = values.clone());
    log(
        app,
        id,
        format!(
            "pg0 binaries moved; backup at {}; the old copy stays in place",
            backup.display()
        ),
    );
    emit_state(app, shared);
    Ok(())
}

#[cfg(test)]
mod pg0_migration_tests {
    use super::*;

    #[test]
    fn migration_marker_identifies_retry_and_is_not_an_installation() {
        let dir = std::env::temp_dir().join(format!("autark-pg0-migration-{}", now()));
        let target = dir.join("installation");
        fs::create_dir_all(target.join("16")).unwrap();
        fs::write(target.join(PG0_MIGRATION_MARKER), "app-id").unwrap();
        assert!(pg0_has_installation(&target));
        assert!(migration_marker_matches(&target, "app-id"));
        assert!(!migration_marker_matches(&target, "other-app"));
        fs::remove_dir_all(dir).unwrap();
    }
}
#[cfg(test)]
mod console_attach_tests {
    use super::console_attach;

    #[test]
    fn a_ready_console_is_adopted_across_a_webview_reload() {
        for state in ["ready", "app_running", "managed", "cancelling", "releasing"] {
            assert!(console_attach(state), "{state} should be adopted");
        }
    }

    #[test]
    fn a_helper_or_foreground_job_starts_over() {
        for state in ["interactive", "booting", "error"] {
            assert!(!console_attach(state), "{state} should start over");
        }
    }
}
#[cfg(test)]
mod settings_backup_tests {
    use super::*;

    fn setting(key: &str, default: Value) -> manifest::AppSetting {
        serde_json::from_value(serde_json::json!({
            "key": key,
            "label": key,
            "kind": "number",
            "default": default,
        }))
        .unwrap()
    }

    #[test]
    fn backup_settings_copies_the_existing_file() {
        let dir = std::env::temp_dir().join(format!("autark-settings-backup-{}", now()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), r#"{"port":8890}"#).unwrap();
        let name = backup_settings(&dir).unwrap().unwrap();
        let second_name = backup_settings(&dir).unwrap().unwrap();
        assert!(name.starts_with("settings.json.bak-"));
        assert_ne!(name, second_name);
        assert_eq!(
            fs::read_to_string(dir.join(&name)).unwrap(),
            r#"{"port":8890}"#
        );
        assert_eq!(
            fs::read_to_string(dir.join("settings.json")).unwrap(),
            r#"{"port":8890}"#
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn schema_update_recipe_keeps_runtime_recipe_and_migrates_values() {
        let mut installed = Manifest::default();
        installed.version = "1.0".into();
        installed.launch.run = vec!["old-launch".into()];
        installed.setup.steps.push(manifest::Step {
            name: "old-setup".into(),
            run: vec!["old".into()],
            optional: false,
            when_setting: None,
        });
        installed.settings = vec![setting("removed", serde_json::json!(4))];
        installed.env.insert("REMOVED".into(), "{settings.removed}".into());
        let mut catalogue = installed.clone();
        catalogue.version = "2.0".into();
        catalogue.launch.run = vec!["new-launch".into()];
        catalogue.setup.steps.clear();
        catalogue.settings.clear();
        catalogue.env.insert("REMOVED".into(), "default".into());
        let updated = with_settings_schema(installed.clone(), &catalogue);
        assert_eq!(updated.version, "1.0");
        assert_eq!(updated.launch.run, ["old-launch"]);
        assert_eq!(updated.setup.steps[0].name, "old-setup");
        let mut values = serde_json::Map::new();
        values.insert("removed".into(), serde_json::json!(8));
        let mut migrated_values = values.clone();
        let (migrated, dropped) = migrate_removed_settings(&installed, &updated, &values, &mut migrated_values);
        assert_eq!(migrated, ["REMOVED=8"]);
        assert!(dropped.is_empty());
        assert_eq!(migrated_values[manifest::ADVANCED_ENV], "REMOVED=8");
    }

    #[test]
    fn schema_update_fixture_backs_up_settings_and_only_replaces_schema_fields() {
        let root = std::env::temp_dir().join(format!("autark-schema-apply-{}", now()));
        let dir = manifest::app_dir(&root, "demo");
        fs::create_dir_all(&dir).unwrap();
        let mut installed = Manifest::default();
        installed.id = "demo".into();
        installed.name = "Demo".into();
        installed.description = "Fixture".into();
        installed.version = "1.0".into();
        installed.launch.run = vec!["installed-launch".into()];
        installed.setup.steps.push(manifest::Step {
            name: "installed-setup".into(), run: vec!["old".into()], optional: false, when_setting: None,
        });
        installed.actions = vec![serde_json::from_value(serde_json::json!({
            "id":"action", "label":"Action", "run":["old-action"]
        })).unwrap()];
        installed.settings = vec![setting("removed", serde_json::json!(4))];
        installed.env.insert("REMOVED".into(), "{settings.removed}".into());
        manifest::snapshot_manifest(&dir, &installed).unwrap();
        manifest::write_installed(&dir, "1.0", Some("5.0"), "", None).unwrap();
        fs::write(dir.join("settings.json"), r#"{"removed":8}"#).unwrap();
        let old_installed = fs::read(dir.join("installed.json")).unwrap();
        let mut catalogue = installed.clone();
        catalogue.version = "2.0".into();
        catalogue.settings.clear();
        catalogue.env.insert("REMOVED".into(), "default".into());
        let updated = with_settings_schema(installed.clone(), &catalogue);
        let stored = read_settings_strict(&dir).unwrap();
        let mut values = stored.clone();
        let (migrated, dropped) = migrate_removed_settings(&installed, &updated, &stored, &mut values);
        values.retain(|key, _| updated.settings.iter().any(|setting| &setting.key == key));
        let values = manifest::validate_settings(&updated, &values, &dir).unwrap();
        let backup = backup_settings(&dir).unwrap().unwrap();
        write_settings_schema_files(&dir, &updated, &values).unwrap();
        let saved = Manifest::load(&dir).unwrap();
        assert_eq!(saved.version, "1.0");
        assert_eq!(saved.launch.run, ["installed-launch"]);
        assert_eq!(saved.setup.steps[0].name, "installed-setup");
        assert_eq!(saved.actions[0].id, "action");
        assert_eq!(values[manifest::ADVANCED_ENV], "REMOVED=8");
        assert_eq!(migrated, ["REMOVED=8"]);
        assert!(dropped.is_empty());
        assert_eq!(fs::read(dir.join("installed.json")).unwrap(), old_installed);
        assert_eq!(read_settings_strict(&dir).unwrap()[manifest::ADVANCED_ENV], "REMOVED=8");
        assert_eq!(fs::read(dir.join(backup)).unwrap(), br#"{"removed":8}"#);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn app_update_target_uses_catalogue_runtime_and_keeps_installed_schema() {
        let mut installed = Manifest::default();
        installed.version = "1.0".into();
        installed.launch.run = vec!["old".into()];
        installed.settings = vec![setting("kept", serde_json::json!(2))];
        let mut catalogue = installed.clone();
        catalogue.version = "2.0".into();
        catalogue.launch.run = vec!["new".into()];
        catalogue.settings.clear();
        let (target, preview) = app_update_manifest(installed.clone(), Some(catalogue), None);
        assert_eq!(target.version, "2.0");
        assert_eq!(target.launch.run, ["new"]);
        assert_eq!(target.settings[0].key, "kept");
        assert!(preview.is_none());
    }

    #[test]
    fn strict_settings_reader_rejects_corruption_and_allows_missing_file() {
        let dir = std::env::temp_dir().join(format!("autark-strict-settings-{}", now()));
        fs::create_dir_all(&dir).unwrap();
        assert!(read_settings_strict(&dir).unwrap().is_empty());
        fs::write(dir.join("settings.json"), "{").unwrap();
        assert!(read_settings_strict(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn advanced_environment_wins_over_a_mapped_value() {
        let root = std::env::temp_dir().join(format!("autark-advanced-env-{}", now()));
        let app_dir = root.join("apps").join("demo");
        fs::create_dir_all(&app_dir).unwrap();
        let mut manifest = Manifest::default();
        manifest.env.insert(
            "HINDSIGHT_API_LLM_TIMEOUT".to_string(),
            "600".to_string(),
        );
        let mut values = Map::new();
        values.insert(
            manifest::ADVANCED_ENV.to_string(),
            Value::from("HINDSIGHT_API_LLM_TIMEOUT=900"),
        );
        let mut command = std::process::Command::new("demo.exe");
        apply_environment(&mut command, &root, &app_dir, &manifest, &values).unwrap();
        let value = command
            .get_envs()
            .find(|(name, _)| *name == "HINDSIGHT_API_LLM_TIMEOUT")
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned());
        assert_eq!(value.as_deref(), Some("900"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_advanced_environment_line_fails_the_command() {
        let root = std::env::temp_dir().join(format!("autark-advanced-bad-{}", now()));
        let app_dir = root.join("apps").join("demo");
        fs::create_dir_all(&app_dir).unwrap();
        let mut values = Map::new();
        values.insert(manifest::ADVANCED_ENV.to_string(), Value::from("BROKEN"));
        let mut command = std::process::Command::new("demo.exe");
        assert!(apply_environment(&mut command, &root, &app_dir, &Manifest::default(), &values).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removed_setting_moves_into_the_advanced_textbox() {
        let mut old = Manifest::default();
        old.settings.push(setting("retain_wall_timeout", Value::from(7200)));
        old.env.insert(
            "HINDSIGHT_API_RETAIN_WALL_TIMEOUT".to_string(),
            "{settings.retain_wall_timeout}".to_string(),
        );
        let mut new = Manifest::default();
        new.settings.push(setting("unrelated", Value::from(1)));
        new.env.insert(
            "HINDSIGHT_API_RETAIN_WALL_TIMEOUT".to_string(),
            "7200".to_string(),
        );
        manifest::ensure_advanced_env(&mut new);
        let stored = [(
            "retain_wall_timeout".to_string(),
            Value::from(9000),
        )]
        .into_iter()
        .collect();
        let mut values = new.defaults();
        let (migrated, dropped) = migrate_removed_settings(&old, &new, &stored, &mut values);
        assert_eq!(migrated, vec!["HINDSIGHT_API_RETAIN_WALL_TIMEOUT=9000"]);
        assert!(dropped.is_empty());
        assert_eq!(
            values.get(manifest::ADVANCED_ENV).and_then(Value::as_str),
            Some("HINDSIGHT_API_RETAIN_WALL_TIMEOUT=9000")
        );
    }

    #[test]
    fn unchanged_value_keeps_the_recipe_literal() {
        let mut old = Manifest::default();
        old.settings.push(setting("retain_wall_timeout", Value::from(7200)));
        old.env.insert(
            "HINDSIGHT_API_RETAIN_WALL_TIMEOUT".to_string(),
            "{settings.retain_wall_timeout}".to_string(),
        );
        let mut new = Manifest::default();
        new.env.insert(
            "HINDSIGHT_API_RETAIN_WALL_TIMEOUT".to_string(),
            "7200".to_string(),
        );
        manifest::ensure_advanced_env(&mut new);
        let stored = [("retain_wall_timeout".to_string(), Value::from(7200))]
            .into_iter()
            .collect();
        let mut values = new.defaults();
        let (migrated, dropped) = migrate_removed_settings(&old, &new, &stored, &mut values);
        assert!(migrated.is_empty());
        assert!(dropped.is_empty());
        assert_eq!(
            values.get(manifest::ADVANCED_ENV).and_then(Value::as_str),
            Some("")
        );
    }

    #[test]
    fn removed_setting_without_environment_mapping_is_reported() {
        let mut old = Manifest::default();
        old.settings.push(setting("maintenance_schema", Value::from(1)));
        let new = Manifest::default();
        let stored = [("maintenance_schema".to_string(), Value::from(2))]
            .into_iter()
            .collect();
        let mut values = Map::new();
        let (migrated, dropped) = migrate_removed_settings(&old, &new, &stored, &mut values);
        assert!(migrated.is_empty());
        assert_eq!(dropped, vec!["maintenance_schema"]);
    }

    #[test]
    fn migration_keeps_a_line_the_user_already_wrote() {
        let mut old = Manifest::default();
        old.settings.push(setting("retain_wall_timeout", Value::from(7200)));
        old.env.insert(
            "HINDSIGHT_API_RETAIN_WALL_TIMEOUT".to_string(),
            "{settings.retain_wall_timeout}".to_string(),
        );
        let mut new = Manifest::default();
        manifest::ensure_advanced_env(&mut new);
        let stored = [("retain_wall_timeout".to_string(), Value::from(9000))]
            .into_iter()
            .collect();
        let mut values = new.defaults();
        values.insert(
            manifest::ADVANCED_ENV.to_string(),
            Value::from("HINDSIGHT_API_RETAIN_WALL_TIMEOUT=12000"),
        );
        let (migrated, dropped) = migrate_removed_settings(&old, &new, &stored, &mut values);
        assert_eq!(migrated.len(), 1);
        assert!(dropped.is_empty());
        assert_eq!(
            values.get(manifest::ADVANCED_ENV).and_then(Value::as_str),
            Some("HINDSIGHT_API_RETAIN_WALL_TIMEOUT=12000")
        );
    }
}

pub fn stop_all(shared: &Shared) {
    // The forced terminal exists to outlive Autark: its processes stay up on quit.
    if shared.plugin_settings().force_terminal_operations {
        return;
    }
    let ids: Vec<String> = shared
        .children
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .keys()
        .cloned()
        .collect();
    for id in ids {
        kill_child(shared, &id);
    }
}
