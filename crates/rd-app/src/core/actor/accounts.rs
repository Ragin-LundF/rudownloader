//! Site accounts in the core (04 Y5): the account commands, checks in spawned tasks, and what yt-dlp
//! runs report about an account. States live in memory only; every change of the list is saved and
//! rebuilds yt-dlp's account list.

use std::time::SystemTime;

use rd_core::{Account, AccountId, AccountSource, Site, Transfer};
use rd_ytdlp::{
    AccountUse, CHECK_TIMEOUT, CheckProblem, CookieSource, InvalidBrowser, check_account,
};
use url::Url;

use super::Actor;
use crate::accounts::{AccountState, ImportError, proves_nothing};
use crate::core::command::{AccountInput, AccountRefusal};
use crate::core::{Event, compose};

/// A finished check, sent back to the actor.
pub(super) struct Checked {
    id: AccountId,
    started: SystemTime,
    result: Result<(), CheckProblem>,
}

impl Actor {
    pub(super) async fn add_account(&mut self, id: AccountId, site: &str, input: AccountInput) {
        if self
            .settings
            .accounts
            .iter()
            .any(|account| account.id == id)
        {
            return;
        }
        let Some(site) = Site::by_key(site) else {
            return self.refuse_account(id, AccountRefusal::UnknownSite);
        };
        let source = match input {
            AccountInput::Browser { browser, profile } => {
                if let Err(error) =
                    CookieSource::browser(id, site, browser.clone(), profile.clone())
                {
                    let reason = match error {
                        InvalidBrowser::Profile => AccountRefusal::InvalidProfile,
                        InvalidBrowser::Unknown => AccountRefusal::UnknownBrowser,
                    };
                    return self.refuse_account(id, reason);
                }
                AccountSource::Browser { browser, profile }
            }
            AccountInput::CookieFile(original) => {
                let store = self.components.cookies.clone();
                let file = original.clone();
                let imported =
                    tokio::task::spawn_blocking(move || store.import(id, site, &file)).await;
                let refused = match imported {
                    Ok(Ok(())) => None,
                    Ok(Err(ImportError::NotCookieFile)) => Some(AccountRefusal::NotCookieFile),
                    Ok(Err(ImportError::NoSiteCookie)) => Some(AccountRefusal::NoSiteCookie),
                    Ok(Err(ImportError::Io(_))) | Err(_) => Some(AccountRefusal::ReadError),
                };
                if let Some(reason) = refused {
                    return self.refuse_account(id, reason);
                }
                let file_name = original.file_name().unwrap_or_default();
                AccountSource::CookieFile {
                    file_name: file_name.to_string_lossy().into_owned(),
                }
            }
        };
        self.settings.accounts.push(Account {
            id,
            site: site.key.to_owned(),
            enabled: true,
            source,
            label: None,
        });
        self.accounts_changed().await;
        self.check_account(id);
    }

    fn refuse_account(&mut self, id: AccountId, reason: AccountRefusal) {
        self.emit(Event::AccountNotAdded { id, reason });
    }

    pub(super) async fn remove_account(&mut self, id: AccountId) {
        let before = self.settings.accounts.len();
        self.settings.accounts.retain(|account| account.id != id);
        if self.settings.accounts.len() == before {
            return;
        }
        self.accounts.remove(&id);
        // A running check's result is dropped when it comes (`on_checked`).
        self.checking.remove(&id);
        let store = self.components.cookies.clone();
        let removed = tokio::task::spawn_blocking(move || store.remove(id)).await;
        if let Ok(Err(error)) = removed {
            self.emit(Event::StoreFailed(format!(
                "the account's cookie file was not deleted: {error}"
            )));
        }
        self.accounts_changed().await;
    }

    pub(super) async fn move_account(&mut self, id: AccountId, up: bool) {
        let accounts = &mut self.settings.accounts;
        let Some(index) = accounts.iter().position(|account| account.id == id) else {
            return;
        };
        let other = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        let Some(other) = other.filter(|other| *other < accounts.len()) else {
            return;
        };
        accounts.swap(index, other);
        self.accounts_changed().await;
    }

    pub(super) async fn enable_account(&mut self, id: AccountId, enabled: bool) {
        let account = self.settings.accounts.iter_mut().find(|a| a.id == id);
        let Some(account) = account.filter(|account| account.enabled != enabled) else {
            return;
        };
        account.enabled = enabled;
        self.accounts_changed().await;
    }

    async fn accounts_changed(&mut self) {
        self.save_settings().await;
        let settings = self.settings.clone();
        self.reassemble(&settings);
        self.changed = true;
    }

    /// Runs `rd_ytdlp::check_account` in its own task; the result comes back to [`Self::on_checked`].
    pub(super) fn check_account(&mut self, id: AccountId) {
        let Some(account) = self.settings.accounts.iter().find(|a| a.id == id) else {
            return;
        };
        let Some(source) = compose::cookie_source(account, &self.components.cookies) else {
            return self.set_state(id, Err(CheckProblem::UnknownBrowser));
        };
        let Some(ytdlp) = self.ytdlp.clone() else {
            return self.set_state(id, Err(CheckProblem::YtDlpMissing));
        };
        let Some(home) = self.home.clone() else {
            return self.set_state(id, Err(CheckProblem::Failed));
        };
        if self.checking.contains_key(&id) {
            return;
        }
        let started = SystemTime::now();
        self.checking.insert(id, started);
        self.changed = true;
        let checked = self.checked.clone();
        tokio::spawn(async move {
            let result = check_account(&ytdlp, &source, &home, CHECK_TIMEOUT).await;
            // The core stopped: nothing left to report to.
            let _ = checked.send(Checked {
                id,
                started,
                result,
            });
        });
    }

    pub(super) fn check_enabled_accounts(&mut self) {
        let enabled: Vec<AccountId> = self
            .settings
            .accounts
            .iter()
            .filter(|account| account.enabled)
            .map(|account| account.id)
            .collect();
        enabled.into_iter().for_each(|id| self.check_account(id));
    }

    pub(super) fn on_checked(&mut self, checked: Checked) {
        let Checked {
            id,
            started,
            result,
        } = checked;
        // The account was removed (and maybe added again) meanwhile.
        if self.checking.get(&id) != Some(&started) {
            return;
        }
        self.checking.remove(&id);
        self.changed = true;
        // A failure in use after the check started is newer than its result: check again, as the
        // failure's own check was skipped while this one ran (R7).
        if self
            .accounts
            .get(&id)
            .is_some_and(|state| state.checked_at > started)
        {
            return self.check_account(id);
        }
        self.set_state(id, result);
    }

    /// From a yt-dlp run (resolve or download): remember a working account on the links, or mark a
    /// failed one `bad` and note it on the link.
    pub(super) fn on_account_use(&mut self, url: &Url, used: AccountUse) {
        match used {
            AccountUse::Used(id) => {
                self.login_failures.remove(url);
                self.remember_account(url, id);
            }
            AccountUse::Failed { account, problem } => {
                self.login_failures.insert(url.clone(), problem);
                self.set_state(account, Err(CheckProblem::Cookies(problem)));
                self.check_account(account);
            }
        }
        self.changed = true;
    }

    /// A state change that makes an account usable or not rebuilds yt-dlp's list (Q-320). A result
    /// that proves nothing keeps a `bad` state with its reason.
    fn set_state(&mut self, id: AccountId, result: Result<(), CheckProblem>) {
        if !self
            .settings
            .accounts
            .iter()
            .any(|account| account.id == id)
        {
            return;
        }
        let was_bad = self.accounts.get(&id).is_some_and(AccountState::is_bad);
        if was_bad && proves_nothing(result) {
            return;
        }
        let state = AccountState {
            result,
            checked_at: SystemTime::now(),
        };
        let is_bad = state.is_bad();
        self.accounts.insert(id, state);
        self.changed = true;
        if was_bad != is_bad {
            let settings = self.settings.clone();
            self.reassemble(&settings);
        }
    }

    /// A download that needed the account: its link uses it from the first run next time, also
    /// after a restart (the transfer is stored with the item).
    fn remember_account(&mut self, url: &Url, id: AccountId) {
        for package in &mut self.packages {
            let mut remembered = false;
            for variant in package
                .links
                .iter_mut()
                .flat_map(|link| &mut link.item.variants)
            {
                if let Transfer::YtDlp {
                    url: transfer_url,
                    account,
                    ..
                } = &mut variant.transfer
                    && transfer_url == url
                    && *account != Some(id)
                {
                    *account = Some(id);
                    remembered = true;
                }
            }
            // Items are only written with their package.
            if remembered {
                self.dirty.insert(package.id);
            }
        }
    }
}
