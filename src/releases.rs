use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

const PAGE_SIZE: usize = 30;

pub fn github_repo(source: &crate::manifest::Source) -> Option<String> {
    let url = url::Url::parse(&source.url).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let (owner, repo) = url.path().trim_matches('/').split_once('/')?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if [owner, repo].into_iter().any(|part| {
        part.is_empty()
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    }) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

#[derive(Deserialize, Serialize)]
pub struct Release {
    #[serde(rename(deserialize = "tag_name"))]
    pub tag: String,
    #[serde(default, deserialize_with = "release_name")]
    name: String,
    prerelease: bool,
}

fn release_name<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(input)?.unwrap_or_default())
}

#[derive(Serialize)]
pub struct ReleasePage {
    releases: Vec<Release>,
    has_more: bool,
}

pub fn list(repo: &str, page: u32) -> Result<ReleasePage> {
    if page == 0 {
        bail!("invalid_argument: page must be at least 1");
    }
    let path = format!("releases?per_page={PAGE_SIZE}&page={page}");
    let body = request(repo, &path)?.context("GitHub source repository not found")?;
    let releases: Vec<Release> =
        serde_json::from_slice(&body).context("invalid GitHub releases response")?;
    // A full last page may be followed by one empty page.
    let has_more = releases.len() == PAGE_SIZE;
    Ok(ReleasePage { releases, has_more })
}

pub fn latest_tag(repo: &str) -> Result<Option<String>> {
    if let Some(body) = request(repo, "releases/latest")? {
        let release: Release =
            serde_json::from_slice(&body).context("invalid GitHub latest release response")?;
        return Ok(Some(release.tag));
    }
    // GitHub returns 404 for both a repo without a stable release and an inaccessible repo.
    list(repo, 1)?;
    Ok(None)
}

fn request(repo: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let script = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
try {
    $result = Invoke-WebRequest -UseBasicParsing -Uri $env:AUTARK_RELEASE_URL -TimeoutSec 15 -Headers @{ 'User-Agent' = 'Autark'; 'Accept' = 'application/vnd.github+json' }
    [Console]::Write($result.Content)
} catch {
    if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404) { exit 44 }
    throw
}
"#;
    let output = crate::tools::new_command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env(
            "AUTARK_RELEASE_URL",
            format!("https://api.github.com/repos/{repo}/{path}"),
        )
        .output()
        .context("cannot query GitHub releases")?;
    if output.status.code() == Some(44) {
        return Ok(None);
    }
    if !output.status.success() {
        bail!(
            "GitHub releases request failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(Some(output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_is_taken_from_the_https_github_source_only() {
        let source = |url: &str| crate::manifest::Source {
            url: url.into(),
            branch: "main".into(),
        };
        assert_eq!(
            github_repo(&source("https://github.com/alice/my-app.git")).as_deref(),
            Some("alice/my-app")
        );
        assert!(github_repo(&source("https://github.com.example/alice/my-app.git")).is_none());
        assert!(github_repo(&source("https://github.com/alice/my-app/releases")).is_none());
    }

    #[test]
    fn release_page_preserves_prereleases_and_serializes_tags_for_the_ui() {
        let releases =
            serde_json::from_str(r#"[{"tag_name":"v2-rc","name":null,"prerelease":true}]"#)
                .unwrap();
        let page = ReleasePage {
            releases,
            has_more: false,
        };
        assert_eq!(
            serde_json::to_value(page).unwrap(),
            serde_json::json!({
                "releases": [{"tag":"v2-rc","name":"","prerelease":true}], "has_more":false
            })
        );
    }
}
