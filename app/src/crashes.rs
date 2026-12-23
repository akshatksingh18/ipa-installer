//! Collects the crash reports of the apps kept renewed. It only reads: the iPhone keeps its own.
//! Run it with `worker::reading`.

use std::path::Path;

use anyhow::{Context, Result};
use plume_utils::Device;
use serde::Deserialize;

use crate::github::safe_name;
use crate::phone;
use crate::plan::InstalledApp;

/// Far more than any crash report.
const LIMIT: usize = 4 * 1024 * 1024;
/// What Apple calls a crash, unlike reports about memory or battery.
const CRASH: &str = "309";

#[derive(Debug, PartialEq)]
pub struct Crash {
    /// The app's ID on the iPhone.
    pub id: String,
    pub build: String,
}

#[derive(Deserialize)]
struct FirstLine {
    #[serde(default)]
    bug_type: String,
    #[serde(rename = "bundleID", default)]
    id: String,
    #[serde(default)]
    build_version: String,
}

/// Saves the reports that are not in `dir` yet, and says what they are about.
pub async fn collect(phone: &Device, apps: &[InstalledApp], dir: &Path) -> Result<Vec<Crash>> {
    let mut afc = phone::crash_files(phone).await?;
    let names = phone::step(afc.list_dir("/"))
        .await?
        .context("The iPhone did not list its crash reports")?;
    let mut crashes = Vec::new();
    for name in names {
        let path = dir.join(safe_name(&name));
        if !apps.iter().any(|app| is_report(&name, &app.program)) || path.exists() {
            continue;
        }
        let bytes = match phone::read_file(&mut afc, &format!("/{name}"), LIMIT).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            // The saved ones must still be told about. The rest comes next time.
            Err(_) => break,
        };
        if let Some(crash) = read(&bytes).filter(|c| apps.iter().any(|a| a.id == c.id)) {
            std::fs::create_dir_all(dir)?;
            std::fs::write(&path, &bytes)?;
            crashes.push(crash);
        }
    }
    Ok(crashes)
}

/// `<program>-<date>.ips`. Another program can start with the same word.
fn is_report(name: &str, program: &str) -> bool {
    !program.is_empty()
        && name.ends_with(".ips")
        && name
            .strip_prefix(program)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|rest| rest.starts_with("20"))
}

fn read(report: &[u8]) -> Option<Crash> {
    let first = report.split(|b| *b == b'\n').next()?;
    let first: FirstLine = serde_json::from_slice(first).ok()?;
    (first.bug_type == CRASH).then_some(Crash {
        id: first.id,
        build: first.build_version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reports_of_the_program_itself_count() {
        assert!(is_report("App-2026-12-20-101500.ips", "App"));
        assert!(!is_report("App-Helper-2026-12-20-101500.ips", "App"));
        assert!(!is_report("AppStore-2026-12-20-101500.ips", "App"));
        assert!(!is_report("App-2026-12-20-101500.txt", "App"));
        assert!(!is_report("-2026-12-20.ips", ""));
    }

    #[test]
    fn the_first_line_says_whose_crash_it_is() {
        let report = b"{\"bug_type\":\"309\",\"bundleID\":\"a.T\",\"build_version\":\"7\"}\n{}";
        let crash = Crash {
            id: "a.T".into(),
            build: "7".into(),
        };
        assert_eq!(read(report), Some(crash));
        assert_eq!(read(b"{\"bug_type\":\"298\"}\n{}"), None);
        assert_eq!(read(b"not json"), None);
    }
}
