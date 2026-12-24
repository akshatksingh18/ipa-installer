//! Fetches finished builds from the GitHub repositories of the apps kept renewed. It only reads, and
//! goes through GitHub's own `gh` tool, so this app never sees the GitHub sign-in.

use std::io::{Cursor, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::inbox;
use crate::install::is_ipa;
use crate::plan::is_newer;
use crate::renew::App;

/// The kinds of reply to ask for. GitHub refuses `FILE` for what a run uploaded, though it is a file.
const JSON: &str = "application/vnd.github+json";
const FILE: &str = "application/octet-stream";
/// A draft release counts only with this line in its notes; the build adds it after every check.
const PASSED: &str = "Checks and build passed.";
/// Far more than an app for one person needs.
const SIZE_LIMIT: u64 = 1024 * 1024 * 1024;
/// How many build runs to look back for one that passed.
const RUNS_BACK: usize = 5;

/// The download that was handled last, so it is not fetched again.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Last {
    /// GitHub's number of the file.
    pub id: u64,
    /// What it put in Downloads\IPAs, to take away when a newer one comes.
    pub file: Option<String>,
    pub sha256: String,
}

pub struct Download {
    pub id: u64,
    pub file: String,
    pub bytes: Vec<u8>,
}

/// `owner/name` from what a person typed or pasted.
pub fn repository(text: &str) -> Option<String> {
    let text = text.trim().trim_end_matches('/');
    let text = text.strip_prefix("https://").unwrap_or(text);
    let text = text.strip_prefix("github.com/").unwrap_or(text);
    let (owner, name) = text.split_once('/')?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    let good = |part: &str| {
        part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (good(owner) && good(name)).then(|| format!("{owner}/{name}"))
}

#[derive(Deserialize)]
struct Release {
    draft: bool,
    body: Option<String>,
    created_at: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Deserialize)]
struct Artifacts {
    artifacts: Vec<Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    id: u64,
    name: String,
    size_in_bytes: u64,
    expired: bool,
    created_at: String,
    digest: Option<String>,
    workflow_run: Option<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    repository_id: u64,
    head_repository_id: Option<u64>,
}

#[derive(Deserialize)]
struct RunResult {
    conclusion: Option<String>,
}

/// Downloads the newest finished build, unless it is the one numbered `known`. Finished builds are
/// releases when the repository has any with an IPA, and otherwise what its passed runs uploaded.
pub fn newest(repo: &str, known: Option<u64>) -> Result<Option<Download>> {
    let releases: Vec<Release> = ask(&format!("repos/{repo}/releases?per_page=20"))?;
    if releases.iter().any(|r| plain_ipa(&r.assets).is_some()) {
        let Some(asset) = passed(&releases).filter(|a| Some(a.id) != known) else {
            return Ok(None);
        };
        let path = format!("repos/{repo}/releases/assets/{}", asset.id);
        let bytes = fetch(&path, FILE, asset.size, asset.digest.as_deref())?;
        return Ok(Some(Download {
            id: asset.id,
            file: safe_name(&asset.name),
            bytes,
        }));
    }

    let list: Artifacts = ask(&format!("repos/{repo}/actions/artifacts?per_page=50"))?;
    for (artifact, run) in own_builds(&list.artifacts).into_iter().take(RUNS_BACK) {
        if Some(artifact.id) == known {
            return Ok(None);
        }
        let result: RunResult = ask(&format!("repos/{repo}/actions/runs/{run}"))?;
        if result.conclusion.as_deref() != Some("success") {
            continue;
        }
        let path = format!("repos/{repo}/actions/artifacts/{}/zip", artifact.id);
        let zip = fetch(
            &path,
            JSON,
            artifact.size_in_bytes,
            artifact.digest.as_deref(),
        )?;
        let (file, bytes) = unzip_ipa(&zip)?;
        return Ok(Some(Download {
            id: artifact.id,
            file,
            bytes,
        }));
    }
    Ok(None)
}

/// Tests that a repository can be read.
pub fn reachable(repo: &str) -> Result<()> {
    gh(&format!("repos/{repo}"), JSON).map(drop)
}

/// Puts a download in the folder when it is a newer build of `app`, and says which file it is.
pub fn place(dir: &Path, app: &App, download: &Download) -> Result<Option<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    // Not named .ipa until it is whole and known to be the right app.
    let part = dir.join(format!("{}.part", download.file));
    std::fs::write(&part, &download.bytes)
        .with_context(|| format!("Could not write to {}", dir.display()))?;
    let result = keep(&part, dir.join(&download.file), app, &download.bytes);
    std::fs::remove_file(part).ok();
    result
}

fn keep(part: &Path, to: PathBuf, app: &App, bytes: &[u8]) -> Result<Option<PathBuf>> {
    let ipa = inbox::read(part).context("The newest build is not a readable IPA")?;
    if ipa.source_id != app.source_id {
        bail!("The newest build there is another app ({})", ipa.source_id);
    }
    if !is_newer(&app.build, &ipa.build) {
        return Ok(None);
    }
    if to.exists() {
        // Someone put it there already.
        if std::fs::read(&to)? == bytes {
            return Ok(None);
        }
        bail!("A different file with the name of the newest build is already in the folder");
    }
    std::fs::rename(part, &to)?;
    Ok(Some(to))
}

/// Takes away the file an earlier download put in the folder, unless it was changed since.
pub fn clear(dir: &Path, last: &Last) {
    let Some(file) = &last.file else { return };
    let path = dir.join(file);
    if std::fs::read(&path).is_ok_and(|bytes| sha256(&bytes) == last.sha256) {
        std::fs::remove_file(path).ok();
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The IPA of the newest release that passed.
fn passed(releases: &[Release]) -> Option<&Asset> {
    releases
        .iter()
        .filter(|r| !r.draft || r.body.as_ref().is_some_and(|b| b.contains(PASSED)))
        .filter_map(|r| Some((&r.created_at, plain_ipa(&r.assets)?)))
        .max_by_key(|(created, _)| *created)
        .map(|(_, asset)| asset)
}

/// Variants of the app carry an extra word in the name, so the shortest name is the plain one.
fn plain_ipa(assets: &[Asset]) -> Option<&Asset> {
    assets
        .iter()
        .filter(|a| is_ipa(Path::new(&a.name)))
        .min_by_key(|a| a.name.len())
}

/// Uploaded IPAs with their run, newest first. Runs started from someone else's copy of the
/// repository are left out: their files show up here too, and could hold anything.
fn own_builds(artifacts: &[Artifact]) -> Vec<(&Artifact, u64)> {
    let mut builds: Vec<_> = artifacts
        .iter()
        .filter(|a| {
            !a.expired
                && a.name
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|word| word.eq_ignore_ascii_case("ipa"))
        })
        .filter_map(|a| {
            let run = a.workflow_run.as_ref()?;
            (run.head_repository_id == Some(run.repository_id)).then_some((a, run.id))
        })
        .collect();
    builds.sort_by(|(a, _), (b, _)| b.created_at.cmp(&a.created_at));
    builds
}

fn unzip_ipa(zip: &[u8]) -> Result<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(Cursor::new(zip)).context("The build is damaged")?;
    let mut best: Option<(usize, String)> = None;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name()?.to_string();
        let shorter = best.as_ref().is_none_or(|(_, b)| name.len() < b.len());
        if is_ipa(Path::new(&name)) && shorter {
            best = Some((index, name));
        }
    }
    let (index, name) = best.context("The newest build holds no IPA")?;
    let mut bytes = Vec::new();
    archive
        .by_index(index)?
        .take(SIZE_LIMIT)
        .read_to_end(&mut bytes)?;
    Ok((safe_name(&name), bytes))
}

/// Only a plain file name, so nothing can land outside the folder.
pub fn safe_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    name.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' | ' ' => c,
            _ => '_',
        })
        .collect()
}

fn fetch(path: &str, accept: &str, size: u64, digest: Option<&str>) -> Result<Vec<u8>> {
    if size > SIZE_LIMIT {
        bail!("The newest build is too large");
    }
    let bytes = gh(path, accept)?;
    let digest = digest
        .and_then(|d| d.strip_prefix("sha256:"))
        .context("GitHub gave no checksum for the newest build")?;
    if !sha256(&bytes).eq_ignore_ascii_case(digest) {
        bail!("The download did not match GitHub's checksum");
    }
    Ok(bytes)
}

fn ask<T: DeserializeOwned>(path: &str) -> Result<T> {
    let bytes = gh(path, JSON)?;
    serde_json::from_slice(&bytes).context("GitHub sent an unexpected reply")
}

fn gh(path: &str, accept: &str) -> Result<Vec<u8>> {
    let mut command = Command::new("gh");
    command
        .args(["api", "--method", "GET", "-H"])
        .arg(format!("Accept: {accept}"))
        .arg(path)
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().map_err(|error| match error.kind() {
        ErrorKind::NotFound => anyhow!("GitHub's tool \"gh\" is not installed on this PC"),
        _ => anyhow!(error).context("GitHub's tool \"gh\" did not start"),
    })?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    bail!("{}", explain(&String::from_utf8_lossy(&output.stderr)))
}

fn explain(error: &str) -> String {
    let has = |text: &str| error.contains(text);
    if has("gh auth login") || has("HTTP 401") {
        "Sign in to GitHub again: run \"gh auth login\" in a terminal".into()
    } else if has("HTTP 404") {
        "GitHub has no such repository, or this PC's GitHub sign-in can't open it".into()
    } else if has("error connecting") || has("dial tcp") || has("no such host") {
        "No way to GitHub right now".into()
    } else {
        let line = error.lines().find(|l| !l.trim().is_empty());
        format!("GitHub said no: {}", line.unwrap_or("no reason given"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn repositories_are_read_from_names_and_links() {
        for text in [
            "me/my-app",
            " https://github.com/me/my-app/ ",
            "github.com/me/my-app.git",
        ] {
            assert_eq!(repository(text).as_deref(), Some("me/my-app"), "{text}");
        }
        for text in [
            "",
            "my-app",
            "me/",
            "me/a/b",
            "me/..",
            "-x/a",
            "me/a?b",
            "https://example.com/me/a",
        ] {
            assert_eq!(repository(text), None, "{text}");
        }
    }

    #[test]
    fn the_newest_passed_release_and_its_plain_ipa_are_taken() {
        let releases: Vec<Release> = serde_json::from_str(
            r#"[
            {"draft":true,"body":"Still testing","created_at":"2026-01-03T00:00:00Z","assets":[
                {"id":30,"name":"App-3.ipa","size":1,"digest":null}]},
            {"draft":true,"body":"x\nChecks and build passed.","created_at":"2026-01-02T00:00:00Z","assets":[
                {"id":21,"name":"App-2-controls.ipa","size":1,"digest":null},
                {"id":22,"name":"App-2.ipa","size":1,"digest":null},
                {"id":23,"name":"SUMS","size":1,"digest":null}]},
            {"draft":false,"body":null,"created_at":"2026-01-01T00:00:00Z","assets":[
                {"id":10,"name":"App-1.ipa","size":1,"digest":null}]}]"#,
        )
        .unwrap();
        assert_eq!(passed(&releases).unwrap().id, 22);
        assert_eq!(passed(&releases[2..]).unwrap().id, 10);
        assert!(passed(&releases[..1]).is_none());
    }

    #[test]
    fn builds_from_other_peoples_copies_are_left_out() {
        let list: Artifacts = serde_json::from_str(
            r#"{"artifacts":[
            {"id":1,"name":"app-ipa-1","size_in_bytes":1,"expired":false,"created_at":"2026-01-01","digest":null,
                "workflow_run":{"id":11,"repository_id":5,"head_repository_id":5}},
            {"id":2,"name":"app-ipa-2","size_in_bytes":1,"expired":false,"created_at":"2026-01-02","digest":null,
                "workflow_run":{"id":12,"repository_id":5,"head_repository_id":5}},
            {"id":3,"name":"app-ipa-3","size_in_bytes":1,"expired":false,"created_at":"2026-01-03","digest":null,
                "workflow_run":{"id":13,"repository_id":5,"head_repository_id":6}},
            {"id":4,"name":"screenshots-4","size_in_bytes":1,"expired":false,"created_at":"2026-01-04","digest":null,
                "workflow_run":{"id":14,"repository_id":5,"head_repository_id":5}},
            {"id":5,"name":"app-ipa-5","size_in_bytes":1,"expired":true,"created_at":"2026-01-05","digest":null,
                "workflow_run":{"id":15,"repository_id":5,"head_repository_id":5}},
            {"id":6,"name":"app-ipa-6","size_in_bytes":1,"expired":false,"created_at":"2026-01-06","digest":null,
                "workflow_run":null}]}"#,
        )
        .unwrap();
        let ids: Vec<_> = own_builds(&list.artifacts)
            .iter()
            .map(|(a, run)| (a.id, *run))
            .collect();
        assert_eq!(ids, [(2, 12), (1, 11)]);
    }

    #[test]
    fn the_plain_ipa_comes_out_of_an_upload() {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["App-widgets-1.ipa", "out/App-1.ipa", "SHA256SUMS"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let (name, inside) = unzip_ipa(&bytes).unwrap();
        assert_eq!(name, "App-1.ipa");
        assert_eq!(inside, b"out/App-1.ipa");
    }

    #[test]
    fn names_cannot_leave_the_folder() {
        assert_eq!(safe_name("..\\..\\a.ipa"), "a.ipa");
        assert_eq!(safe_name("C:x/App 1.0+2.ipa"), "App 1.0_2.ipa");
        assert_eq!(safe_name("a:b.ipa"), "a_b.ipa");
    }

    #[test]
    fn only_a_newer_build_of_the_same_app_is_placed_and_its_old_file_cleared() {
        let dir = std::env::temp_dir().join(format!("ipa-installer-github-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = |source_id: &str, build: &str| App {
            iphone: String::new(),
            source_id: source_id.into(),
            id: String::new(),
            name: "App".into(),
            version: "1.0".into(),
            build: build.into(),
            expires: 0,
        };
        let made = dir.join("made.zip");
        inbox::write_ipa(&made, "10");
        let download = Download {
            id: 1,
            file: "A-10.ipa".into(),
            bytes: std::fs::read(&made).unwrap(),
        };
        std::fs::remove_file(made).unwrap();

        assert!(place(&dir, &app("a", "10"), &download).unwrap().is_none());
        assert!(place(&dir, &app("other", "9"), &download).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        let placed = place(&dir, &app("a", "9"), &download).unwrap().unwrap();
        assert_eq!(placed, dir.join("A-10.ipa"));
        // The same file again is fine; a different one under that name is not touched.
        assert!(place(&dir, &app("a", "9"), &download).unwrap().is_none());
        let last = Last {
            id: 1,
            file: Some("A-10.ipa".into()),
            sha256: sha256(&download.bytes),
        };
        std::fs::write(&placed, "changed").unwrap();
        assert!(place(&dir, &app("a", "9"), &download).is_err());
        clear(&dir, &last);
        assert!(placed.exists());
        std::fs::write(&placed, &download.bytes).unwrap();
        clear(&dir, &last);
        assert!(!placed.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failures_say_what_to_do() {
        assert!(explain("To get started, please run:  gh auth login").contains("Sign in"));
        assert!(explain("gh: Not Found (HTTP 404)").contains("no such repository"));
        assert!(explain("error connecting to api.github.com").contains("right now"));
        assert_eq!(explain("\nodd\n"), "GitHub said no: odd");
    }
}
