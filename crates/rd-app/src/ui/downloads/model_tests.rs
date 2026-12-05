use std::path::PathBuf;
use std::time::Instant;

use super::*;

pub(in crate::ui::downloads) fn link(
    id: i64,
    status: LinkStatus,
    downloaded: u64,
    total: Option<u64>,
) -> LinkView {
    LinkView {
        id: LinkId(id),
        url: format!("https://files.example.org/{id}.bin")
            .parse()
            .unwrap(),
        title: format!("file-{id}"),
        file_name: format!("file-{id}.bin"),
        variants: Vec::new(),
        selected: 0,
        status,
        downloaded,
        total,
        speed: 0,
        final_path: None,
        startable: true,
        via_account: None,
        login_failed: None,
    }
}

pub(in crate::ui::downloads) fn package(id: i64, name: &str, links: Vec<LinkView>) -> PackageView {
    PackageView {
        id: PackageId(id),
        name: name.to_owned(),
        folder: PathBuf::from("/tmp/downloads"),
        list: PackageList::Downloads,
        post_processed: false,
        links,
    }
}

fn build(snapshot: Snapshot, filter: Filter, query: &str, expanded: &[i64]) -> Model {
    let expanded = expanded.iter().map(|&id| PackageId(id)).collect();
    let inputs = Inputs {
        hidden: &HashSet::new(),
        expanded: &expanded,
        filter,
        query,
    };
    Model::build(Arc::new(snapshot), &inputs)
}

pub(in crate::ui::downloads) fn snapshot(packages: Vec<PackageView>) -> Snapshot {
    Snapshot {
        packages,
        ..Snapshot::default()
    }
}

fn failed() -> LinkStatus {
    LinkStatus::Failed {
        reason: "404".to_owned(),
    }
}

#[test]
fn package_status_is_the_most_urgent_link_status() {
    let model = build(
        snapshot(vec![
            package(
                1,
                "a",
                vec![
                    link(1, LinkStatus::Finished, 5, Some(5)),
                    link(2, LinkStatus::Paused, 0, Some(5)),
                ],
            ),
            package(
                2,
                "b",
                vec![
                    link(3, LinkStatus::Queued, 0, None),
                    link(4, failed(), 0, None),
                ],
            ),
            package(3, "c", vec![link(5, LinkStatus::Finished, 5, Some(5))]),
            package(
                4,
                "d",
                vec![
                    link(6, LinkStatus::Running, 1, Some(5)),
                    link(7, failed(), 0, None),
                ],
            ),
        ]),
        Filter::All,
        "",
        &[],
    );
    let statuses: Vec<Status> = model.packages.iter().map(|p| p.status).collect();
    assert_eq!(
        statuses,
        [
            Status::Paused,
            Status::Failed,
            Status::Finished,
            Status::Downloading
        ]
    );
}

#[test]
fn counts_cover_all_packages_while_rows_follow_the_filter() {
    let model = build(
        snapshot(vec![
            package(1, "a", vec![link(1, LinkStatus::Running, 1, Some(10))]),
            package(2, "b", vec![link(2, failed(), 0, None)]),
            package(3, "c", vec![link(3, LinkStatus::Offline, 0, None)]),
            package(4, "d", vec![link(4, LinkStatus::Finished, 5, Some(5))]),
            package(5, "e", vec![link(5, LinkStatus::Paused, 4, Some(10))]),
        ]),
        Filter::NeedsYou,
        "",
        &[],
    );
    assert_eq!(model.counts, [5, 2, 2, 1]);
    assert_eq!(model.rows, [Row::Package(1), Row::Package(2)]);
    assert_eq!(model.downloading, 1);
    assert_eq!(model.left, 9 + 6);
}

#[test]
fn add_links_packages_and_hidden_links_are_left_out() {
    let mut pending = package(1, "pending", vec![link(1, LinkStatus::Online, 0, None)]);
    pending.list = PackageList::AddLinks;
    let snapshot = Arc::new(snapshot(vec![
        pending,
        package(
            2,
            "half removed",
            vec![
                link(2, LinkStatus::Paused, 0, Some(10)),
                link(3, LinkStatus::Running, 3, Some(10)),
            ],
        ),
        package(3, "removed", vec![link(4, LinkStatus::Paused, 0, None)]),
    ]));
    let hidden = HashSet::from([LinkId(3), LinkId(4)]);
    let expanded = HashSet::from([PackageId(2)]);
    let inputs = Inputs {
        hidden: &hidden,
        expanded: &expanded,
        filter: Filter::All,
        query: "",
    };
    let model = Model::build(snapshot, &inputs);
    assert_eq!(model.packages.len(), 1);
    assert_eq!(model.packages[0].status, Status::Paused);
    assert_eq!(model.packages[0].total, Some(10));
    assert_eq!(
        model.rows,
        [
            Row::Package(0),
            Row::Link {
                package: 0,
                link: 0
            }
        ]
    );
}

#[test]
fn query_matches_package_name_file_name_or_host_ignoring_case() {
    let packages = vec![
        package(
            1,
            "Holiday Photos",
            vec![link(1, LinkStatus::Paused, 0, None)],
        ),
        package(2, "misc", vec![link(2, LinkStatus::Paused, 0, None)]),
    ];
    let by_name = build(snapshot(packages.clone()), Filter::All, "photos", &[]);
    assert_eq!(by_name.rows, [Row::Package(0)]);
    let by_file = build(snapshot(packages.clone()), Filter::All, "file-2", &[]);
    assert_eq!(by_file.rows, [Row::Package(1)]);
    let by_host = build(snapshot(packages), Filter::All, "example.org", &[]);
    assert_eq!(by_host.rows.len(), 2);
}

#[test]
fn unknown_sizes_make_the_total_unknown_and_finished_bars_full() {
    let row = &build(
        snapshot(vec![package(
            1,
            "a",
            vec![
                link(1, LinkStatus::Running, 3, Some(10)),
                link(2, LinkStatus::Queued, 0, None),
            ],
        )]),
        Filter::All,
        "",
        &[],
    )
    .packages[0];
    assert_eq!(row.total, None);
    assert_eq!(row.fraction(), 0.0);
    assert_eq!(fraction(Status::Finished, 0, None), 1.0);
    assert_eq!(fraction(Status::Downloading, 5, Some(10)), 0.5);
}

#[test]
fn targets_of_a_package_are_its_links() {
    let model = build(
        snapshot(vec![package(
            1,
            "a",
            vec![
                link(1, LinkStatus::Running, 0, None),
                link(2, LinkStatus::Paused, 0, None),
            ],
        )]),
        Filter::All,
        "",
        &[1],
    );
    assert_eq!(
        model.targets(Selected::Package(PackageId(1))),
        Some((vec![LinkId(1), LinkId(2)], Status::Downloading))
    );
    assert_eq!(
        model.targets(Selected::Link(LinkId(2))),
        Some((vec![LinkId(2)], Status::Paused))
    );
    assert_eq!(model.position(Selected::Link(LinkId(2))), Some(2));
}

/// NFR: 10,000 rows. Prints the rebuild time; the bound is loose so debug builds pass too.
#[test]
fn stress_10_000_links_rebuild_fast() {
    let packages: Vec<PackageView> = (0..1_000)
        .map(|p| {
            let links = (0..10)
                .map(|l| link(p * 10 + l, LinkStatus::Paused, 1_000, Some(10_000)))
                .collect();
            package(p, &format!("Package {p}"), links)
        })
        .collect();
    let expanded: Vec<i64> = (0..1_000).collect();
    let snapshot = snapshot(packages);
    let start = Instant::now();
    let model = build(snapshot.clone(), Filter::All, "", &expanded);
    let plain = start.elapsed();
    let start = Instant::now();
    let searched = build(snapshot, Filter::Active, "file-99", &expanded);
    let search = start.elapsed();
    println!("10k links: rebuild {plain:?}, with search {search:?}");
    assert_eq!(model.rows.len(), 11_000);
    assert!(!searched.rows.is_empty());
    assert!(plain.as_millis() < 500 && search.as_millis() < 500);
}

#[test]
fn links_that_failed_while_checked_cannot_be_retried() {
    let mut unreadable = link(1, failed(), 0, None);
    unreadable.startable = false;
    let status = Status::of(&unreadable);
    assert_eq!(status, Status::Unreadable);
    assert!(status.needs_you() && !status.can_start());
    assert!(Status::of(&link(2, failed(), 0, None)).can_start());
}

#[test]
fn links_offline_at_check_say_offline_but_cannot_be_retried() {
    let mut gone = link(1, LinkStatus::Offline, 0, None);
    gone.startable = false;
    let status = Status::of(&gone);
    assert_eq!(status.label(), "File offline");
    assert!(status.needs_you() && !status.can_start());
    assert!(Status::of(&link(2, LinkStatus::Offline, 0, None)).can_start());
}

fn build_hiding(snapshot: Snapshot, hidden: &[i64]) -> Model {
    let hidden = hidden.iter().map(|&id| LinkId(id)).collect();
    let inputs = Inputs {
        hidden: &hidden,
        expanded: &HashSet::new(),
        filter: Filter::All,
        query: "",
    };
    Model::build(Arc::new(snapshot), &inputs)
}

#[test]
fn links_behind_the_undo_toast_are_no_targets() {
    let model = build_hiding(
        snapshot(vec![package(
            1,
            "a",
            vec![
                link(1, LinkStatus::Paused, 0, Some(5)),
                link(2, LinkStatus::Paused, 0, Some(5)),
            ],
        )]),
        &[2],
    );
    let (links, _) = model.targets(Selected::Package(PackageId(1))).unwrap();
    assert_eq!(links, vec![LinkId(1)]);
    assert_eq!(model.targets(Selected::Link(LinkId(2))), None);
    assert_eq!(model.all_links(|s| s == Status::Paused), vec![LinkId(1)]);
}

#[test]
fn selection_is_dropped_once_its_row_is_gone() {
    let packages = || {
        vec![
            package(1, "a", vec![link(1, LinkStatus::Finished, 5, Some(5))]),
            package(2, "b", vec![link(2, LinkStatus::Paused, 0, Some(5))]),
        ]
    };
    let a = Some(Selected::Package(PackageId(1)));
    let all = build(snapshot(packages()), Filter::All, "", &[]);
    assert_eq!(all.visible(a), a);
    let active = build(snapshot(packages()), Filter::Active, "", &[]);
    assert_eq!(active.visible(a), None);
    let removed = build_hiding(snapshot(packages()), &[1]);
    assert_eq!(removed.visible(a), None);
    let link_in_collapsed = Some(Selected::Link(LinkId(2)));
    assert_eq!(all.visible(link_in_collapsed), None);
}

#[test]
fn title_shows_progress_of_active_downloads() {
    let idle = build(
        snapshot(vec![package(
            1,
            "a",
            vec![link(1, LinkStatus::Finished, 5, Some(5))],
        )]),
        Filter::All,
        "",
        &[],
    );
    assert_eq!(idle.title("RD"), "RD");
    let busy = build(
        snapshot(vec![
            package(1, "a", vec![link(1, LinkStatus::Finished, 50, Some(50))]),
            package(2, "b", vec![link(2, LinkStatus::Running, 30, Some(100))]),
            package(3, "c", vec![link(3, LinkStatus::Paused, 15, Some(100))]),
        ]),
        Filter::All,
        "",
        &[],
    );
    assert_eq!(busy.title("RD"), "RD — 22 % · 2 active");
    let unknown = build(
        snapshot(vec![package(
            1,
            "a",
            vec![link(1, LinkStatus::Queued, 0, None)],
        )]),
        Filter::All,
        "",
        &[],
    );
    assert_eq!(unknown.title("RD"), "RD — 1 active");
}

#[test]
fn clean_up_takes_only_complete_post_processed_downloads_packages() {
    let done = |id, name, links| PackageView {
        post_processed: true,
        ..package(id, name, links)
    };
    let finished = |id| link(id, LinkStatus::Finished, 5, Some(5));
    let mut pending = done(4, "d", vec![finished(9)]);
    pending.list = PackageList::AddLinks;
    let mut unreadable = link(4, failed(), 0, None);
    unreadable.startable = false;
    let model = build_hiding(
        snapshot(vec![
            done(
                1,
                "mixed",
                vec![
                    finished(1),
                    link(2, failed(), 0, Some(5)),
                    link(3, LinkStatus::Paused, 1, Some(5)),
                    unreadable,
                ],
            ),
            // Partly finished: its finished link stays for the later extraction.
            package(
                2,
                "partly",
                vec![
                    link(5, LinkStatus::Running, 1, Some(5)),
                    link(6, LinkStatus::Offline, 0, None),
                    link(7, LinkStatus::Queued, 0, None),
                    finished(8),
                ],
            ),
            done(3, "hidden one", vec![finished(10), finished(11)]),
            // Every link finished, but its extraction is still pending or running.
            package(5, "unpacking", vec![finished(12), finished(13)]),
            done(6, "complete", vec![finished(14)]),
            pending,
        ]),
        &[10],
    );
    assert_eq!(model.finished, vec![LinkId(11), LinkId(14)]);
}

#[test]
fn account_note_prefers_the_failed_login_and_shows_via_account_only_while_running() {
    let account = rd_core::AccountId::generate();
    let mut running = link(1, LinkStatus::Running, 1, Some(5));
    assert_eq!(account_note(&running), None);

    running.via_account = Some(account);
    let (text, problem) = account_note(&running).unwrap();
    assert_eq!(text, t("link.via_account"));
    assert!(!problem);

    let mut done = link(2, LinkStatus::Finished, 5, Some(5));
    done.via_account = Some(account);
    assert_eq!(account_note(&done), None, "only while it runs");

    done.login_failed = Some(rd_ytdlp::CookieProblem::Rejected);
    let (text, problem) = account_note(&done).unwrap();
    assert!(problem);
    assert!(text.contains(t("accounts.problem.rejected")), "{text}");

    done.status = LinkStatus::Failed {
        reason: "login needed".to_owned(),
    };
    assert_eq!(account_note(&done), None, "not downloaded: the plain error");
}
