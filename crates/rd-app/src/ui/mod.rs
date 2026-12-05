//! The egui app (specs/ui-prototype): navigation rail, pages, toasts. Draws a frame only on input,
//! on a new Core snapshot or when a toast expires; never continuously.

mod accounts;
mod add;
mod downloads;
mod dropped;
mod format;
mod i18n;
mod settings;
mod theme;
mod toasts;
mod trace;
mod widgets;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use eframe::egui::{
    self, Align2, Frame, Key, Modal, Order, Panel, RichText, Stroke, Ui, ViewportCommand,
};
use rd_core::{Language, Settings, Theme};
use rd_extract::normalized;
use rd_store::PasswordStore;
use tokio::runtime::Handle;
use url::Url;

use crate::clipboard::{ArboardSource, ClipboardSuggestion, ClipboardWatcher};
use crate::core::{Command, Core, Event, Snapshot};
use accounts::AccountsView;
use add::AddView;
use downloads::{Actions, DownloadsView};
use dropped::Rejection;
use i18n::{t, tr};
use settings::SettingsView;
use theme::{Palette, bold};
use toasts::{Outcome, Toasts};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Downloads,
    AddLinks,
    Accounts,
    Settings,
}

const APP_NAME: &str = "RuDownloader";

/// The modifier of the page shortcuts as macOS and the other systems write it.
pub(crate) const COMMAND_KEY: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl+"
};

const PAGES: [(Page, &str, &str); 4] = [
    (Page::Downloads, "↓", "page.downloads"),
    (Page::AddLinks, "+", "page.add_short"),
    (Page::Accounts, "👤", "page.accounts"),
    (Page::Settings, "⚙", "page.settings"),
];

pub struct App {
    /// `None` only after `on_exit` handed it to `shutdown`.
    core: Option<Core>,
    runtime: Handle,
    page: Page,
    downloads: DownloadsView,
    add: AddView,
    accounts: AccountsView,
    settings: SettingsView,
    /// Theme, language and clipboard watch as last applied from the saved settings.
    applied: Option<(Theme, Language, bool)>,
    toasts: Toasts,
    shortcuts: bool,
    /// `None` when its thread could not start.
    clipboard: Option<ClipboardWatcher>,
    suggestions: Arc<Mutex<Vec<ClipboardSuggestion>>>,
    /// Dropped files are read on a thread; it sends back one result per file.
    dropped: (Sender<Vec<DropResult>>, Receiver<Vec<DropResult>>),
    /// Last window title sent, so it is set only when it changes.
    title: String,
    trace: trace::Trace,
}

impl App {
    /// `passwords` holds the archive password list the Settings page edits.
    pub fn new(
        ctx: &egui::Context,
        core: Core,
        runtime: Handle,
        passwords: Arc<dyn PasswordStore>,
    ) -> Self {
        theme::install(ctx);
        let repaint = ctx.clone();
        core.set_repaint_callback(move || repaint.request_repaint());
        let mut toasts = Toasts::default();
        let suggestions = Arc::default();
        let saved = Arc::clone(&core.snapshot().settings);
        let clipboard = watch(ctx, &core, &suggestions, saved.clipboard_monitoring);
        if let Err(error) = &clipboard {
            toasts.info(t("toast.clipboard_off"), error.to_string());
        }
        Self {
            core: Some(core),
            runtime,
            page: Page::Downloads,
            downloads: DownloadsView::new(),
            add: AddView::default(),
            accounts: AccountsView::new(),
            settings: SettingsView::new(&saved, passwords),
            applied: None,
            toasts,
            shortcuts: false,
            clipboard: clipboard.ok(),
            suggestions,
            dropped: channel(),
            title: APP_NAME.to_owned(),
            trace: trace::Trace::from_env(),
        }
    }

    /// `pending` = downloadable links waiting on the Add links page, `bad` = accounts with a
    /// problem (badges).
    fn rail(&mut self, ui: &mut Ui, pending: usize, bad: usize) {
        let p = Palette::of(ui.ctx());
        let frame = Frame::new()
            .fill(p.surface)
            .inner_margin(egui::Margin::symmetric(6, 12))
            .stroke(egui::Stroke::new(1.0, p.border));
        Panel::left("rail")
            .exact_size(76.0)
            .resizable(false)
            .frame(frame)
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for (index, (page, icon, label)) in PAGES.into_iter().enumerate() {
                        let label = t(label);
                        let hint = format!("{label} ({COMMAND_KEY}{})", index + 1);
                        let item = widgets::rail_item(ui, icon, label, self.page == page, &hint);
                        let badge = match page {
                            Page::AddLinks if pending > 0 => {
                                Some(("rail.files_waiting", pending, p.accent, p.accent_ink))
                            }
                            Page::Accounts if bad > 0 => {
                                Some(("rail.accounts_bad", bad, p.warn, p.bg))
                            }
                            _ => None,
                        };
                        if let Some((key, count, fill, ink)) = badge {
                            widgets::badge(ui, item.rect, count, fill, ink);
                            item.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    true,
                                    tr(key, &[("label", &label), ("count", &count)]),
                                )
                            });
                        }
                        if item.clicked() {
                            self.page = page;
                        }
                    }
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                        if widgets::rail_item(ui, "⌨", t("rail.keys"), false, t("rail.keys_hint"))
                            .clicked()
                        {
                            self.shortcuts = true;
                        }
                    });
                });
            });
    }

    /// Theme, language and clipboard watch live in the UI; they follow the saved settings at once.
    fn apply_settings(&mut self, ctx: &egui::Context, settings: &Settings) {
        let wanted = (
            settings.theme,
            settings.language,
            settings.clipboard_monitoring,
        );
        if self.applied == Some(wanted) {
            return;
        }
        ctx.set_theme(match settings.theme {
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
            Theme::System => egui::ThemePreference::System,
        });
        i18n::set_language(settings.language);
        if let Some(clipboard) = &self.clipboard {
            clipboard.set_enabled(settings.clipboard_monitoring);
        }
        self.applied = Some(wanted);
    }

    fn global_keys(&mut self, ctx: &egui::Context, core: &Core) {
        if self.shortcuts || self.accounts.modal_open() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let toggle_theme = ctx.input(|i| {
            let text = |s: &str| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Text(t) if t == s))
            };
            self.shortcuts |= text("?");
            if text("n") || text("N") {
                self.page = Page::AddLinks;
            }
            let keys = [Key::Num1, Key::Num2, Key::Num3, Key::Num4];
            for (key, (page, ..)) in keys.into_iter().zip(PAGES) {
                if i.modifiers.command && i.key_pressed(key) {
                    self.page = page;
                }
            }
            text("t") || text("T")
        });
        if toggle_theme {
            // Saved like the Settings choice (UI-Q13: follows the system until changed).
            let mut settings = (*core.snapshot().settings).clone();
            settings.theme = match ctx.theme() {
                egui::Theme::Dark => Theme::Light,
                egui::Theme::Light => Theme::Dark,
            };
            core.send(Command::SetSettings(Box::new(settings)));
        }
    }

    /// Reads dropped text files into Add links off the UI thread; draws the overlay while files
    /// hover (R3). Ignores drops while the shortcut sheet is open; while an Accounts modal is open,
    /// only its add dialog takes a dropped file (the cookies.txt).
    fn drop_files(&mut self, ctx: &egui::Context, core: &Core) {
        while let Ok(results) = self.dropped.1.try_recv() {
            self.add_dropped(results, core);
        }
        if self.shortcuts {
            return;
        }
        if self.accounts.modal_open() {
            let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_owned()));
            if let Some(path) = dropped.filter(|_| self.accounts.takes_files()) {
                self.accounts.dropped(&path);
            }
            return;
        }
        let (hovering, dropped) =
            ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.clone()));
        if hovering {
            drop_overlay(ctx);
        }
        if dropped.is_empty() {
            return;
        }
        if dropped.len() > dropped::MAX_FILES {
            self.toasts.info(
                tr("toast.drop_first", &[("count", &dropped::MAX_FILES)]),
                tr(
                    "toast.drop_ignored",
                    &[("count", &(dropped.len() - dropped::MAX_FILES))],
                ),
            );
        }
        let paths: Vec<_> = dropped
            .iter()
            .take(dropped::MAX_FILES)
            .map(|file| file.path().to_owned())
            .collect();
        let (sender, ctx) = (self.dropped.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            let results = paths.iter().map(|path| dropped::links_text(path)).collect();
            // The receiver lives as long as the app; a send after quit has nobody to tell.
            let _ = sender.send(results);
            ctx.request_repaint();
        });
    }

    fn add_dropped(&mut self, results: Vec<DropResult>, core: &Core) {
        let (texts, rejections): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
        if !rejections.is_empty() {
            let mut reasons: Vec<&str> = Vec::new();
            for reason in rejections.into_iter().filter_map(Result::err) {
                let reason = t(reason.key());
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
            let title = if texts.is_empty() {
                t("toast.drop_none")
            } else {
                t("toast.drop_some")
            };
            self.toasts.info(
                title,
                tr("toast.drop_only_text", &[("reasons", &reasons.join(", "))]),
            );
        }
        let texts: Vec<String> = texts.into_iter().filter_map(Result::ok).collect();
        if !texts.is_empty() {
            core.send(Command::AddText {
                text: texts.join("\n"),
                deep_analyse: false,
            });
            self.page = Page::AddLinks;
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let title = self.downloads.title(APP_NAME);
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn handle_events(&mut self, core: &mut Core) {
        while let Some(event) = core.try_event() {
            match event {
                Event::PackageFinished(id) => {
                    let snapshot = core.snapshot();
                    let name = snapshot.packages.iter().find(|p| p.id == id);
                    let name = name.map(|p| p.name.as_str()).unwrap_or_default();
                    self.toasts.info(t("toast.finished"), name);
                }
                Event::PostProcessFailed { reason, .. } => {
                    self.toasts.info(t("toast.unpack_failed"), reason)
                }
                Event::CnlUnavailable(reason) => self.toasts.info(t("toast.cnl_off"), reason),
                Event::StoreFailed(reason) => {
                    self.settings.save_failed();
                    self.toasts.info(t("toast.save_failed"), reason);
                }
                Event::Duplicates(urls) => {
                    let title = match urls.len() {
                        1 => t("toast.already_added").to_owned(),
                        count => tr("toast.already_added_many", &[("count", &count)]),
                    };
                    self.toasts.info(title, toasts::url_list(&urls));
                }
                Event::AccountNotAdded { id, reason } => self.accounts.refused(id, reason),
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let Some(mut core) = self.core.take() else {
            return;
        };
        let ctx = ui.ctx().clone();
        self.trace.frame(&ctx, frame.info().cpu_usage);
        self.handle_events(&mut core);
        self.apply_settings(&ctx, &core.snapshot().settings);
        self.global_keys(&ctx, &core);
        let suggestions = std::mem::take(
            &mut *self
                .suggestions
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for suggestion in suggestions {
            self.toasts.suggestion(&suggestion.urls);
        }
        self.drop_files(&ctx, &core);
        self.downloads.refresh(core.snapshot());
        self.update_title(&ctx);
        let snapshot = core.snapshot();
        self.rail(
            ui,
            add::model::pending_files(&snapshot),
            self.accounts.badge(&snapshot),
        );
        match self.page {
            Page::Downloads => {
                let actions = Actions {
                    keys: !self.shortcuts,
                    clipboard: self.clipboard.as_ref(),
                };
                if self.downloads.show(ui, &core, &mut self.toasts, actions) {
                    self.page = Page::AddLinks;
                }
            }
            Page::AddLinks => {
                if self.add.show(ui, &core) {
                    self.page = Page::Downloads;
                }
            }
            Page::Accounts => self.accounts.show(ui, &core, &mut self.toasts),
            Page::Settings => self.settings.show(ui, &core),
        }
        for outcome in self.toasts.show(&ctx) {
            match outcome {
                Outcome::Remove(links) => core.send(Command::Remove {
                    links,
                    delete_files: false,
                }),
                Outcome::Undo(links) => {
                    let paused = self.downloads.unhide(&links);
                    if !paused.is_empty() {
                        core.send(Command::Start(paused));
                    }
                }
                Outcome::Add(text) => {
                    core.send(Command::AddText {
                        text,
                        deep_analyse: false,
                    });
                    self.page = Page::AddLinks;
                }
            }
        }
        if self.shortcuts {
            self.shortcuts = shortcut_sheet(ui);
        }
        self.core = Some(core);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.trace.input(ctx, raw_input);
    }

    /// Sends removals still behind an Undo toast, then lets the Core flush its state.
    fn on_exit(&mut self) {
        let Some(core) = self.core.take() else {
            return;
        };
        let links = self.toasts.take_pending();
        if !links.is_empty() {
            core.send(Command::Remove {
                links,
                delete_files: false,
            });
        }
        // Built inside the runtime: the timer needs its reactor. macOS "Quit" (Cmd+Q, Dock) runs this
        // outside any runtime context, and a panic here aborts the app.
        let shutdown =
            async { tokio::time::timeout(Duration::from_secs(10), core.shutdown()).await };
        if self.runtime.block_on(shutdown).is_err() {
            eprintln!("{APP_NAME}: saving the state took longer than 10 s; quitting anyway");
        }
    }
}

/// Starts the clipboard watcher (parked while `enabled` is false); suggestions wake the UI.
fn watch(
    ctx: &egui::Context,
    core: &Core,
    suggestions: &Arc<Mutex<Vec<ClipboardSuggestion>>>,
    enabled: bool,
) -> std::io::Result<ClipboardWatcher> {
    let snapshot = core.watch();
    let is_known = move |url: &Url| knows(&snapshot.borrow(), &normalized(url));
    let (ctx, suggestions) = (ctx.clone(), Arc::clone(suggestions));
    let on_suggestion = move |suggestion| {
        suggestions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(suggestion);
        ctx.request_repaint();
    };
    ClipboardWatcher::start(ArboardSource::new(), enabled, is_known, on_suggestion)
}

type DropResult = Result<String, Rejection>;

/// Whether `url` (normalised) is on either page or being checked.
fn knows(snapshot: &Snapshot, url: &Url) -> bool {
    let links = snapshot.packages.iter().flat_map(|p| &p.links);
    links
        .map(|link| &link.url)
        .chain(&snapshot.resolving)
        .any(|known| normalized(known) == *url)
}

/// String keys; key names that need no translation ("N", "Esc") are not in the tables and show as they are.
const SHORTCUTS: [(&str, &str); 13] = [
    ("keys.add_links", "N"),
    ("keys.pages", PAGE_KEYS),
    ("keys.select_row", "keys.select_row_keys"),
    ("keys.expand", "→ ←"),
    ("keys.toggle", "key.space"),
    ("keys.open_folder", "key.enter"),
    ("keys.remove", "key.delete"),
    ("keys.menu", "key.shift_f10"),
    ("keys.filter", "/"),
    ("keys.theme", "T"),
    ("keys.shortcuts", "?"),
    ("keys.check", "key.enter"),
    ("keys.close", "Esc"),
];

const PAGE_KEYS: &str = if cfg!(target_os = "macos") {
    "⌘ 1 … 4"
} else {
    "Ctrl 1 … 4"
};

/// Full-window hint while files are dragged over the window.
fn drop_overlay(ctx: &egui::Context) {
    let p = Palette::of(ctx);
    egui::Area::new(egui::Id::unique("drop"))
        .order(Order::Foreground)
        .fixed_pos(egui::Pos2::ZERO)
        .interactable(false)
        .show(ctx, |ui| {
            let rect = ctx.content_rect().shrink(12.0);
            ui.painter()
                .rect_filled(rect, 24, p.bg.gamma_multiply(0.92));
            ui.painter().rect_stroke(
                rect,
                24,
                Stroke::new(3.0, p.accent),
                egui::StrokeKind::Inside,
            );
            let center = rect.center();
            let painter = ui.painter();
            painter.text(
                center - egui::vec2(0.0, 44.0),
                Align2::CENTER_CENTER,
                "↓",
                bold(48.0),
                p.accent,
            );
            painter.text(
                center + egui::vec2(0.0, 12.0),
                Align2::CENTER_CENTER,
                t("drop.overlay_title"),
                bold(26.0),
                p.text,
            );
            painter.text(
                center + egui::vec2(0.0, 44.0),
                Align2::CENTER_CENTER,
                t("drop.overlay_hint"),
                egui::FontId::proportional(14.0),
                p.text2,
            );
        });
}

/// Returns false once closed.
fn shortcut_sheet(ui: &mut Ui) -> bool {
    let p = Palette::of(ui.ctx());
    let modal = Modal::new(egui::Id::unique("shortcuts")).show(ui.ctx(), |ui| {
        ui.set_width(380.0);
        ui.label(RichText::new(t("keys.title")).font(bold(17.0)));
        ui.add_space(8.0);
        egui::Grid::new("keys")
            .num_columns(2)
            .spacing([24.0, 8.0])
            .show(ui, |ui| {
                for (action, keys) in SHORTCUTS {
                    ui.label(t(action));
                    ui.label(RichText::new(t(keys)).color(p.text2));
                    ui.end_row();
                }
            });
    });
    !modal.should_close()
}
