use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const REPO: &str = "verzly/autark";
const ASSET: &str = "autark-windows-x64.exe";
const CHECKSUM_ASSET: &str = "autark-windows-x64.exe.sha256";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, Serialize)]
pub struct AutarkUpdate {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub supported: bool,
}

pub fn check() -> Result<AutarkUpdate> {
    let current = env!("CARGO_PKG_VERSION").to_string();
    if cfg!(debug_assertions) {
        let latest = current.clone();
        return Ok(AutarkUpdate {
            current,
            latest,
            available: false,
            supported: false,
        });
    }
    let latest = latest_tag()?;
    Ok(AutarkUpdate {
        available: is_newer(&latest, &current),
        current,
        latest,
        supported: true,
    })
}

pub fn download_latest() -> Result<(PathBuf, String)> {
    let current = env!("CARGO_PKG_VERSION");
    let target = std::env::temp_dir().join(format!("autark-update-{}.exe", std::process::id()));
    let _ = std::fs::remove_file(&target);
    let script = DOWNLOAD
        .replace("@TEMP@", &ps_quote(&target))
        .replace("@REPO@", REPO)
        .replace("@ASSET@", ASSET)
        .replace("@CHECKSUM@", CHECKSUM_ASSET);
    let latest = run_powershell(&script)?;
    let latest = latest.trim().trim_start_matches('v').to_string();
    if latest.is_empty() {
        let _ = std::fs::remove_file(&target);
        bail!("GitHub did not return a release tag");
    }
    if !is_newer(&latest, current) {
        let _ = std::fs::remove_file(&target);
        bail!("Autark is already up to date");
    }
    let size = std::fs::metadata(&target)
        .with_context(|| format!("missing downloaded update at {}", target.display()))?
        .len();
    if size == 0 {
        let _ = std::fs::remove_file(&target);
        bail!("The downloaded update is empty");
    }
    Ok((target, latest))
}

pub fn restart_with(update: &Path) -> Result<()> {
    if !update.is_file() {
        bail!("The downloaded update is missing");
    }
    let current = std::env::current_exe().context("cannot locate the running Autark exe")?;
    let pid = std::process::id();
    let helper = std::env::temp_dir().join(format!("autark-update-{pid}.ps1"));
    let log = std::env::temp_dir().join("autark-update.log");
    let script = RESTART
        .replace("@CURRENT@", &ps_quote(&current))
        .replace("@UPDATE@", &ps_quote(update))
        .replace("@PID@", &pid.to_string())
        .replace("@LOG@", &ps_quote(&log));
    std::fs::write(&helper, script)
        .with_context(|| format!("cannot write update helper at {}", helper.display()))?;
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&helper)
        // CREATE_NO_WINDOW alone keeps the helper alive after this process exits.
        // DETACHED_PROCESS makes PowerShell ignore -File in this environment, so
        // the old helper never ran and the update was silently left in TEMP.
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("cannot start update helper at {}", helper.display()))?;
    Ok(())
}

fn latest_tag() -> Result<String> {
    let script = LATEST
        .replace("@REPO@", REPO);
    let tag = run_powershell(&script)?;
    let tag = tag.trim().trim_start_matches('v').to_string();
    if tag.is_empty() {
        bail!("GitHub did not return a release tag");
    }
    Ok(tag)
}

fn run_powershell(script: &str) -> Result<String> {
    let output = crate::tools::new_command("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .output()
        .context("cannot run PowerShell")?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        let error = error.trim();
        bail!(
            "PowerShell update command failed: {}",
            if error.is_empty() { "unknown error" } else { error }
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn ps_quote(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(value: &str) -> Vec<u64> {
        let value = value.trim().trim_start_matches('v');
        value
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    }
    parts(latest) > parts(current)
}

const LATEST: &str = r#"
$ErrorActionPreference = 'Stop'
try {
  $response = Invoke-WebRequest -UseBasicParsing -Uri 'https://api.github.com/repos/@REPO@/releases/latest' -Headers @{ 'User-Agent' = 'Autark' }
  $release = $response.Content | ConvertFrom-Json
  if (-not $release.tag_name) { throw 'No release tag' }
  [string]$release.tag_name
} catch {
  Write-Error $_
  exit 1
}
"#;

const DOWNLOAD: &str = r#"
$ErrorActionPreference = 'Stop'
try {
  $response = Invoke-WebRequest -UseBasicParsing -Uri 'https://api.github.com/repos/@REPO@/releases/latest' -Headers @{ 'User-Agent' = 'Autark' }
  $release = $response.Content | ConvertFrom-Json
  $tag = [string]$release.tag_name
  if (-not $tag) { throw 'No release tag' }
  $asset = @($release.assets) | Where-Object { $_.name -eq '@ASSET@' } | Select-Object -First 1
  if (-not $asset) { throw 'Release exe not found' }
  $sum = @($release.assets) | Where-Object { $_.name -eq '@CHECKSUM@' } | Select-Object -First 1
  if (-not $sum) { throw 'Release checksum not found' }
  Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile '@TEMP@'
  $sumResponse = Invoke-WebRequest -UseBasicParsing -Uri $sum.browser_download_url
  $sumText = if ($sumResponse.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($sumResponse.Content) } else { [string]$sumResponse.Content }
  $expected = ($sumText -split '\s+')[0].ToLower()
  $actual = (Get-FileHash -LiteralPath '@TEMP@' -Algorithm SHA256).Hash.ToLower()
  if ($expected -ne $actual) { throw 'SHA-256 mismatch' }
  $tag
} catch {
  Remove-Item -LiteralPath '@TEMP@' -Force -ErrorAction SilentlyContinue
  Write-Error $_
  exit 1
}
"#;

const RESTART: &str = r#"
$ErrorActionPreference = 'Stop'
$current = '@CURRENT@'
$update = '@UPDATE@'
$waitFor = @PID@
$log = '@LOG@'
function Write-UpdateLog($message) {
  try { "$((Get-Date).ToString('o')) $message" | Out-File -LiteralPath $log -Append -Encoding utf8 } catch {}
}
Write-UpdateLog "update helper started; waiting for PID $waitFor"
try {
  $deadline = (Get-Date).AddSeconds(120)
  while ((Get-Process -Id $waitFor -ErrorAction SilentlyContinue) -and ((Get-Date) -lt $deadline)) {
    Start-Sleep -Milliseconds 200
  }
  if (Get-Process -Id $waitFor -ErrorAction SilentlyContinue) {
    throw "Autark PID $waitFor did not exit within 120 seconds"
  }
  $moved = $false
  for ($attempt = 1; $attempt -le 20; $attempt++) {
    try {
      Move-Item -LiteralPath $update -Destination $current -Force
      $moved = $true
      break
    } catch {
      Write-UpdateLog "replace attempt $attempt failed: $($_.Exception.Message)"
      Start-Sleep -Milliseconds 250
    }
  }
  if (-not $moved) { throw "could not replace $current" }
  if (-not (Test-Path -LiteralPath $current)) { throw "replacement exe is missing" }
  Write-UpdateLog "replaced $current; starting it"
  Start-Process -FilePath $current -WorkingDirectory (Split-Path -Parent $current)
} catch {
  Write-UpdateLog "Autark update failed: $($_.Exception.Message)"
  if (Test-Path -LiteralPath $current) {
    try { Start-Process -FilePath $current -WorkingDirectory (Split-Path -Parent $current) } catch {}
  }
  exit 1
} finally {
  Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_calver_components_numerically() {
        assert!(is_newer("2026.11.10", "2026.11.9"));
        assert!(is_newer("2026.12.0", "2026.11.99"));
        assert!(!is_newer("2026.11.3", "2026.11.3"));
        assert!(!is_newer("2026.10.9", "2026.11.3"));
    }

    #[test]
    fn accepts_optional_v_prefix() {
        assert!(is_newer("v2026.11.4", "2026.11.3"));
        assert!(!is_newer("v2026.11.3", "2026.11.3"));
    }
}
