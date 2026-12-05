//! The "Add account" dialog (04 R14, prototype look): site YouTube, login from a browser (with an
//! optional profile) or an imported cookies.txt, then "Check and save". The core saves the account
//! at once and checks it; the dialog waits for that check and closes when it is `ok`. Otherwise it
//! shows the reason and offers "Check again", "Save anyway", or "Back", which removes the account
//! again.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Button, Modal, RichText, Spinner, TextEdit, Ui};
use rd_core::{AccountId, Browser};
use rd_ytdlp::{browser_installed, uses_keychain};

use super::model::{self, Outcome, already_added, browser_label, problem_key, refusal_key};
use crate::core::{AccountInput, AccountRefusal, Command, Core, Snapshot};
use crate::ui::i18n::{t, tr};
use crate::ui::theme::{Palette, bold, semibold};
use crate::ui::toasts::Toasts;
use crate::ui::widgets;

const SITE: &str = "youtube";
/// v1's browsers (Q-325) in the order the dialog offers them.
const BROWSERS: [Browser; 5] = [
    Browser::Chrome,
    Browser::Safari,
    Browser::Firefox,
    Browser::Brave,
    Browser::Edge,
];

pub struct AddDialog {
    /// Only browsers whose data folder exists (R12).
    browsers: Vec<Browser>,
    from_file: bool,
    browser: Option<Browser>,
    profile: String,
    path: String,
    /// The account sent with "Check and save", until its check ended.
    sent: Option<AccountId>,
    refusal: Option<AccountRefusal>,
    /// The first control takes the keyboard focus once, when the dialog opens.
    focus_first: bool,
}

enum Action {
    Send(AccountInput),
    /// Checks the sent account again (its problem may be fixed by now).
    Recheck,
    /// Removes the sent account; `close` also closes the dialog, else it goes back to the form.
    Discard {
        close: bool,
    },
    Keep,
}

impl AddDialog {
    pub fn new(home: Option<&Path>) -> Self {
        let browsers: Vec<Browser> = BROWSERS
            .into_iter()
            .filter(|browser| match home {
                Some(home) if cfg!(target_os = "macos") => browser_installed(browser, home),
                _ => true,
            })
            .collect();
        Self {
            from_file: browsers.is_empty(),
            browser: browsers.first().cloned(),
            browsers,
            profile: String::new(),
            path: String::new(),
            sent: None,
            refusal: None,
            focus_first: true,
        }
    }

    /// The account sent with "Check and save" while its check runs or its problem is shown.
    pub fn pending(&self) -> Option<AccountId> {
        self.sent
    }

    /// A file dropped on the window while the form is open is the cookies.txt to import.
    pub fn takes_files(&self) -> bool {
        self.sent.is_none()
    }

    pub fn dropped(&mut self, path: &Path) {
        self.from_file = true;
        self.path = path.display().to_string();
        self.refusal = None;
    }

    /// Whether `id` is this dialog's account; the refusal is then shown in the form.
    pub fn refused(&mut self, id: AccountId, reason: AccountRefusal) -> bool {
        if self.sent != Some(id) {
            return false;
        }
        self.sent = None;
        self.refusal = Some(reason);
        true
    }

    /// Returns false once closed.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        core: &Core,
        snapshot: &Snapshot,
        toasts: &mut Toasts,
    ) -> bool {
        let outcome = self.sent.map(|id| model::outcome(&snapshot.accounts, id));
        if outcome == Some(Outcome::Saved) {
            toasts.info(t("accounts.saved"), t("accounts.saved_text"));
            return false;
        }
        let mut action = None;
        let modal = Modal::new(egui::Id::unique("add-account")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(RichText::new(t("accounts.add_title")).font(bold(17.0)));
            ui.label(RichText::new(t("accounts.add_text")).color(Palette::of(ctx).text2));
            ui.add_space(8.0);
            ui.add_enabled_ui(self.sent.is_none(), |ui| self.form(ui));
            ui.add_space(8.0);
            action = self.footer(ui, outcome, snapshot);
        });
        if action.is_none() && modal.should_close() {
            action = Some(Action::Discard { close: true });
        }
        match action {
            Some(Action::Send(input)) => self.send(core, input),
            Some(Action::Recheck) => {
                if let Some(id) = self.sent {
                    core.send(Command::CheckAccount(id));
                }
            }
            Some(Action::Discard { close }) => {
                if let Some(id) = self.sent.take() {
                    core.send(Command::RemoveAccount(id));
                }
                return !close;
            }
            Some(Action::Keep) => return false,
            None => {}
        }
        true
    }

    fn form(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        ui.horizontal(|ui| {
            let first = ui.selectable_value(&mut self.from_file, false, t("accounts.from_browser"));
            if std::mem::take(&mut self.focus_first) {
                first.request_focus();
            }
            ui.selectable_value(&mut self.from_file, true, t("accounts.from_file"));
        });
        ui.add_space(8.0);
        if self.from_file {
            ui.label(RichText::new(t("accounts.file_label")).font(semibold(13.0)));
            let field = ui.add(
                TextEdit::singleline(&mut self.path)
                    .hint_text(t("accounts.file_hint"))
                    .desired_width(f32::INFINITY),
            );
            field.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::TextInput, true, t("accounts.file_label"))
            });
            let note = RichText::new(t("accounts.file_note")).size(12.0);
            ui.label(note.color(p.text2));
            return;
        }
        if self.browsers.is_empty() {
            ui.label(RichText::new(t("accounts.no_browser")).color(p.text2));
        }
        ui.horizontal_wrapped(|ui| {
            for browser in &self.browsers {
                let current = self.browser.as_ref() == Some(browser);
                if ui
                    .add(Button::selectable(current, browser_label(browser)))
                    .clicked()
                {
                    self.browser = Some(browser.clone());
                }
            }
        });
        if ui.link(t("accounts.other_browser")).clicked() {
            self.from_file = true;
        }
        ui.add_space(6.0);
        ui.label(RichText::new(t("accounts.profile_label")).font(semibold(13.0)));
        let field = ui.add(
            TextEdit::singleline(&mut self.profile)
                .hint_text(t("accounts.profile_hint"))
                .desired_width(f32::INFINITY),
        );
        field.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::TextInput, true, t("accounts.profile_label"))
        });
        match &self.browser {
            Some(browser) if uses_keychain(browser) => {
                let name = browser_label(browser);
                let hint = tr("accounts.keychain_hint", &[("browser", &name)]);
                ui.label(RichText::new(hint).size(12.0).color(p.text2));
            }
            Some(Browser::Safari) => full_disk_access(ui),
            _ => {}
        }
    }

    fn footer(&self, ui: &mut Ui, outcome: Option<Outcome>, snapshot: &Snapshot) -> Option<Action> {
        let p = Palette::of(ui.ctx());
        let input = self.input();
        let duplicate = outcome.is_none()
            && input
                .as_ref()
                .is_some_and(|input| already_added(&snapshot.accounts, input));
        if duplicate {
            ui.label(RichText::new(t("accounts.already_added")).color(p.err));
        }
        if let Some(refusal) = self.refusal {
            ui.label(RichText::new(t(refusal_key(refusal))).color(p.err));
        }
        if let Some(Outcome::Problem(problem)) = outcome {
            let text = format!("⚠  {}", t(problem_key(problem)));
            // Safari's Full Disk Access hint and button are in the form above already.
            ui.add(egui::Label::new(RichText::new(text).color(p.err)).wrap());
        }
        ui.add_space(8.0);
        let mut action = None;
        ui.horizontal(|ui| match outcome {
            None => {
                if ui.button(t("delete.cancel")).clicked() {
                    action = Some(Action::Discard { close: true });
                }
                let input = input.filter(|_| !duplicate);
                ui.add_enabled_ui(input.is_some(), |ui| {
                    if widgets::primary(ui, t("accounts.check_and_save"), 30.0).clicked() {
                        action = input.map(Action::Send);
                    }
                });
            }
            Some(Outcome::Waiting) => {
                if ui.button(t("delete.cancel")).clicked() {
                    action = Some(Action::Discard { close: true });
                }
                ui.add(Spinner::new().size(16.0));
                ui.label(RichText::new(t("accounts.checking_login")).color(p.text2));
            }
            Some(Outcome::Problem(_)) => {
                if widgets::primary(ui, t("accounts.check_again"), 30.0).clicked() {
                    action = Some(Action::Recheck);
                }
                if ui.button(t("accounts.save_anyway")).clicked() {
                    action = Some(Action::Keep);
                }
                if ui.link(t("accounts.back")).clicked() {
                    action = Some(Action::Discard { close: false });
                }
            }
            Some(Outcome::Saved) => {}
        });
        action
    }

    /// What "Check and save" would send; `None` while the form is incomplete.
    fn input(&self) -> Option<AccountInput> {
        if self.from_file {
            let path = self.path.trim();
            return (!path.is_empty()).then(|| AccountInput::CookieFile(PathBuf::from(path)));
        }
        let profile = self.profile.trim();
        self.browser.clone().map(|browser| AccountInput::Browser {
            browser,
            profile: (!profile.is_empty()).then(|| profile.to_owned()),
        })
    }

    fn send(&mut self, core: &Core, input: AccountInput) {
        let id = AccountId::generate();
        self.sent = Some(id);
        self.refusal = None;
        core.send(Command::AddAccount {
            id,
            site: SITE.to_owned(),
            input,
        });
    }
}

/// Safari's cookies need Full Disk Access (R10): the text and a button to the settings pane.
pub fn full_disk_access(ui: &mut Ui) {
    let p = Palette::of(ui.ctx());
    let hint = RichText::new(t("accounts.full_disk_access_hint")).size(12.0);
    ui.label(hint.color(p.text2));
    full_disk_access_button(ui);
}

/// macOS only: other systems have no such pane.
pub fn full_disk_access_button(ui: &mut Ui) {
    #[cfg(target_os = "macos")]
    if ui.button(t("accounts.open_full_disk_access")).clicked() {
        // shortcut: a failure to open System Settings is not shown; the hint names the pane.
        let _ = crate::accounts::open_full_disk_access_settings();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = ui;
}
