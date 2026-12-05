//! Bottom-right toasts. A removal toast holds the links back: Remove is sent only when it expires,
//! Undo just shows them again (R14a, UI-Q8), so the Core needs no re-add.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Area, Frame, Margin, Order, RichText};
use rd_core::LinkId;

use super::i18n::{t, tr};
use super::theme::{Palette, semibold};

const SHOWN_FOR: Duration = Duration::from_secs(6);
/// URLs listed in a toast; the rest is counted.
const URLS_SHOWN: usize = 3;

struct Toast {
    title: String,
    text: String,
    removal: Option<Vec<LinkId>>,
    /// Text an "Add" button sends to the Add links page (clipboard suggestion).
    add: Option<String>,
    until: Instant,
}

pub enum Outcome {
    /// The user's removal stands: send `Command::Remove`.
    Remove(Vec<LinkId>),
    Undo(Vec<LinkId>),
    /// The user accepted a clipboard suggestion: add this text.
    Add(String),
}

/// The first few URLs, then "+N more", so a long paste doesn't fill the screen.
pub fn url_list(urls: &[url::Url]) -> String {
    let shown: Vec<&str> = urls.iter().take(URLS_SHOWN).map(url::Url::as_str).collect();
    match urls.len().saturating_sub(URLS_SHOWN) {
        0 => shown.join("  "),
        more => tr(
            "toast.more",
            &[("urls", &shown.join("  ")), ("count", &more)],
        ),
    }
}

#[derive(Default)]
pub struct Toasts {
    list: Vec<Toast>,
}

impl Toasts {
    pub fn info(&mut self, title: impl Into<String>, text: impl Into<String>) {
        self.push(title.into(), text.into(), None, None);
    }

    /// "Link copied: add it?" with an Add button (UI-Q2: suggested, never added by itself).
    pub fn suggestion(&mut self, urls: &[url::Url]) {
        let text = urls.iter().map(url::Url::as_str).collect::<Vec<_>>();
        let title = match urls.len() {
            1 => t("toast.copied_one").to_owned(),
            count => tr("toast.copied_many", &[("count", &count)]),
        };
        self.push(title, url_list(urls), None, Some(text.join("\n")));
    }

    pub fn removal(&mut self, name: &str, links: Vec<LinkId>) {
        let title = tr("toast.removed", &[("name", &name)]);
        self.push(title, t("toast.files_kept").to_owned(), Some(links), None);
    }

    fn push(
        &mut self,
        title: String,
        text: String,
        removal: Option<Vec<LinkId>>,
        add: Option<String>,
    ) {
        let until = Instant::now() + SHOWN_FOR;
        self.list.push(Toast {
            title,
            text,
            removal,
            add,
            until,
        });
    }

    /// Removals still waiting for their toast to expire; sent on exit so they are not lost.
    pub fn take_pending(&mut self) -> Vec<LinkId> {
        self.list
            .drain(..)
            .filter_map(|toast| toast.removal)
            .flatten()
            .collect()
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Vec<Outcome> {
        let now = Instant::now();
        let mut outcomes = Vec::new();
        self.list.retain_mut(|toast| {
            let expired = toast.until <= now;
            if expired && let Some(links) = toast.removal.take() {
                outcomes.push(Outcome::Remove(links));
            }
            !expired
        });
        let Some(next) = self.list.iter().map(|toast| toast.until).min() else {
            return outcomes;
        };
        // Wake up for the next expiry only; no frames in between.
        ctx.request_repaint_after(next - now);
        let p = Palette::of(ctx);
        Area::new(egui::Id::unique("toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, egui::vec2(-24.0, -24.0))
            .show(ctx, |ui| {
                let mut undone = None;
                let mut added = None;
                for (index, toast) in self.list.iter().enumerate() {
                    Frame::popup(ui.style())
                        .inner_margin(Margin::symmetric(14, 12))
                        .corner_radius(14)
                        .fill(p.surface)
                        .show(ui, |ui| {
                            ui.set_max_width(420.0);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&toast.title).font(semibold(13.0)));
                                    ui.label(RichText::new(&toast.text).size(13.0).color(p.text2));
                                });
                                if toast.removal.is_some() && ui.button(t("toast.undo")).clicked() {
                                    undone = Some(index);
                                }
                                if toast.add.is_some() && ui.button(t("toast.add")).clicked() {
                                    added = Some(index);
                                }
                            });
                        });
                }
                if let Some(index) = undone
                    && let Some(links) = self.list.remove(index).removal
                {
                    outcomes.push(Outcome::Undo(links));
                }
                if let Some(index) = added
                    && let Some(text) = self.list.remove(index).add
                {
                    outcomes.push(Outcome::Add(text));
                }
            });
        outcomes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_list_shows_three_urls_then_counts_the_rest() {
        let urls: Vec<url::Url> = (1..=5)
            .map(|i| format!("https://a.example/{i}").parse().unwrap())
            .collect();

        assert_eq!(
            url_list(&urls[..3]),
            "https://a.example/1  https://a.example/2  https://a.example/3"
        );
        assert_eq!(
            url_list(&urls),
            "https://a.example/1  https://a.example/2  https://a.example/3  +2 more"
        );
    }
}
