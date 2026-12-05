//! The archive password list editor (R25): one password per line, kept in the keychain (Q12).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Modal, RichText, Spinner, TextEdit};
use rd_store::PasswordStore;

use crate::ui::i18n::t;
use crate::ui::theme::{Palette, bold};

pub struct PasswordEditor {
    store: Arc<dyn PasswordStore>,
    /// `Some` while the dialog is open.
    dialog: Option<Dialog>,
    /// Keychain calls run on a thread (an access prompt would freeze the window); they answer here.
    replies: (Sender<Reply>, Receiver<Reply>),
}

struct Dialog {
    /// `None` until the list is loaded; stays `None` when loading failed, so an empty list can never
    /// be saved over the stored one.
    text: Option<String>,
    busy: bool,
    error: Option<String>,
}

enum Reply {
    Loaded(Result<Vec<String>, String>),
    Saved(Result<(), String>),
}

impl PasswordEditor {
    pub fn new(store: Arc<dyn PasswordStore>) -> Self {
        Self {
            store,
            dialog: None,
            replies: channel(),
        }
    }

    /// Reads the list only now: the keychain may ask the user for access.
    pub fn open(&mut self, ctx: &egui::Context) {
        self.dialog = Some(Dialog {
            text: None,
            busy: true,
            error: None,
        });
        let store = Arc::clone(&self.store);
        self.run(ctx, move || {
            Reply::Loaded(store.load().map_err(|error| error.to_string()))
        });
    }

    fn save(&mut self, ctx: &egui::Context, list: Vec<String>) {
        let store = Arc::clone(&self.store);
        self.run(ctx, move || {
            Reply::Saved(store.save(&list).map_err(|error| error.to_string()))
        });
    }

    fn run(&self, ctx: &egui::Context, call: impl FnOnce() -> Reply + Send + 'static) {
        let (sender, ctx) = (self.replies.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            // The receiver lives as long as the app; a send after quit has nobody to tell.
            let _ = sender.send(call());
            ctx.request_repaint();
        });
    }

    /// Replies for a dialog closed meanwhile are dropped (a save can't be left: Cancel is disabled).
    fn take_replies(&mut self) {
        while let Ok(reply) = self.replies.1.try_recv() {
            let Some(dialog) = &mut self.dialog else {
                continue;
            };
            dialog.busy = false;
            match reply {
                Reply::Loaded(Ok(list)) => dialog.text = Some(list.join("\n")),
                Reply::Saved(Ok(())) => self.dialog = None,
                Reply::Loaded(Err(error)) | Reply::Saved(Err(error)) => dialog.error = Some(error),
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        self.take_replies();
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let p = Palette::of(ctx);
        let (mut close, mut save) = (false, None);
        let modal = Modal::new(egui::Id::unique("archive-passwords")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(t("settings.passwords")).font(bold(17.0)));
            ui.label(RichText::new(t("passwords.hint")).color(p.text2));
            ui.add_space(8.0);
            if let Some(text) = &mut dialog.text {
                let edit = ui.add_enabled(
                    !dialog.busy,
                    TextEdit::multiline(text)
                        .desired_rows(8)
                        .desired_width(f32::INFINITY),
                );
                edit.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::TextInput, true, t("settings.passwords"))
                });
            }
            if let Some(error) = &dialog.error {
                ui.label(RichText::new(error).color(p.err));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!dialog.busy, egui::Button::new(t("delete.cancel")))
                    .clicked()
                {
                    close = true;
                }
                let can_save = !dialog.busy && dialog.text.is_some();
                let save_button = egui::Button::new(t("passwords.save"));
                if ui.add_enabled(can_save, save_button).clicked() {
                    let text = dialog.text.as_deref().unwrap_or_default();
                    save = Some(
                        text.lines()
                            .filter(|line| !line.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    );
                }
                if dialog.busy {
                    ui.add(Spinner::new().size(16.0));
                }
            });
        });
        if let Some(list) = save {
            dialog.busy = true;
            dialog.error = None;
            self.save(ctx, list);
        } else if close || (modal.should_close() && !dialog.busy) {
            self.dialog = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use rd_store::PasswordError;

    use super::*;

    struct LockedKeychain;

    impl PasswordStore for LockedKeychain {
        fn load(&self) -> Result<Vec<String>, PasswordError> {
            Err(PasswordError("locked".to_owned()))
        }

        fn save(&self, _: &[String]) -> Result<(), PasswordError> {
            panic!("a failed load must never lead to a save");
        }
    }

    /// Takes replies until the keychain thread answered.
    fn settle(editor: &mut PasswordEditor) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while editor.dialog.as_ref().is_some_and(|dialog| dialog.busy) {
            assert!(Instant::now() < deadline, "keychain thread never answered");
            std::thread::sleep(Duration::from_millis(5));
            editor.take_replies();
        }
    }

    #[test]
    fn a_failed_load_shows_the_error_and_offers_no_editor() {
        let ctx = egui::Context::default();
        let mut editor = PasswordEditor::new(Arc::new(LockedKeychain));

        editor.open(&ctx);
        settle(&mut editor);

        let dialog = editor.dialog.as_ref().unwrap();
        assert!(dialog.text.is_none(), "no editor, so nothing to save");
        assert_eq!(dialog.error.as_deref(), Some("keychain: locked"));
    }
}
