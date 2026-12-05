use std::collections::HashSet;
use std::path::PathBuf;
use std::time::SystemTime;

use rd_core::Account;

use super::*;
use crate::accounts::AccountState;

fn view(enabled: bool, result: Option<Result<(), CheckProblem>>, checking: bool) -> AccountView {
    AccountView {
        account: Account {
            id: AccountId::generate(),
            site: "youtube".to_owned(),
            enabled,
            source: AccountSource::Browser {
                browser: Browser::Chrome,
                profile: None,
            },
            label: None,
        },
        state: result.map(|result| AccountState {
            result,
            checked_at: SystemTime::now(),
        }),
        checking,
        keychain_prompt: true,
    }
}

const REJECTED: CheckProblem = CheckProblem::Cookies(CookieProblem::Rejected);

#[test]
fn pill_follows_checking_then_enabled_then_state() {
    let cases = [
        (view(true, None, false), Pill::Unchecked),
        (view(true, Some(Ok(())), false), Pill::Active),
        (view(true, Some(Err(REJECTED)), false), Pill::Problem),
        (view(true, Some(Err(REJECTED)), true), Pill::Checking),
        (view(false, Some(Err(REJECTED)), false), Pill::Off),
        (view(false, None, true), Pill::Checking),
        (
            view(true, Some(Err(CheckProblem::UnknownBrowser)), false),
            Pill::Problem,
        ),
    ];
    for (view, expected) in cases {
        assert_eq!(pill(&view), expected, "{:?}", view.state);
    }
}

#[test]
fn a_check_that_proves_nothing_is_not_a_problem() {
    for result in [
        CheckProblem::YtDlpMissing,
        CheckProblem::Failed,
        CheckProblem::TimedOut,
    ] {
        let view = view(true, Some(Err(result)), false);
        assert_eq!(pill(&view), Pill::Unchecked);
        assert_eq!(problem(&view), Some(result), "the reason is still shown");
    }
}

#[test]
fn every_problem_and_refusal_has_its_own_text() {
    let problems = [
        REJECTED,
        CheckProblem::Cookies(CookieProblem::NotSignedIn),
        CheckProblem::Cookies(CookieProblem::CannotDecrypt),
        CheckProblem::Cookies(CookieProblem::NotFound),
        CheckProblem::Cookies(CookieProblem::Unreadable),
        CheckProblem::SafariNeedsFullDiskAccess,
        CheckProblem::SafariHasNoCookies,
        CheckProblem::BrowserNotInstalled,
        CheckProblem::TimedOut,
        CheckProblem::Failed,
        CheckProblem::YtDlpMissing,
        CheckProblem::UnknownBrowser,
    ]
    .map(problem_key);
    let refusals = [
        AccountRefusal::UnknownSite,
        AccountRefusal::UnknownBrowser,
        AccountRefusal::InvalidProfile,
        AccountRefusal::NotCookieFile,
        AccountRefusal::NoSiteCookie,
        AccountRefusal::ReadError,
    ]
    .map(refusal_key);
    let keys: Vec<&str> = problems.into_iter().chain(refusals).collect();
    assert_eq!(keys.iter().collect::<HashSet<_>>().len(), keys.len());
    for key in keys {
        // An unknown key shows itself; the i18n tests keep German in step with English.
        assert_ne!(t(key), key, "missing text");
    }
}

#[test]
fn source_line_names_browser_and_profile_or_the_file_never_a_path() {
    let browser = |browser, profile: Option<&str>| AccountSource::Browser {
        browser,
        profile: profile.map(str::to_owned),
    };
    assert_eq!(
        source_line(&browser(Browser::Chrome, Some("Profile 1"))),
        "Chrome · Profile 1"
    );
    assert_eq!(source_line(&browser(Browser::Firefox, None)), "Firefox");
    assert_eq!(
        source_line(&browser(Browser::Unknown("whale".to_owned()), None)),
        "whale"
    );
    let file = AccountSource::CookieFile {
        file_name: "yt.txt".to_owned(),
    };
    assert_eq!(source_line(&file), "cookies.txt · yt.txt");
}

#[test]
fn the_same_browser_profile_or_cookie_file_name_is_already_added() {
    let mut chrome = view(true, None, false);
    chrome.account.source = AccountSource::Browser {
        browser: Browser::Chrome,
        profile: Some("Profile 1".to_owned()),
    };
    let mut file = view(true, None, false);
    file.account.source = AccountSource::CookieFile {
        file_name: "yt.txt".to_owned(),
    };
    let accounts = [chrome, file];
    let browser = |browser, profile: Option<&str>| AccountInput::Browser {
        browser,
        profile: profile.map(str::to_owned),
    };
    let cookie_file = |path: &str| AccountInput::CookieFile(PathBuf::from(path));

    assert!(already_added(
        &accounts,
        &browser(Browser::Chrome, Some("Profile 1"))
    ));
    assert!(
        !already_added(&accounts, &browser(Browser::Chrome, None)),
        "other profile"
    );
    assert!(!already_added(
        &accounts,
        &browser(Browser::Brave, Some("Profile 1"))
    ));
    assert!(already_added(&accounts, &cookie_file("/elsewhere/yt.txt")));
    assert!(!already_added(&accounts, &cookie_file("/a/other.txt")));
}

#[test]
fn check_and_save_waits_for_the_check_of_its_own_account() {
    let other = view(true, Some(Ok(())), false);
    let mut mine = view(true, None, true);
    let id = mine.account.id;
    assert_eq!(outcome(std::slice::from_ref(&other), id), Outcome::Waiting);
    assert_eq!(
        outcome(&[other.clone(), mine.clone()], id),
        Outcome::Waiting
    );

    mine.checking = false;
    assert_eq!(outcome(&[mine.clone()], id), Outcome::Waiting, "unchecked");

    mine.state = view(true, Some(Err(CheckProblem::YtDlpMissing)), false).state;
    assert_eq!(
        outcome(&[mine.clone()], id),
        Outcome::Problem(CheckProblem::YtDlpMissing)
    );

    mine.state = other.state;
    assert_eq!(outcome(&[mine], id), Outcome::Saved);
}
