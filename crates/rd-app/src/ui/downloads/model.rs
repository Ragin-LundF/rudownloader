//! View model of the Downloads page: package states, filter counts and the flat row list the virtual
//! table draws. Pure, so it is tested without a window.

use std::collections::HashSet;
use std::sync::Arc;

use rd_core::{LinkId, LinkStatus, PackageId, PackageList};
use rd_ytdlp::CheckProblem;

use crate::core::{LinkView, PackageView, Snapshot};
use crate::ui::accounts::model::problem_key;
use crate::ui::i18n::{t, tr};

/// Display status. The order is the priority for a package: its status is the first one any of its
/// links has, so a package is "Finished" only when every link is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Downloading,
    Failed,
    Offline,
    /// Failed while being checked: never downloads, only remove and re-add helps.
    Unreadable,
    /// Offline already while being checked: like `Unreadable`, but labelled as offline.
    OfflineAtCheck,
    Queued,
    Paused,
    Ready,
    Drm,
    Unknown,
    Finished,
}

impl Status {
    pub fn of(link: &LinkView) -> Self {
        match &link.status {
            LinkStatus::Failed { .. } if !link.startable => Self::Unreadable,
            LinkStatus::Offline if !link.startable => Self::OfflineAtCheck,
            LinkStatus::Running => Self::Downloading,
            LinkStatus::Failed { .. } => Self::Failed,
            LinkStatus::Offline => Self::Offline,
            LinkStatus::Queued => Self::Queued,
            LinkStatus::Paused => Self::Paused,
            LinkStatus::Online => Self::Ready,
            LinkStatus::Drm => Self::Drm,
            LinkStatus::Unknown => Self::Unknown,
            LinkStatus::Finished => Self::Finished,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Downloading => t("status.downloading"),
            Self::Failed => t("status.failed"),
            Self::Offline | Self::OfflineAtCheck => t("status.offline"),
            Self::Unreadable => t("status.unreadable"),
            Self::Queued => t("status.queued"),
            Self::Paused => t("status.paused"),
            Self::Ready => t("status.ready"),
            Self::Drm => t("status.drm"),
            Self::Unknown => t("status.unknown"),
            Self::Finished => t("status.finished"),
        }
    }

    pub fn needs_you(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Offline | Self::Unreadable | Self::OfflineAtCheck
        )
    }

    /// Never downloads: only remove and re-add helps.
    pub fn is_dead(self) -> bool {
        matches!(self, Self::Unreadable | Self::OfflineAtCheck)
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Downloading | Self::Queued | Self::Paused)
    }

    /// Running or waiting for a slot: Space pauses it.
    pub fn is_going(self) -> bool {
        matches!(self, Self::Downloading | Self::Queued)
    }

    /// Space (or Retry) starts it again.
    pub fn can_start(self) -> bool {
        matches!(self, Self::Paused | Self::Failed | Self::Offline)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Active,
    NeedsYou,
    Finished,
}

impl Filter {
    pub const ALL: [Filter; 4] = [Self::All, Self::Active, Self::NeedsYou, Self::Finished];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => t("filter.all"),
            Self::Active => t("filter.active"),
            Self::NeedsYou => t("filter.needs_you"),
            Self::Finished => t("filter.finished"),
        }
    }

    fn matches(self, status: Status) -> bool {
        match self {
            Self::All => true,
            Self::Active => status.is_active(),
            Self::NeedsYou => status.needs_you(),
            Self::Finished => status == Status::Finished,
        }
    }
}

/// A Downloads package without the links the user just removed (they wait for the Undo toast).
#[derive(Debug, Clone, PartialEq)]
pub struct PackageRow {
    /// Index into `Snapshot::packages`.
    pub index: usize,
    pub status: Status,
    pub downloaded: u64,
    /// `None` while any link's size is unknown.
    pub total: Option<u64>,
    pub speed: u64,
    pub links: usize,
}

impl PackageRow {
    pub fn remaining(&self) -> u64 {
        self.total
            .map_or(0, |total| total.saturating_sub(self.downloaded))
    }

    pub fn fraction(&self) -> f32 {
        fraction(self.status, self.downloaded, self.total)
    }
}

pub fn fraction(status: Status, downloaded: u64, total: Option<u64>) -> f32 {
    match total {
        _ if status == Status::Finished => 1.0,
        Some(total) if total > 0 => (downloaded as f64 / total as f64).min(1.0) as f32,
        _ => 0.0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// Index into `Model::packages`.
    Package(usize),
    Link {
        package: usize,
        link: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Selected {
    Package(PackageId),
    Link(LinkId),
}

/// What the view shows; rebuilt only when the snapshot or a view input changes.
#[derive(Debug, Default)]
pub struct Model {
    pub snapshot: Arc<Snapshot>,
    /// Links behind a removal toast: left out of every row, count and target.
    pub hidden: HashSet<LinkId>,
    /// Every Downloads package, unfiltered (counts and header summary come from here).
    pub packages: Vec<PackageRow>,
    pub rows: Vec<Row>,
    pub counts: [usize; 4],
    /// The links "Clean up" removes: those of packages whose shown links all finished and whose
    /// post-processing is done. A partly finished package keeps its links for its later extraction.
    pub finished: Vec<LinkId>,
    pub downloading: usize,
    pub left: u64,
}

pub struct Inputs<'a> {
    pub hidden: &'a HashSet<LinkId>,
    pub expanded: &'a HashSet<PackageId>,
    pub filter: Filter,
    /// Lower case.
    pub query: &'a str,
}

impl Model {
    pub fn build(snapshot: Arc<Snapshot>, inputs: &Inputs<'_>) -> Self {
        let packages: Vec<PackageRow> = snapshot
            .packages
            .iter()
            .enumerate()
            .filter(|(_, package)| package.list == PackageList::Downloads)
            .filter_map(|(index, package)| summarize(index, package, inputs.hidden))
            .collect();
        let mut model = Self {
            counts: Filter::ALL
                .map(|filter| packages.iter().filter(|p| filter.matches(p.status)).count()),
            downloading: packages
                .iter()
                .filter(|p| p.status == Status::Downloading)
                .count(),
            left: packages
                .iter()
                .filter(|p| p.status.is_active())
                .map(PackageRow::remaining)
                .sum(),
            rows: Vec::new(),
            finished: Vec::new(),
            packages,
            snapshot,
            hidden: inputs.hidden.clone(),
        };
        model.rows = model.visible_rows(inputs);
        model.finished = model.cleanable_links();
        model
    }

    fn visible_rows(&self, inputs: &Inputs<'_>) -> Vec<Row> {
        let mut rows = Vec::with_capacity(self.packages.len());
        for (index, row) in self.packages.iter().enumerate() {
            let package = &self.snapshot.packages[row.index];
            if !inputs.filter.matches(row.status) || !matches_query(package, inputs.query) {
                continue;
            }
            rows.push(Row::Package(index));
            if inputs.expanded.contains(&package.id) {
                rows.extend(
                    package
                        .links
                        .iter()
                        .enumerate()
                        .filter(|(_, link)| !inputs.hidden.contains(&link.id))
                        .map(|(link, _)| Row::Link {
                            package: index,
                            link,
                        }),
                );
            }
        }
        rows
    }

    pub fn package(&self, row: &PackageRow) -> &PackageView {
        &self.snapshot.packages[row.index]
    }

    pub fn link(&self, package: usize, link: usize) -> &LinkView {
        &self.package(&self.packages[package]).links[link]
    }

    pub fn selected_of(&self, row: Row) -> Selected {
        match row {
            Row::Package(package) => Selected::Package(self.package(&self.packages[package]).id),
            Row::Link { package, link } => Selected::Link(self.link(package, link).id),
        }
    }

    pub fn position(&self, selected: Selected) -> Option<usize> {
        self.rows
            .iter()
            .position(|&row| self.selected_of(row) == selected)
    }

    /// `selected` if it is still a visible row, else `None` (filtered out, collapsed or removed).
    pub fn visible(&self, selected: Option<Selected>) -> Option<Selected> {
        selected.filter(|&selected| self.position(selected).is_some())
    }

    /// The package of a selection and, for a link, the link (hidden links aside).
    pub fn entry(&self, selected: Selected) -> Option<(&PackageRow, Option<&LinkView>)> {
        self.packages.iter().find_map(|row| {
            let package = self.package(row);
            match selected {
                Selected::Package(id) => (id == package.id).then_some((row, None)),
                Selected::Link(id) => self
                    .shown_links(package)
                    .find(|link| link.id == id)
                    .map(|link| (row, Some(link))),
            }
        })
    }

    /// The links a selection stands for (a package: all its shown links) and their combined status.
    pub fn targets(&self, selected: Selected) -> Option<(Vec<LinkId>, Status)> {
        match self.entry(selected)? {
            (_, Some(link)) => Some((vec![link.id], Status::of(link))),
            (row, None) => {
                let links = self.shown_links(self.package(row)).map(|link| link.id);
                Some((links.collect(), row.status))
            }
        }
    }

    fn cleanable_links(&self) -> Vec<LinkId> {
        self.packages
            .iter()
            .filter(|row| row.status == Status::Finished)
            .map(|row| self.package(row))
            .filter(|package| package.post_processed)
            .flat_map(|package| self.shown_links(package))
            .map(|link| link.id)
            .collect()
    }

    pub fn all_links(&self, wanted: impl Fn(Status) -> bool) -> Vec<LinkId> {
        self.packages
            .iter()
            .flat_map(|row| self.shown_links(self.package(row)))
            .filter(|link| wanted(Status::of(link)))
            .map(|link| link.id)
            .collect()
    }

    pub fn shown_links<'a>(
        &'a self,
        package: &'a PackageView,
    ) -> impl Iterator<Item = &'a LinkView> {
        package
            .links
            .iter()
            .filter(|link| !self.hidden.contains(&link.id))
    }

    /// Window title with the total progress of the active downloads (R23).
    pub fn title(&self, app: &str) -> String {
        let active: Vec<&PackageRow> = self
            .packages
            .iter()
            .filter(|row| row.status.is_active())
            .collect();
        if active.is_empty() {
            return app.to_owned();
        }
        let total: Option<u64> = active.iter().map(|row| row.total).sum();
        let downloaded: u64 = active.iter().map(|row| row.downloaded).sum();
        let count = active.len();
        match total {
            Some(total) if total > 0 => {
                let percent = (downloaded as f64 / total as f64 * 100.0)
                    .floor()
                    .min(100.0);
                tr(
                    "title.progress",
                    &[("app", &app), ("percent", &percent), ("count", &count)],
                )
            }
            _ => tr("title.active", &[("app", &app), ("count", &count)]),
        }
    }
}

fn summarize(index: usize, package: &PackageView, hidden: &HashSet<LinkId>) -> Option<PackageRow> {
    let mut row = PackageRow {
        index,
        status: Status::Finished,
        downloaded: 0,
        total: Some(0),
        speed: 0,
        links: 0,
    };
    for link in package
        .links
        .iter()
        .filter(|link| !hidden.contains(&link.id))
    {
        row.status = row.status.min(Status::of(link));
        row.downloaded += link.downloaded;
        row.total = row.total.zip(link.total).map(|(sum, size)| sum + size);
        row.speed += link.speed;
        row.links += 1;
    }
    (row.links > 0).then_some(row)
}

/// The login note of a yt-dlp link and whether it is a problem (04 R8, R15): a failed account wins
/// over "via account", which shows only while the link runs. A failed link shows its plain error
/// instead: it was not downloaded.
pub fn account_note(link: &LinkView) -> Option<(String, bool)> {
    if let Some(problem) = link.login_failed
        && !matches!(link.status, LinkStatus::Failed { .. })
    {
        let reason = t(problem_key(CheckProblem::Cookies(problem)));
        return Some((tr("link.login_failed", &[("reason", &reason)]), true));
    }
    let via = link.via_account.is_some() && Status::of(link).is_going();
    via.then(|| (t("link.via_account").to_owned(), false))
}

fn matches_query(package: &PackageView, query: &str) -> bool {
    let has = |text: &str| text.to_lowercase().contains(query);
    query.is_empty()
        || has(&package.name)
        || package.links.iter().any(|link| {
            has(&link.file_name) || link.url.host_str().is_some_and(|host| host.contains(query))
        })
}

#[cfg(test)]
#[path = "model_tests.rs"]
pub(super) mod tests;
