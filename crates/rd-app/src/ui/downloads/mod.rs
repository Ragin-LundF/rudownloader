//! The Downloads page: header, filter bar, virtual package table and details panel.

mod details;
mod header;
pub mod model;
mod table;

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, CentralPanel, Frame, Key, Modal, Panel, Popup, RichText, Ui};
use rd_core::{LinkId, PackageId};

use crate::clipboard::ClipboardWatcher;
use crate::core::{Command, Core, Snapshot};
use model::{Filter, Inputs, Model, Row, Selected, Status};

use super::i18n::{t, tr};
use super::toasts::Toasts;

const HISTORY: usize = 60;
/// Below this window width the details panel is a bottom sheet (UI-Q9).
const SIDE_DETAILS_MIN_WIDTH: f32 = 1100.0;

pub struct DownloadsView {
    model: Model,
    /// The view inputs changed since the model was built.
    dirty: bool,
    filter: Filter,
    query: String,
    expanded: HashSet<PackageId>,
    /// Links behind a removal toast, and removed links until the Core drops them.
    hidden: HashSet<LinkId>,
    /// Hidden links that were going when hidden: paused meanwhile, started again on Undo.
    paused_on_hide: HashSet<LinkId>,
    selected: Option<Selected>,
    /// Shift+F10 / Menu key: open the selected row's context menu.
    open_menu: bool,
    scroll_to: Option<usize>,
    focus_search: bool,
    speed_history: VecDeque<u64>,
    last_sample: Option<Instant>,
    /// Current global limit, `None` = unlimited; follows the saved settings.
    limit: Option<u64>,
    /// "Delete files too" waiting for confirmation: the selection and its link count.
    confirm_delete: Option<(Selected, usize)>,
    /// `open` runs on a thread; it sends back why it failed.
    reveal_failures: (Sender<String>, Receiver<String>),
}

impl DownloadsView {
    pub fn new() -> Self {
        Self {
            model: Model::default(),
            dirty: true,
            filter: Filter::default(),
            query: String::new(),
            expanded: HashSet::new(),
            hidden: HashSet::new(),
            paused_on_hide: HashSet::new(),
            selected: None,
            open_menu: false,
            scroll_to: None,
            focus_search: false,
            speed_history: VecDeque::from(vec![0; HISTORY]),
            last_sample: None,
            limit: None,
            confirm_delete: None,
            reveal_failures: channel(),
        }
    }

    /// Shows the links again; returns those paused on hide, to be started again.
    pub fn unhide(&mut self, links: &[LinkId]) -> Vec<LinkId> {
        for link in links {
            self.hidden.remove(link);
        }
        self.dirty = true;
        links
            .iter()
            .copied()
            .filter(|link| self.paused_on_hide.remove(link))
            .collect()
    }

    pub fn title(&self, app: &str) -> String {
        self.model.title(app)
    }

    /// Returns true when the user asked for the Add links page.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        core: &Core,
        toasts: &mut Toasts,
        actions: Actions<'_>,
    ) -> bool {
        let ctx = ui.ctx().clone();
        while let Ok(failure) = self.reveal_failures.1.try_recv() {
            toasts.info(t("folder.cant_open"), failure);
        }
        let dialog = self.confirm_delete.is_some();
        if actions.keys && !dialog && !ctx.egui_wants_keyboard_input() && !Popup::is_any_open(&ctx)
        {
            self.keyboard(&ctx, core, toasts);
        }
        let add_links = header::show(self, ui, core, toasts);
        let empty = self.model.packages.is_empty();
        if !empty {
            self.show_details(ui, core, toasts);
        }
        let open_add = CentralPanel::default()
            .frame(Frame::central_panel(ui.style()).inner_margin(egui::Margin::symmetric(24, 12)))
            .show(ui, |ui| {
                if empty {
                    return header::empty_state(ui);
                }
                header::toolbar(self, ui);
                table::show(self, ui, core, toasts, actions.clipboard);
                false
            })
            .inner;
        self.confirm_delete_files(&ctx, core);
        open_add || add_links
    }

    fn show_details(&mut self, ui: &mut Ui, core: &Core, toasts: &mut Toasts) {
        let Some(selected) = self.selected else {
            return;
        };
        let p = super::theme::Palette::of(ui.ctx());
        let frame = Frame::new()
            .fill(p.surface)
            .inner_margin(24)
            .stroke(egui::Stroke::new(1.0, p.border));
        let side = ui.ctx().content_rect().width() >= SIDE_DETAILS_MIN_WIDTH;
        let panel = if side {
            Panel::right("details").exact_size(300.0)
        } else {
            Panel::bottom("details").exact_size(220.0)
        };
        panel.frame(frame).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                details::show(self, ui, selected, core, toasts);
            });
        });
    }

    /// Rebuilds the model when a new snapshot arrived or a view input changed. Runs every frame on
    /// every page, so the window title stays current.
    pub fn refresh(&mut self, snapshot: Arc<Snapshot>) {
        let fresh = !Arc::ptr_eq(&snapshot, &self.model.snapshot);
        if fresh {
            self.sample_speed(snapshot.speed);
            let settings = &snapshot.settings;
            self.limit = settings
                .speed_limit_enabled
                .then_some(settings.speed_limit_bytes_per_sec);
            let present: HashSet<LinkId> = snapshot
                .packages
                .iter()
                .flat_map(|package| &package.links)
                .map(|link| link.id)
                .collect();
            self.hidden.retain(|id| present.contains(id));
            self.paused_on_hide.retain(|id| present.contains(id));
        }
        if !fresh && !self.dirty {
            return;
        }
        let query = self.query.trim().to_lowercase();
        let inputs = Inputs {
            hidden: &self.hidden,
            expanded: &self.expanded,
            filter: self.filter,
            query: &query,
        };
        self.model = Model::build(snapshot, &inputs);
        self.selected = self.model.visible(self.selected);
        self.dirty = false;
    }

    /// One sample per second at most; the Core publishes about 4 snapshots per second while busy.
    fn sample_speed(&mut self, speed: u64) {
        let now = Instant::now();
        if self
            .last_sample
            .is_some_and(|last| now - last < Duration::from_secs(1))
        {
            return;
        }
        self.last_sample = Some(now);
        self.speed_history.pop_front();
        self.speed_history.push_back(speed);
    }

    fn keyboard(&mut self, ctx: &egui::Context, core: &Core, toasts: &mut Toasts) {
        let (up, down, left, right, space, delete, slash, enter, menu) = ctx.input(|i| {
            let text = |s: &str| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Text(t) if t == s))
            };
            (
                i.key_pressed(Key::ArrowUp) || text("k"),
                i.key_pressed(Key::ArrowDown) || text("j"),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::Space),
                // Backspace too: Mac keyboards have no forward Delete key.
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                text("/"),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Menu) || (i.modifiers.shift && i.key_pressed(Key::F10)),
            )
        });
        if up || down {
            self.move_selection(if up { -1 } else { 1 });
        }
        if left || right {
            self.expand_selected(right);
        }
        if space {
            self.toggle_selected(core);
        }
        if delete {
            self.remove_selected(core, toasts);
        }
        if enter && let Some(selected) = self.selected {
            self.open_folder(selected, ctx, toasts);
        }
        self.open_menu = menu && self.selected.is_some();
        self.focus_search |= slash;
    }

    fn move_selection(&mut self, step: isize) {
        let rows = self.model.rows.len();
        if rows == 0 {
            return;
        }
        let current = self.selected.and_then(|s| self.model.position(s));
        let next = match current {
            Some(index) => index.saturating_add_signed(step).min(rows - 1),
            None => 0,
        };
        self.selected = Some(self.model.selected_of(self.model.rows[next]));
        self.scroll_to = Some(next);
    }

    fn expand_selected(&mut self, open: bool) {
        if let Some(Selected::Package(id)) = self.selected {
            self.set_expanded(id, open);
        }
    }

    fn set_expanded(&mut self, id: PackageId, open: bool) {
        let changed = if open {
            self.expanded.insert(id)
        } else {
            self.expanded.remove(&id)
        };
        self.dirty |= changed;
    }

    fn toggle_selected(&mut self, core: &Core) {
        if let Some(selected) = self.selected {
            self.toggle(selected, core);
        }
    }

    /// Pauses what runs or waits, starts what is paused or failed (Space, row button, Retry).
    fn toggle(&self, selected: Selected, core: &Core) {
        let Some((links, status)) = self.model.targets(selected) else {
            return;
        };
        if status.is_going() {
            core.send(Command::Pause(links));
        } else if status.can_start() {
            core.send(Command::Start(links));
        }
    }

    fn remove_selected(&mut self, core: &Core, toasts: &mut Toasts) {
        if let Some(selected) = self.selected {
            self.remove(selected, core, toasts);
        }
    }

    /// Hides the links behind an Undo toast. Running ones are paused meanwhile, so a hidden link
    /// can't finish (and post-process) during the 6 s.
    fn remove(&mut self, selected: Selected, core: &Core, toasts: &mut Toasts) {
        let Some((links, _)) = self.model.targets(selected) else {
            return;
        };
        let title = tr("toast.removed", &[("name", &self.name_of(selected))]);
        self.remove_with_undo(title, links, core, toasts);
    }

    /// Removes every finished link from the list, behind one Undo toast; files stay on disk.
    fn clean_up(&mut self, core: &Core, toasts: &mut Toasts) {
        let links = self.model.finished.clone();
        let title = match links.len() {
            0 => return,
            1 => t("toast.cleaned_one").to_owned(),
            count => tr("toast.cleaned_many", &[("count", &count)]),
        };
        self.remove_with_undo(title, links, core, toasts);
    }

    fn remove_with_undo(
        &mut self,
        title: String,
        links: Vec<LinkId>,
        core: &Core,
        toasts: &mut Toasts,
    ) {
        toasts.removal(title, links.clone());
        let going = self.hide_for_undo(links);
        if !going.is_empty() {
            core.send(Command::Pause(going));
        }
    }

    /// Hides the links and remembers which of them were going; returns those, to be paused.
    fn hide_for_undo(&mut self, links: Vec<LinkId>) -> Vec<LinkId> {
        let going: Vec<LinkId> = self
            .model
            .all_links(Status::is_going)
            .into_iter()
            .filter(|link| links.contains(link))
            .collect();
        self.paused_on_hide.extend(&going);
        self.hide(links);
        going
    }

    /// Asks before "Delete files too" removes anything.
    fn ask_delete_files(&mut self, selected: Selected) {
        if let Some((links, _)) = self.model.targets(selected) {
            self.confirm_delete = Some((selected, links.len()));
        }
    }

    /// The confirmation dialog; Cancel has the focus, so Enter and Esc never delete.
    fn confirm_delete_files(&mut self, ctx: &egui::Context, core: &Core) {
        let Some((selected, count)) = self.confirm_delete else {
            return;
        };
        let p = super::theme::Palette::of(ctx);
        let mut answer = None;
        let modal = Modal::new(egui::Id::unique("delete-files")).show(ctx, |ui| {
            ui.set_width(340.0);
            let title = if count == 1 {
                t("delete.title_one").to_owned()
            } else {
                tr("delete.title_many", &[("count", &count)])
            };
            ui.label(RichText::new(title).font(super::theme::bold(17.0)));
            ui.label(t("delete.no_undo"));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let cancel = ui.button(t("delete.cancel"));
                if ui.memory(|m| m.focused().is_none()) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
                if ui
                    .button(RichText::new(t("delete.delete")).color(p.err))
                    .clicked()
                {
                    answer = Some(true);
                }
            });
        });
        if modal.should_close() {
            answer.get_or_insert(false);
        }
        match answer {
            Some(true) => self.delete_files(selected, core),
            Some(false) => {}
            None => return,
        }
        self.confirm_delete = None;
    }

    /// Removes the links and their finished files at once; no Undo (R14a).
    fn delete_files(&mut self, selected: Selected, core: &Core) {
        let Some((links, _)) = self.model.targets(selected) else {
            return;
        };
        core.send(Command::Remove {
            links: links.clone(),
            delete_files: true,
        });
        self.hide(links);
    }

    fn hide(&mut self, links: Vec<LinkId>) {
        self.hidden.extend(links);
        self.selected = None;
        self.dirty = true;
    }

    fn force_start(&self, selected: Selected, core: &Core) {
        if let Some((links, _)) = self.model.targets(selected) {
            links
                .into_iter()
                .for_each(|link| core.send(Command::ForceStart(link)));
        }
    }

    /// Shows the file in Finder, or the package folder when there is no file yet.
    fn open_folder(&self, selected: Selected, ctx: &egui::Context, toasts: &mut Toasts) {
        let Some((row, link)) = self.model.entry(selected) else {
            return;
        };
        let file = link.and_then(|link| link.final_path.as_deref());
        let folder = &self.model.package(row).folder;
        let args: Vec<OsString> = match file.filter(|path| path.exists()) {
            Some(path) => vec!["-R".into(), path.into()],
            None if folder.is_dir() => vec!["-a".into(), "Finder".into(), folder.into()],
            None => {
                toasts.info(t("folder.cant_open"), t("folder.missing"));
                return;
            }
        };
        reveal(args, ctx.clone(), self.reveal_failures.0.clone());
    }

    /// The URLs of the selection, one per line.
    fn links_text(&self, selected: Selected) -> String {
        let Some((row, link)) = self.model.entry(selected) else {
            return String::new();
        };
        match link {
            Some(link) => link.url.to_string(),
            None => self
                .model
                .shown_links(self.model.package(row))
                .map(|link| link.url.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    fn copy_links(
        &self,
        selected: Selected,
        ctx: &egui::Context,
        clipboard: Option<&ClipboardWatcher>,
    ) {
        let text = self.links_text(selected);
        if let Some(watcher) = clipboard {
            watcher.mark_own_write(&text);
        }
        ctx.copy_text(text);
    }

    fn name_of(&self, selected: Selected) -> String {
        self.model
            .rows
            .iter()
            .find(|&&row| self.model.selected_of(row) == selected)
            .map(|&row| match row {
                Row::Package(package) => self
                    .model
                    .package(&self.model.packages[package])
                    .name
                    .clone(),
                Row::Link { package, link } => self.model.link(package, link).file_name.clone(),
            })
            .unwrap_or_default()
    }

    fn start_or_pause_all(&self, core: &Core) {
        let running = self.model.all_links(Status::is_going);
        if running.is_empty() {
            core.send(Command::Start(
                self.model.all_links(|s| s == Status::Paused),
            ));
        } else {
            core.send(Command::Pause(running));
        }
    }
}

/// What the page may do besides drawing: keyboard shortcuts (off while a dialog is open) and the
/// clipboard watcher to tell about copied links.
#[derive(Clone, Copy)]
pub struct Actions<'a> {
    pub keys: bool,
    pub clipboard: Option<&'a ClipboardWatcher>,
}

/// Runs `open` on a thread (it can take a while) and sends back why it failed.
/// shortcut: macOS `open` only (MVP, Q15); use the platform's file manager when Windows/Linux follow.
fn reveal(args: Vec<OsString>, ctx: egui::Context, failures: Sender<String>) {
    std::thread::spawn(move || {
        let failure = match std::process::Command::new("open").args(&args).status() {
            Ok(status) if status.success() => return,
            Ok(status) => tr("folder.open_failed", &[("status", &status)]),
            Err(error) => error.to_string(),
        };
        // The receiver lives as long as the app; a send after quit has nobody to tell.
        let _ = failures.send(failure);
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    use rd_core::LinkStatus;

    use super::model::tests::{link, package, snapshot};
    use super::*;

    fn view_of(links: Vec<crate::core::LinkView>) -> DownloadsView {
        let mut view = DownloadsView::new();
        view.refresh(Arc::new(snapshot(vec![package(1, "a", links)])));
        view
    }

    #[test]
    fn undo_resumes_only_the_links_that_were_going_when_hidden() {
        let mut view = view_of(vec![
            link(1, LinkStatus::Paused, 0, Some(5)),
            link(2, LinkStatus::Running, 1, Some(5)),
        ]);
        let links = vec![LinkId(1), LinkId(2)];
        assert_eq!(view.hide_for_undo(links.clone()), vec![LinkId(2)]);
        assert_eq!(view.unhide(&links), vec![LinkId(2)]);
    }

    #[test]
    fn undo_after_the_link_left_the_snapshot_resumes_nothing() {
        let mut view = view_of(vec![link(1, LinkStatus::Running, 1, Some(5))]);
        assert_eq!(view.hide_for_undo(vec![LinkId(1)]), vec![LinkId(1)]);
        view.refresh(Arc::new(snapshot(Vec::new())));
        assert!(view.unhide(&[LinkId(1)]).is_empty());
    }
}
