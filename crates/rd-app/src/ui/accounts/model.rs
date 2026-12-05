//! What the Accounts page shows for an account, without egui: the state pill, the texts of reasons
//! and refusals, the source line, and how a "Check and save" ended (04 R13, R14).

use rd_core::{AccountId, AccountSource, Browser};
use rd_ytdlp::{CheckProblem, CookieProblem};

use crate::core::{AccountInput, AccountRefusal, AccountView};
use crate::ui::i18n::{t, tr};

/// The state pill of a row; always icon plus word, never colour alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pill {
    Checking,
    /// Disabled by the user: never used, whatever its state.
    Off,
    /// No check yet, or the last check proved nothing (yt-dlp missing, no network, timeout).
    Unchecked,
    Active,
    /// `bad`: not used until checked again.
    Problem,
}

pub fn pill(view: &AccountView) -> Pill {
    if view.checking {
        return Pill::Checking;
    }
    if !view.account.enabled {
        return Pill::Off;
    }
    match view.state {
        None => Pill::Unchecked,
        Some(state) if state.is_bad() => Pill::Problem,
        Some(state) if state.result.is_ok() => Pill::Active,
        Some(_) => Pill::Unchecked,
    }
}

/// The reason of the last failed check or use, if any.
pub fn problem(view: &AccountView) -> Option<CheckProblem> {
    view.state.and_then(|state| state.result.err())
}

pub fn problem_key(problem: CheckProblem) -> &'static str {
    match problem {
        CheckProblem::Cookies(CookieProblem::Rejected) => "accounts.problem.rejected",
        CheckProblem::Cookies(CookieProblem::NotSignedIn) => "accounts.problem.not_signed_in",
        CheckProblem::Cookies(CookieProblem::CannotDecrypt) => "accounts.problem.keychain",
        CheckProblem::Cookies(CookieProblem::NotFound) => "accounts.problem.not_found",
        CheckProblem::Cookies(CookieProblem::Unreadable) => "accounts.problem.unreadable",
        CheckProblem::SafariNeedsFullDiskAccess => "accounts.problem.full_disk_access",
        CheckProblem::SafariHasNoCookies => "accounts.problem.safari_no_cookies",
        CheckProblem::BrowserNotInstalled => "accounts.problem.not_installed",
        CheckProblem::TimedOut => "accounts.problem.timed_out",
        CheckProblem::Failed => "accounts.problem.failed",
        CheckProblem::YtDlpMissing => "accounts.problem.ytdlp_missing",
        CheckProblem::UnknownBrowser => "accounts.problem.newer_version",
    }
}

pub fn refusal_key(refusal: AccountRefusal) -> &'static str {
    match refusal {
        AccountRefusal::UnknownSite => "accounts.refused.site",
        AccountRefusal::UnknownBrowser => "accounts.refused.browser",
        AccountRefusal::InvalidProfile => "accounts.refused.profile",
        AccountRefusal::NotCookieFile => "accounts.refused.not_cookie_file",
        AccountRefusal::NoSiteCookie => "accounts.refused.no_site_cookie",
        AccountRefusal::ReadError => "accounts.refused.read_error",
    }
}

/// Product names are not translated; an unknown browser shows yt-dlp's name of it.
pub fn browser_label(browser: &Browser) -> &str {
    match browser {
        Browser::Chrome => "Chrome",
        Browser::Brave => "Brave",
        Browser::Edge => "Edge",
        Browser::Firefox => "Firefox",
        Browser::Safari => "Safari",
        Browser::Unknown(name) => name,
    }
}

pub fn site_label(key: &str) -> &str {
    match key {
        "youtube" => "YouTube",
        other => other,
    }
}

/// "Chrome · Profile 1", "Firefox", or the imported file's name; never a path.
pub fn source_line(source: &AccountSource) -> String {
    match source {
        AccountSource::Browser { browser, profile } => match profile {
            Some(profile) => format!("{} · {profile}", browser_label(browser)),
            None => browser_label(browser).to_owned(),
        },
        AccountSource::CookieFile { file_name } => {
            tr("accounts.source_file", &[("name", file_name)])
        }
        AccountSource::Other(_) => t("accounts.source_unknown").to_owned(),
    }
}

/// Whether `input` is a login already on the list: the same browser and profile, or a cookies.txt
/// with the same file name (only the name is kept).
pub fn already_added(accounts: &[AccountView], input: &AccountInput) -> bool {
    accounts
        .iter()
        .any(|view| match (&view.account.source, input) {
            (
                AccountSource::Browser { browser, profile },
                AccountInput::Browser {
                    browser: wanted,
                    profile: wanted_profile,
                },
            ) => browser == wanted && profile == wanted_profile,
            (AccountSource::CookieFile { file_name }, AccountInput::CookieFile(path)) => path
                .file_name()
                .is_some_and(|name| name.to_string_lossy() == *file_name),
            _ => false,
        })
}

/// How a "Check and save" of the dialog stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Not in the snapshot yet, or its check still runs.
    Waiting,
    Saved,
    /// Saved, but the check failed: the user may keep it anyway or go back.
    Problem(CheckProblem),
}

pub fn outcome(accounts: &[AccountView], id: AccountId) -> Outcome {
    let Some(view) = accounts.iter().find(|view| view.account.id == id) else {
        return Outcome::Waiting;
    };
    match view.state {
        _ if view.checking => Outcome::Waiting,
        None => Outcome::Waiting,
        Some(state) => match state.result {
            Ok(()) => Outcome::Saved,
            Err(problem) => Outcome::Problem(problem),
        },
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
