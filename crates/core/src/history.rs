//! Update history (`history.jsonl`, one JSON object per line, append-only).

use std::collections::HashSet;
use std::io::Write;

use crate::model::{FailureKind, HistoryEntry, JobAction, Reason};
use crate::{paths, retry, version, winget};

/// Appends an entry. Errors are logged, never fatal.
pub fn append(entry: &HistoryEntry) {
    let result = (|| -> anyhow::Result<()> {
        let line = serde_json::to_string(entry)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(paths::history_file())?;
        writeln!(file, "{line}")?;
        Ok(())
    })();
    if let Err(e) = result {
        log::warn!("history: cannot append entry: {e:#}");
    }
}

/// Reads the whole history, most recent first. Corrupt lines are skipped.
pub fn load() -> Vec<HistoryEntry> {
    let Ok(text) = std::fs::read_to_string(paths::history_file()) else {
        return Vec::new();
    };
    let mut entries: Vec<HistoryEntry> =
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    entries.reverse();
    entries
}

/// After this many failed attempts in a row, an update is no longer
/// preselected nor part of "Update all", and MAJestic suggests ignoring it.
pub const FAILURE_LIMIT: u32 = 3;
/// The same, when the failures already tell that trying again is useless:
/// two installations without effect, or a program updated by something else.
const HOPELESS_LIMIT: u32 = 2;
/// Failures at other versions are forgotten after this: the publisher or
/// winget may have fixed the problem since.
const MEMORY_DAYS: i64 = 60;

/// Is `key`, about to be updated to `version`, an update that keeps failing?
/// Counts the failed attempts since the last success of that package:
///
/// * at this very version;
/// * or at several versions, for a program that gets a new one every few days
///   and never reaches three failures at the same one (ChatGPT). Failures
///   that say nothing about the program are left out then (see [`passing`]).
///
/// `entries`: most recent first, as [`load`] returns them. `installed`: the
/// version there now.
pub fn repeated_failures(entries: &[HistoryEntry], key: &str, version: &str, installed: Option<&str>) -> Option<Reason> {
    let attempts: Vec<&HistoryEntry> = entries
        .iter()
        .filter(|e| e.key == key)
        .take_while(|e| e.result != "succeeded")
        .filter(|e| matches!(e.action, JobAction::Upgrade | JobAction::Interactive | JobAction::InstallVersion { .. }))
        .collect();
    let failed: Vec<&HistoryEntry> = attempts.iter().copied().filter(|e| e.result == "failed").collect();

    // The version there moved on between two attempts, none of which worked.
    let seen: Vec<&str> = installed.into_iter().chain(attempts.iter().filter_map(|e| e.from_version.as_deref())).collect();
    let updates_itself = !failed.is_empty() && seen.windows(2).any(|w| version::is_newer(w[0], w[1]));

    let limit = |failures: &[&HistoryEntry], updates_itself: bool| {
        let no_effect = failures.iter().filter(|e| e.failure == Some(FailureKind::NoEffect)).count();
        if updates_itself || no_effect >= 2 { HOPELESS_LIMIT } else { FAILURE_LIMIT }
    };

    let lasting: Vec<&HistoryEntry> = failed.iter().copied().filter(|e| !passing(e) && recent(e)).collect();
    let versions: HashSet<&str> = lasting.iter().filter_map(|e| e.to_version.as_deref()).collect();
    let count = lasting.len() as u32;
    if versions.len() >= 2 && count >= limit(&lasting, updates_itself) {
        return Some(Reason::RepeatedFailures { count, any_version: true, updates_itself });
    }

    let here: Vec<&HistoryEntry> = failed.iter().copied().filter(|e| e.to_version.as_deref() == Some(version)).collect();
    let count = here.len() as u32;
    (count >= limit(&here, false)).then_some(Reason::RepeatedFailures { count, any_version: false, updates_itself })
}

/// [`repeated_failures`] right after an attempt, from the history file.
pub fn repeated_now(key: &str, version: &str) -> Option<Reason> {
    repeated_failures(&load(), key, version, None)
}

/// A failure due to the circumstances: it does not tell that the next
/// version will fail too.
fn passing(e: &HistoryEntry) -> bool {
    use FailureKind::*;
    let circumstances = matches!(
        e.failure,
        Some(
            AppRunning | BuildRunning | InstallInProgress | RebootRequired | NoNetwork | DiskFull | CancelledByUser
                | ElevationRequired | ElevationRefused
        )
    );
    // Before 0.1.13, MAJestic did not know how to update a program installed
    // for everyone whose MSI defaults to one user (`jobs::everyone_retry`).
    let fixed_since = e.app_version.is_none() && e.code == Some(winget::MSI_INSTALL_FAILED);
    circumstances || fixed_since || retry::server_error(e.code) || retry::catalog_not_opened(e.code)
}

fn recent(e: &HistoryEntry) -> bool {
    match chrono::DateTime::parse_from_rfc3339(&e.date) {
        Ok(date) => (chrono::Local::now().fixed_offset() - date).num_days() < MEMORY_DAYS,
        Err(_) => true,
    }
}

/// Packages whose most recent attempt failed because winget will not switch
/// installation technologies. `entries`: most recent first.
pub fn technology_mismatches(entries: &[HistoryEntry]) -> HashSet<String> {
    let mut found = HashSet::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for e in entries {
        if !seen.insert(e.key.as_str()) {
            continue;
        }
        // Before 0.1.9 the same code was recorded as "not applicable".
        let mismatch = e.failure == Some(FailureKind::TechnologyMismatch) || e.code == Some(0x8A15_008E);
        if e.result == "failed" && mismatch {
            found.insert(e.key.clone());
        }
    }
    found
}

/// Deletes the history file.
pub fn clear() -> anyhow::Result<()> {
    let path = paths::history_file();
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Source;

    fn entry(key: &str, action: JobAction, to: &str, result: &str) -> HistoryEntry {
        HistoryEntry {
            date: String::new(),
            key: key.into(),
            source: Source::Winget,
            id: key.into(),
            name: key.into(),
            action,
            from_version: Some("1.0".into()),
            to_version: Some(to.into()),
            result: result.into(),
            failure: None,
            code: None,
            reboot_required: false,
            duration_secs: None,
            download_secs: None,
            install_secs: None,
            download_bytes: None,
            installer_type: None,
            app_version: Some("0.1.13".into()),
        }
    }

    fn failed(from: &str, to: &str, kind: FailureKind) -> HistoryEntry {
        HistoryEntry {
            from_version: Some(from.into()),
            failure: Some(kind),
            ..entry("winget:A", JobAction::Upgrade, to, "failed")
        }
    }

    fn repeated(count: u32, any_version: bool, updates_itself: bool) -> Option<Reason> {
        Some(Reason::RepeatedFailures { count, any_version, updates_itself })
    }

    #[test]
    fn failures_at_one_version_since_the_last_success() {
        let up = || JobAction::Upgrade;
        // Most recent first.
        let entries = vec![
            entry("winget:A", up(), "2.0", "failed"),
            entry("winget:A", JobAction::Interactive, "2.0", "failed"),
            entry("winget:B", up(), "5.0", "failed"),
            entry("winget:A", up(), "2.0", "failed"),
            entry("winget:B", up(), "5.0", "succeeded"),
            entry("winget:B", up(), "5.0", "failed"),
            entry("winget:B", up(), "5.0", "failed"),
            entry("winget:C", JobAction::Uninstall, "3.0", "failed"),
            entry("winget:C", JobAction::Uninstall, "3.0", "failed"),
            entry("winget:C", JobAction::Uninstall, "3.0", "failed"),
        ];
        let get = |k: &str, v: &str| repeated_failures(&entries, k, v, Some("1.0"));
        assert_eq!(get("winget:A", "2.0"), repeated(3, false, false));
        // The next version gets its chance: only one version failed so far
        // (Xodo 2026.3.0, refused four times by its server; 2026.4.0 worked).
        assert_eq!(get("winget:A", "2.1"), None);
        // Only the failure after B's last success counts.
        assert_eq!(get("winget:B", "5.0"), None);
        assert_eq!(get("winget:C", "3.0"), None);
    }

    #[test]
    fn failures_at_version_after_version() {
        use FailureKind::*;
        // ChatGPT: a new version every few days, each one without effect.
        let chatgpt = vec![
            failed("26.1027.6604.0", "26.1029.7803.0", NoEffect),
            failed("26.1023.6123.0", "26.1023.6621.0", NoEffect),
        ];
        let next = |entries: &[HistoryEntry]| repeated_failures(entries, "winget:A", "26.1103.3517.0", Some("26.1027.6604.0"));
        assert_eq!(next(&chatgpt), repeated(2, true, true));
        assert_eq!(next(&chatgpt[1..]), None, "one failure is not a habit");

        // Three different versions, installed version never moving.
        let stuck = |kind| vec![failed("1.0", "1.3", kind), failed("1.0", "1.2", kind), failed("1.0", "1.1", kind)];
        let next = |entries: &[HistoryEntry]| repeated_failures(entries, "winget:A", "1.4", Some("1.0"));
        assert_eq!(next(&stuck(InstallerFailed)), repeated(3, true, false));
        assert_eq!(next(&stuck(InstallerFailed)[1..]), None);
        // Circumstances: the program is not at fault.
        assert_eq!(next(&stuck(InstallInProgress)), None);
        assert_eq!(next(&stuck(ElevationRefused)), None);
        let http = |code| stuck(DownloadFailed).into_iter().map(|e| HistoryEntry { code: Some(code), ..e }).collect::<Vec<_>>();
        assert_eq!(next(&http(0x8019_01F8)), None, "server errors (504)");
        assert_eq!(next(&http(0x8019_0193)), repeated(3, true, false), "refused every time (403)");
        // A success wipes the slate clean.
        let mut entries = stuck(InstallerFailed);
        entries.insert(0, entry("winget:A", JobAction::Upgrade, "1.3", "succeeded"));
        assert_eq!(next(&entries), None);
        // Old failures are forgotten.
        let old: Vec<HistoryEntry> =
            stuck(InstallerFailed).into_iter().map(|e| HistoryEntry { date: "2020-01-01T10:00:00+01:00".into(), ..e }).collect();
        assert_eq!(next(&old), None);
    }

    #[test]
    fn msi_failures_recorded_before_the_fix_do_not_count() {
        let fail = |to: &str, app: Option<&str>| HistoryEntry {
            code: Some(winget::MSI_INSTALL_FAILED),
            app_version: app.map(str::to_string),
            ..failed("0.20", to, FailureKind::InstallerFailed)
        };
        let next = |app| {
            let entries = vec![fail("0.23", app), fail("0.22", app), fail("0.21", app)];
            repeated_failures(&entries, "winget:A", "0.24", Some("0.20"))
        };
        assert_eq!(next(None), None);
        assert_eq!(next(Some("0.1.13")), repeated(3, true, false));
    }

    #[test]
    fn remembered_technology_mismatches() {
        let failed = |key: &str, kind| HistoryEntry { failure: Some(kind), ..entry(key, JobAction::Upgrade, "2.0", "failed") };
        // Most recent first.
        let entries = vec![
            failed("winget:Microsoft.Edge", FailureKind::TechnologyMismatch),
            HistoryEntry { code: Some(0x8A15_008E), ..failed("winget:Old", FailureKind::UpgradeNotApplicable) },
            failed("winget:A", FailureKind::DownloadFailed),
            failed("winget:A", FailureKind::TechnologyMismatch),
            entry("winget:B", JobAction::Upgrade, "2.0", "succeeded"),
            failed("winget:B", FailureKind::TechnologyMismatch),
        ];
        let found = technology_mismatches(&entries);
        assert!(found.contains("winget:Microsoft.Edge"));
        assert!(found.contains("winget:Old"), "code recorded before 0.1.9");
        // Only the most recent attempt counts, and a success clears it.
        assert!(!found.contains("winget:A"));
        assert!(!found.contains("winget:B"));
    }
}
