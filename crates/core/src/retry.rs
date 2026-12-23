//! Failures that pass by themselves: when, and after how long, the same
//! installation is tried again without asking the user.
//!
//! The batch runner (window process) does the waiting, so that a wait can be
//! cancelled and shown; see `app/src/batch.rs`.

use std::time::Duration;

use crate::model::{FailureKind, WaitReason};

/// `ERROR_FAST_CACHE_DATA_NOT_FOUND`: how winget sometimes fails to open its
/// catalog. The same command works a moment later.
const CATALOG_NOT_OPENED: i64 = 0x8007_1130;

/// Windows runs one installation at a time: about five minutes in all.
const OTHER_INSTALL_WAITS: [Duration; 3] = [Duration::from_secs(180), Duration::from_secs(60), Duration::from_secs(60)];
/// Leaves the other installation the time to start its next step.
const OTHER_INSTALL_MIN: Duration = Duration::from_secs(15);
const SERVER_WAIT: Duration = Duration::from_secs(30);
const CATALOG_WAIT: Duration = Duration::from_secs(10);

/// A pause before the next try.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    pub reason: WaitReason,
    pub at_least: Duration,
    /// Same as `at_least` when there is nothing to watch meanwhile.
    pub at_most: Duration,
}

/// The pause before trying again after a failure, when `retries` were already
/// made; `None` when trying again would not help.
pub fn plan(kind: FailureKind, code: Option<i64>, retries: usize) -> Option<Pause> {
    let fixed = |reason, wait| (retries == 0).then_some(Pause { reason, at_least: wait, at_most: wait });
    match kind {
        FailureKind::InstallInProgress => OTHER_INSTALL_WAITS.get(retries).map(|&at_most| Pause {
            reason: WaitReason::OtherInstall,
            at_least: OTHER_INSTALL_MIN,
            at_most,
        }),
        FailureKind::DownloadFailed if server_error(code) => fixed(WaitReason::Server, SERVER_WAIT),
        _ if catalog_not_opened(code) => fixed(WaitReason::Catalog, CATALOG_WAIT),
        _ => None,
    }
}

/// The server had a temporary problem (408, 429, 5xx), unlike a refusal
/// (403) or a missing file (404), which would not change.
pub fn server_error(code: Option<i64>) -> bool {
    code.filter(|c| c & 0xFFFF_0000 == 0x8019_0000)
        .is_some_and(|c| matches!(c & 0xFFFF, 408 | 429 | 500..=599))
}

pub fn catalog_not_opened(code: Option<i64>) -> bool {
    code == Some(CATALOG_NOT_OPENED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_another_installation_three_times() {
        let plan = |n| plan(FailureKind::InstallInProgress, Some(0x8A15_0102), n);
        let total: Duration = (0..3).map(|n| plan(n).unwrap().at_most).sum();
        assert_eq!(total, Duration::from_secs(300));
        assert!(plan(0).unwrap().at_least < plan(0).unwrap().at_most);
        assert_eq!(plan(3), None);
    }

    #[test]
    fn temporary_server_errors_are_tried_once_more() {
        let http = |status: i64, n| plan(FailureKind::DownloadFailed, Some(0x8019_0000 | status), n);
        // 504, as answered for four programs in the same minute.
        assert_eq!(http(504, 0).unwrap().reason, WaitReason::Server);
        assert!(http(503, 0).is_some());
        assert!(http(429, 0).is_some());
        assert_eq!(http(504, 1), None);
        // Refused or missing: the answer would be the same.
        assert_eq!(http(403, 0), None);
        assert_eq!(http(404, 0), None);
        assert_eq!(plan(FailureKind::DownloadFailed, Some(0x8A15_0008), 0), None);
        assert_eq!(plan(FailureKind::DownloadFailed, None, 0), None);
    }

    #[test]
    fn other_failures_are_left_to_the_user() {
        assert_eq!(plan(FailureKind::Unknown, Some(0x8007_1130), 0).unwrap().reason, WaitReason::Catalog);
        assert_eq!(plan(FailureKind::Unknown, Some(0x8007_1130), 1), None);
        assert_eq!(plan(FailureKind::Unknown, Some(1), 0), None);
        assert_eq!(plan(FailureKind::InstallerFailed, Some(0x8A15_0049), 0), None);
        assert_eq!(plan(FailureKind::ElevationRefused, Some(0x8007_04C7), 0), None);
    }
}
