//! View model of the Add links page: pending packages as cards, the variant choice and which actions
//! are possible. Pure, so it is tested without a window.

use std::path::PathBuf;

use rd_core::{LinkId, LinkStatus, PackageId, PackageList, Variant};
use url::Url;

use crate::core::{LinkView, PackageView, Snapshot};
use crate::ui::i18n::{t, tr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Video,
    Audio,
}

#[derive(Debug, Default, PartialEq)]
pub struct Model {
    pub packages: Vec<Group>,
    /// URLs the Core is still resolving.
    pub checking: Vec<Url>,
    /// What Start / Add paused send: packages with at least one downloadable link.
    pub startable: Vec<PackageId>,
    /// Downloadable links on the page.
    pub files: usize,
    /// Sum of the chosen variants; `None` while any of their sizes is unknown.
    pub size: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct Group {
    pub id: PackageId,
    pub name: String,
    pub folder: PathBuf,
    pub cards: Vec<Card>,
}

#[derive(Debug, PartialEq)]
pub enum Card {
    Media(MediaCard),
    Broken(BrokenCard),
}

impl Card {
    pub fn link(&self) -> LinkId {
        match self {
            Self::Media(card) => card.link,
            Self::Broken(card) => card.link,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct MediaCard {
    pub link: LinkId,
    pub title: String,
    pub host: String,
    pub file_name: String,
    pub mode: Mode,
    /// Best video and best audio-only variant; the Video / Audio only switch shows when both exist.
    pub best_video: Option<usize>,
    pub best_audio: Option<usize>,
    /// The variants of the current mode, best first.
    pub choices: Vec<Choice>,
}

#[derive(Debug, PartialEq)]
pub struct Choice {
    pub index: usize,
    pub label: String,
    /// Codecs and bitrate, e.g. "avc1, mp4a · 6.1 Mbit/s".
    pub detail: String,
    /// Exact or estimated (bitrate × duration).
    pub size: Option<u64>,
    pub selected: bool,
    /// "Highest available" on the first variant.
    pub tag: Option<&'static str>,
}

#[derive(Debug, PartialEq)]
pub struct BrokenCard {
    pub link: LinkId,
    pub url: Url,
    pub problem: Problem,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Problem {
    Offline,
    Drm,
    Unsupported,
    /// A found link into this machine or the LAN, not checked (SSRF guard, Q-313).
    LocalAddress,
    Network(String),
    Other(String),
}

impl Problem {
    fn of(status: &LinkStatus) -> Self {
        match status {
            LinkStatus::Offline => Self::Offline,
            LinkStatus::Drm => Self::Drm,
            LinkStatus::Failed { reason } if reason == "unsupported" => Self::Unsupported,
            LinkStatus::Failed { reason } if reason == "blocked: local address" => {
                Self::LocalAddress
            }
            LinkStatus::Failed { reason } if reason.starts_with("network error") => {
                Self::Network(reason.clone())
            }
            LinkStatus::Failed { reason } => Self::Other(reason.clone()),
            other => Self::Other(format!("{other:?}")),
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Offline => t("problem.offline"),
            Self::Drm => t("problem.drm"),
            Self::Unsupported => t("problem.unsupported"),
            Self::LocalAddress => t("problem.local_address"),
            Self::Network(_) => t("problem.network"),
            Self::Other(_) => t("problem.other"),
        }
    }

    pub fn hint(&self) -> String {
        match self {
            Self::Offline => t("problem.offline_hint").to_owned(),
            Self::Drm => t("problem.drm_hint").to_owned(),
            Self::Unsupported => t("problem.unsupported_hint").to_owned(),
            Self::LocalAddress => t("problem.local_address_hint").to_owned(),
            Self::Network(reason) => tr("problem.network_hint", &[("reason", reason)]),
            Self::Other(reason) => tr("problem.other_hint", &[("reason", reason)]),
        }
    }

    /// The card's button: both resolve the link again ([`Command::Recheck`](crate::core::Command));
    /// only "Allow anyway" lifts the restriction of a found link. Checking again can't help against DRM.
    pub fn action(&self) -> Option<&'static str> {
        match self {
            Self::Drm => None,
            Self::LocalAddress => Some(t("card.allow_anyway")),
            _ => Some(t("card.check_again")),
        }
    }
}

/// Downloadable links on the Add links page (rail badge).
pub fn pending_files(snapshot: &Snapshot) -> usize {
    pending(snapshot)
        .flat_map(|package| &package.links)
        .filter(|link| link.startable)
        .count()
}

impl Model {
    pub fn build(snapshot: &Snapshot) -> Self {
        let mut model = Self {
            checking: snapshot.resolving.clone(),
            size: Some(0),
            ..Self::default()
        };
        for package in pending(snapshot) {
            let cards: Vec<Card> = package.links.iter().map(card).collect();
            let mut startable = false;
            for card in &cards {
                if let Card::Media(media) = card {
                    startable = true;
                    model.files += 1;
                    let chosen = media.choices.iter().find(|choice| choice.selected);
                    model.size = model
                        .size
                        .zip(chosen.and_then(|c| c.size))
                        .map(|(a, b)| a + b);
                }
            }
            if startable {
                model.startable.push(package.id);
            }
            model.packages.push(Group {
                id: package.id,
                name: package.name.clone(),
                folder: package.folder.clone(),
                cards,
            });
        }
        if model.files == 0 {
            model.size = None;
        }
        model
    }

    pub fn links(&self) -> Vec<LinkId> {
        self.packages
            .iter()
            .flat_map(|package| &package.cards)
            .map(Card::link)
            .collect()
    }
}

fn pending(snapshot: &Snapshot) -> impl Iterator<Item = &PackageView> {
    snapshot
        .packages
        .iter()
        .filter(|package| package.list == PackageList::AddLinks)
}

fn card(link: &LinkView) -> Card {
    if !link.startable || link.variants.is_empty() {
        return Card::Broken(BrokenCard {
            link: link.id,
            url: link.url.clone(),
            problem: Problem::of(&link.status),
        });
    }
    let mode = mode_of(&link.variants[link.selected.min(link.variants.len() - 1)]);
    let choices = link
        .variants
        .iter()
        .enumerate()
        .filter(|(_, variant)| mode_of(variant) == mode)
        .map(|(index, variant)| Choice {
            index,
            label: variant.label.clone(),
            detail: detail(variant),
            size: variant.size,
            selected: index == link.selected,
            tag: (index == 0).then(|| t("add.highest")),
        })
        .collect();
    let best = |wanted: Mode| link.variants.iter().position(|v| mode_of(v) == wanted);
    Card::Media(MediaCard {
        link: link.id,
        title: link.title.clone(),
        host: link.url.host_str().unwrap_or_default().to_owned(),
        file_name: link.file_name.clone(),
        mode,
        best_video: best(Mode::Video),
        best_audio: best(Mode::Audio),
        choices,
    })
}

fn mode_of(variant: &Variant) -> Mode {
    if variant.audio_only {
        Mode::Audio
    } else {
        Mode::Video
    }
}

fn detail(variant: &Variant) -> String {
    let bitrate = variant.bitrate.map(|bits| match bits {
        1_000_000.. => format!("{:.1} Mbit/s", bits as f64 / 1e6),
        _ => format!("{} kbit/s", bits / 1000),
    });
    let codecs = variant
        .codecs
        .as_ref()
        .map(|codecs| codecs.replace(',', ", "));
    [codecs, bitrate]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
