use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MANIFEST: &str = "autark-backup.json";
pub const SCHEMA: u32 = 1;
const CONFIRM: &str = "RESTORE";

/// Everything at the root except other apps and the backup folder itself. The
/// running exe and the root pointer are skipped so a restore cannot replace the
/// binary that is executing it.
const ROOT_EXCLUDES: &[&str] = &["apps", "backups", "launcher-root.json"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupManifest {
    pub schema: u32,
    pub created_at: String,
    pub autark_version: String,
    pub source_root: String,
    pub apps: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupInfo {
    pub path: String,
    pub created_at: String,
    pub autark_version: String,
    pub source_root: String,
    pub apps: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Days since 1970-01-01 to a civil date, after Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn utc_parts(seconds: u64) -> (String, String) {
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let (hour, minute, second) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    (
        format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}"),
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"),
    )
}

fn validate_app_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        bail!("invalid_argument: `{id}` is not a valid app id");
    }
    Ok(())
}

fn is_exe(path: &Path) -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.canonicalize().ok())
        .zip(path.canonicalize().ok())
        .is_some_and(|(exe, path)| exe == path)
}

fn skip_root_entry(name: &str, path: &Path) -> bool {
    ROOT_EXCLUDES
        .iter()
        .any(|excluded| name.eq_ignore_ascii_case(excluded))
        || is_exe(path)
}

fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let mut target = parent.join(name);
    let mut suffix = 1;
    while target.exists() {
        suffix += 1;
        target = parent.join(format!("{name}-{suffix}"));
    }
    target
}

fn copy_entry(from: &Path, to: &Path) -> Result<()> {
    if from.is_dir() {
        crate::apps::copy_dir(from, to)
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(from, to).with_context(|| format!("cannot copy {}", from.display()))?;
        Ok(())
    }
}

fn remove(path: &Path) {
    if path.is_dir() {
        let _ = fs::remove_dir_all(path);
    } else {
        let _ = fs::remove_file(path);
    }
}

/// A folder is a backup only when it carries our manifest and the launcher settings
/// a restore needs. App ids are validated before they are ever joined to a path.
pub fn inspect(source: &Path) -> Result<BackupInfo> {
    if !source.is_dir() {
        bail!("invalid_argument: the selected folder is not an Autark backup");
    }
    let text = fs::read_to_string(source.join(MANIFEST))
        .context("invalid_argument: the selected folder is not an Autark backup")?;
    let manifest: BackupManifest =
        serde_json::from_str(&text).context("invalid_argument: the backup manifest is invalid")?;
    if manifest.schema != SCHEMA {
        bail!(
            "invalid_argument: unsupported backup schema {} (expected {SCHEMA})",
            manifest.schema
        );
    }
    if !source.join("launcher-settings.json").is_file() {
        bail!("invalid_argument: the backup has no launcher-settings.json");
    }
    for id in &manifest.apps {
        validate_app_id(id)?;
        if !source.join("apps").join(id).is_dir() {
            bail!("invalid_argument: the backup is missing app `{id}`");
        }
    }
    Ok(BackupInfo {
        path: source.to_string_lossy().to_string(),
        created_at: manifest.created_at,
        autark_version: manifest.autark_version,
        source_root: manifest.source_root,
        apps: manifest.apps,
    })
}

/// Creates one backup folder under `parent`. Everything at the root is copied
/// except `backups/` and `apps/`; only the ticked app folders are added under
/// `apps/`. The finished folder is renamed into place so an interrupted copy
/// never looks like a valid backup.
pub fn create(
    root: &Path,
    parent: &Path,
    app_ids: &[String],
    autark_version: &str,
) -> Result<PathBuf> {
    let root = root
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", root.display()))?;
    if !parent.is_dir() {
        bail!("invalid_argument: choose an existing folder for the backup");
    }
    let parent_path = std::path::absolute(parent)
        .with_context(|| format!("cannot resolve {}", parent.display()))?;
    let parent = parent
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", parent.display()))?;
    if parent.starts_with(&root) {
        bail!("invalid_argument: choose a folder outside the Autark root");
    }
    if !root.join("launcher-settings.json").is_file() {
        bail!("invalid_argument: the Autark root has no launcher-settings.json");
    }

    let mut apps = Vec::new();
    for id in app_ids {
        validate_app_id(id)?;
        if !apps.contains(id) {
            apps.push(id.clone());
        }
    }
    apps.sort();
    for id in &apps {
        if !root.join("apps").join(id).is_dir() {
            bail!("invalid_argument: app `{id}` is not installed");
        }
    }

    let (stamp, created_at) = utc_parts(now());
    let target = unique_dir(&parent_path, &format!("Autark-backup-{stamp}"));
    let staging = parent_path.join(format!(".autark-backup-{stamp}-{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;

    let result = (|| -> Result<()> {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if skip_root_entry(&name, &entry.path()) {
                continue;
            }
            copy_entry(&entry.path(), &staging.join(&name))?;
        }
        if !apps.is_empty() {
            fs::create_dir_all(staging.join("apps"))?;
            for id in &apps {
                copy_entry(&root.join("apps").join(id), &staging.join("apps").join(id))?;
            }
        }
        let manifest = BackupManifest {
            schema: SCHEMA,
            created_at,
            autark_version: autark_version.to_string(),
            source_root: root.to_string_lossy().to_string(),
            apps: apps.clone(),
        };
        fs::write(
            staging.join(MANIFEST),
            serde_json::to_string_pretty(&manifest)?,
        )?;
        Ok(())
    })();

    if let Err(error) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    fs::rename(&staging, &target)
        .with_context(|| format!("cannot finish backup at {}", target.display()))?;
    Ok(target)
}

/// Restores a backup over the current root. Root entries and every selected app
/// folder are moved under `<root>/backups/autark/pre-restore-<stamp>/` first, so a
/// failed copy can be rolled back and the previous state stays recoverable.
pub fn restore(root: &Path, source: &Path, confirm: &str) -> Result<PathBuf> {
    if confirm != CONFIRM {
        bail!("confirm_required: type RESTORE to confirm");
    }
    let info = inspect(source)?;
    let root = root
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", root.display()))?;
    let source = source
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", source.display()))?;
    if source.starts_with(&root) || root.starts_with(&source) {
        bail!("invalid_argument: the backup and the Autark root must be separate folders");
    }

    let (stamp, _) = utc_parts(now());
    let pre = unique_dir(
        &root.join("backups").join("autark"),
        &format!("pre-restore-{stamp}"),
    );
    fs::create_dir_all(&pre)?;

    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut copied: Vec<PathBuf> = Vec::new();

    let result = (|| -> Result<()> {
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "backups"
                || name == "apps"
                || name == "launcher-root.json"
                || is_exe(&entry.path())
            {
                continue;
            }
            let saved = pre.join(&name);
            fs::rename(entry.path(), &saved)
                .with_context(|| format!("cannot move {name} out of the root"))?;
            moved.push((entry.path(), saved));
        }

        for entry in fs::read_dir(&source)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "apps" || name == "backups" || name == MANIFEST {
                continue;
            }
            let target = root.join(&name);
            // Record the target before the copy: a copy that fails halfway still
            // leaves a partial path that the rollback has to remove.
            copied.push(target.clone());
            copy_entry(&entry.path(), &target)?;
        }

        if !info.apps.is_empty() {
            let apps_dir = root.join("apps");
            fs::create_dir_all(&apps_dir)?;
            for id in &info.apps {
                let from = source.join("apps").join(id);
                let target = apps_dir.join(id);
                if target.exists() {
                    let saved = pre.join("apps").join(id);
                    fs::create_dir_all(
                        saved
                            .parent()
                            .context("pre-restore app folder has no parent")?,
                    )?;
                    fs::rename(&target, &saved)
                        .with_context(|| format!("cannot move app `{id}` out of the root"))?;
                    moved.push((target.clone(), saved));
                }
                copied.push(target.clone());
                copy_entry(&from, &target)?;
            }
        }
        Ok(())
    })();

    if let Err(error) = result {
        for path in copied.iter().rev() {
            remove(path);
        }
        for (original, saved) in moved.iter().rev() {
            remove(original);
            if let Some(parent) = original.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::rename(saved, original);
        }
        return Err(error);
    }
    Ok(pre)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("autark-{name}-{}-{}", std::process::id(), now()))
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn utc_stamp_matches_known_epochs() {
        assert_eq!(
            utc_parts(0),
            ("19700101-000000".into(), "1970-01-01T00:00:00Z".into())
        );
        assert_eq!(
            utc_parts(1_700_000_000),
            ("20231114-221320".into(), "2023-11-14T22:13:20Z".into())
        );
    }

    #[test]
    fn create_and_inspect_keep_only_ticked_apps() {
        let base = test_dir("backup-create");
        let root = base.join("root");
        write(&root.join("launcher-settings.json"), "{\"root\":\"x\"}");
        write(&root.join("marketplace").join("marketplace.json"), "{}");
        write(
            &root.join("apps").join("one").join("user-data").join("db"),
            "one",
        );
        write(
            &root.join("apps").join("two").join("user-data").join("db"),
            "two",
        );
        write(&root.join("backups").join("old").join("file"), "old");
        let target = base.join("out");
        fs::create_dir_all(&target).unwrap();

        let path = create(&root, &target, &["one".to_string()], "test").unwrap();
        assert!(path.starts_with(&target));
        assert!(path.join("launcher-settings.json").is_file());
        assert!(path.join("marketplace").join("marketplace.json").is_file());
        assert!(path
            .join("apps")
            .join("one")
            .join("user-data")
            .join("db")
            .is_file());
        assert!(!path.join("apps").join("two").exists());
        assert!(!path.join("backups").exists());

        let info = inspect(&path).unwrap();
        assert_eq!(info.apps, vec!["one"]);
        assert_eq!(info.autark_version, "test");
        assert_eq!(
            fs::read_to_string(path.join("launcher-settings.json")).unwrap(),
            "{\"root\":\"x\"}"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn restore_replaces_root_and_selected_apps_and_keeps_others() {
        let base = test_dir("backup-restore");
        let root = base.join("root");
        write(&root.join("launcher-settings.json"), "before");
        write(&root.join("apps").join("one").join("file"), "before");
        write(&root.join("apps").join("two").join("file"), "keep");
        let target = base.join("out");
        fs::create_dir_all(&target).unwrap();
        let backup = create(&root, &target, &["one".to_string()], "test").unwrap();

        write(&root.join("launcher-settings.json"), "changed");
        write(&root.join("apps").join("one").join("file"), "changed");
        write(&root.join("new-file"), "new");

        let pre = restore(&root, &backup, "RESTORE").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("launcher-settings.json")).unwrap(),
            "before"
        );
        assert_eq!(
            fs::read_to_string(root.join("apps").join("one").join("file")).unwrap(),
            "before"
        );
        assert_eq!(
            fs::read_to_string(root.join("apps").join("two").join("file")).unwrap(),
            "keep"
        );
        assert!(!root.join("new-file").exists());
        assert_eq!(
            fs::read_to_string(pre.join("launcher-settings.json")).unwrap(),
            "changed"
        );
        assert_eq!(
            fs::read_to_string(pre.join("apps").join("one").join("file")).unwrap(),
            "changed"
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn rejects_unsafe_paths_and_bad_manifests() {
        let base = test_dir("backup-reject");
        let root = base.join("root");
        write(&root.join("launcher-settings.json"), "{}");
        fs::create_dir_all(&base.join("out")).unwrap();

        assert!(create(&root, &root.join("nested"), &[], "test").is_err());
        assert!(create(&root, &base.join("out"), &["../x".to_string()], "test").is_err());
        assert!(restore(&root, &base.join("out"), "RESTORE").is_err());

        let bad = base.join("bad");
        write(&bad.join("launcher-settings.json"), "{}");
        write(
            &bad.join(MANIFEST),
            "{\"schema\":99,\"created_at\":\"x\",\"autark_version\":\"x\",\"source_root\":\"x\",\"apps\":[]}",
        );
        assert!(inspect(&bad).is_err());

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn restore_requires_the_typed_confirmation() {
        let base = test_dir("backup-confirm");
        let root = base.join("root");
        write(&root.join("launcher-settings.json"), "{}");
        let target = base.join("out");
        fs::create_dir_all(&target).unwrap();
        let backup = create(&root, &target, &[], "test").unwrap();
        assert!(restore(&root, &backup, "restore").is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}
