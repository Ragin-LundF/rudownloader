use super::*;
use rd_core::Transfer;

fn variant(label: &str, height: Option<u32>, container: &str, size: u64) -> Variant {
    Variant {
        label: label.to_owned(),
        transfer: Transfer::YtDlp {
            url: "https://video.example/watch".parse().unwrap(),
            format: label.to_owned(),
            account: None,
        },
        height,
        bitrate: Some(6_100_000),
        codecs: Some("avc1,mp4a".to_owned()),
        container: container.to_owned(),
        size: Some(size),
        audio_only: height.is_none(),
    }
}

/// A YouTube-like item: two video qualities and one audio-only format.
fn video(id: i64, selected: usize, total: Option<u64>) -> LinkView {
    LinkView {
        id: LinkId(id),
        url: format!("https://video.example/watch?v={id}")
            .parse()
            .unwrap(),
        title: format!("Video {id}"),
        file_name: format!("Video {id}.mp4"),
        variants: vec![
            variant("2160p mp4", Some(2160), "mp4", 900),
            variant("1080p mp4", Some(1080), "mp4", 400),
            variant("audio m4a 128k", None, "m4a", 10),
        ],
        selected,
        status: LinkStatus::Online,
        downloaded: 0,
        total,
        speed: 0,
        final_path: None,
        startable: true,
        via_account: None,
        login_failed: None,
    }
}

fn broken(id: i64, status: LinkStatus) -> LinkView {
    LinkView {
        variants: Vec::new(),
        startable: false,
        status,
        total: None,
        ..video(id, 0, None)
    }
}

fn package(id: i64, list: PackageList, links: Vec<LinkView>) -> PackageView {
    PackageView {
        id: PackageId(id),
        name: format!("Package {id}"),
        folder: PathBuf::from(format!("/downloads/Package {id}")),
        list,
        post_processed: false,
        links,
    }
}

fn snapshot(packages: Vec<PackageView>) -> Snapshot {
    Snapshot {
        packages,
        ..Snapshot::default()
    }
}

fn media(model: &Model, package: usize, card: usize) -> &MediaCard {
    match &model.packages[package].cards[card] {
        Card::Media(media) => media,
        Card::Broken(card) => panic!("expected a media card, got {card:?}"),
    }
}

fn build(snapshot: &Snapshot) -> Model {
    Model::build(snapshot)
}

#[test]
fn only_add_links_packages_are_shown_and_only_downloadable_ones_start() {
    let snapshot = snapshot(vec![
        package(1, PackageList::Downloads, vec![video(10, 0, Some(5))]),
        package(
            2,
            PackageList::AddLinks,
            vec![video(20, 0, Some(100)), broken(21, LinkStatus::Offline)],
        ),
        package(3, PackageList::AddLinks, vec![broken(30, LinkStatus::Drm)]),
    ]);

    let model = build(&snapshot);

    let groups: Vec<PackageId> = model.packages.iter().map(|group| group.id).collect();
    assert_eq!(groups, [PackageId(2), PackageId(3)]);
    assert_eq!(model.startable, [PackageId(2)]);
    assert_eq!(model.files, 1);
    // The chosen variant's size: 2160p.
    assert_eq!(model.size, Some(900));
    assert_eq!(model.links(), [LinkId(20), LinkId(21), LinkId(30)]);
    assert_eq!(pending_files(&snapshot), 1);
}

#[test]
fn nothing_to_start_without_a_downloadable_link() {
    let snapshot = snapshot(vec![package(
        1,
        PackageList::AddLinks,
        vec![broken(10, LinkStatus::Offline)],
    )]);

    let model = build(&snapshot);

    assert!(model.startable.is_empty());
    assert_eq!(model.size, None);
}

#[test]
fn every_quality_shows_its_own_size() {
    let mut item = video(10, 1, Some(400));
    item.variants[0].size = None;
    let snapshot = snapshot(vec![package(1, PackageList::AddLinks, vec![item])]);

    let model = build(&snapshot);

    let card = media(&model, 0, 0);
    assert_eq!(card.mode, Mode::Video);
    assert_eq!((card.best_video, card.best_audio), (Some(0), Some(2)));
    let shown: Vec<(usize, bool, Option<u64>, Option<&str>)> = card
        .choices
        .iter()
        .map(|c| (c.index, c.selected, c.size, c.tag))
        .collect();
    assert_eq!(
        shown,
        [
            (0, false, None, Some("Highest available")),
            (1, true, Some(400), None),
        ]
    );
    assert_eq!(card.choices[0].detail, "avc1, mp4a · 6.1 Mbit/s");
    assert_eq!(model.size, Some(400));
}

#[test]
fn unknown_size_of_a_chosen_variant_makes_the_total_unknown() {
    let mut item = video(10, 0, None);
    item.variants[0].size = None;
    let snapshot = snapshot(vec![package(
        1,
        PackageList::AddLinks,
        vec![item, video(11, 0, Some(900))],
    )]);

    assert_eq!(build(&snapshot).size, None);
}

#[test]
fn audio_only_pick_lists_only_audio_formats() {
    let snapshot = snapshot(vec![package(
        1,
        PackageList::AddLinks,
        vec![video(10, 2, Some(10))],
    )]);

    let model = build(&snapshot);

    let card = media(&model, 0, 0);
    assert_eq!(card.mode, Mode::Audio);
    let indices: Vec<usize> = card.choices.iter().map(|c| c.index).collect();
    assert_eq!(indices, [2]);
}

#[test]
fn single_kind_items_have_no_mode_switch() {
    let mut file = video(10, 0, Some(10));
    file.variants.truncate(1);
    let snapshot = snapshot(vec![package(1, PackageList::AddLinks, vec![file])]);

    let model = build(&snapshot);

    assert_eq!(media(&model, 0, 0).best_audio, None);
}

#[test]
fn failed_links_map_to_error_cards() {
    let failed = |reason: &str| LinkStatus::Failed {
        reason: reason.to_owned(),
    };
    let cases = [
        (LinkStatus::Offline, Problem::Offline),
        (LinkStatus::Drm, Problem::Drm),
        (failed("unsupported"), Problem::Unsupported),
        (failed("blocked: local address"), Problem::LocalAddress),
        (
            failed("network error: dns failed"),
            Problem::Network("network error: dns failed".to_owned()),
        ),
        (
            failed("login needed"),
            Problem::Other("login needed".to_owned()),
        ),
    ];
    let links = cases
        .iter()
        .enumerate()
        .map(|(id, (status, _))| broken(id as i64, status.clone()))
        .collect();
    let snapshot = snapshot(vec![package(1, PackageList::AddLinks, links)]);

    let model = build(&snapshot);

    let problems: Vec<Problem> = model.packages[0]
        .cards
        .iter()
        .map(|card| match card {
            Card::Broken(card) => card.problem.clone(),
            Card::Media(card) => panic!("expected an error card, got {card:?}"),
        })
        .collect();
    let expected: Vec<Problem> = cases.into_iter().map(|(_, problem)| problem).collect();
    assert_eq!(problems, expected);
}
