// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Server, ctx, ffmpeg_installed, probe, retry};
use rd_core::plugin::{DownloadError, DownloadOutcome, Downloader, ExtractError};
use rd_core::{DownloadState, FileExistsPolicy, Transfer};
use rd_media::{DashDownloader, dash};
use url::Url;

#[derive(Debug, Clone, Copy)]
enum Fixture {
    /// SegmentTemplate with `$Number$` and a SegmentTimeline.
    Timeline,
    /// SegmentTemplate with `$Number$` and a fixed duration.
    Number,
    /// One file per track, SegmentList with byte ranges.
    List,
    /// One file per track, SegmentBase.
    Base,
}

/// A 3 s test stream (video + audio) as a static MPD `<dir>/m.mpd` of 0.5 s segments.
fn generate(fixture: Fixture, dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let mut command = Command::new("ffmpeg");
    command.current_dir(dir).args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=8000",
        "-t",
        "3",
        "-c:v",
        "mpeg4",
        "-g",
        "5",
        "-c:a",
        "aac",
        "-b:a",
        "16k",
        "-f",
        "dash",
        "-seg_duration",
        "0.5",
    ]);
    match fixture {
        Fixture::Timeline => {}
        Fixture::Number => {
            command.args(["-use_timeline", "0"]);
        }
        Fixture::List | Fixture::Base => {
            command.args(["-single_file", "1"]);
        }
    }
    let status = command.args(["-y", "m.mpd"]).status().unwrap();
    assert!(status.success(), "ffmpeg failed for {fixture:?}");
    if let Fixture::Base = fixture {
        let mpd = std::fs::read_to_string(dir.join("m.mpd")).unwrap();
        let mut base = String::new();
        let mut rest = mpd.as_str();
        while let Some((before, list)) = rest.split_once("<SegmentList") {
            base.push_str(before);
            base.push_str("<SegmentBase/>");
            rest = list.split_once("</SegmentList>").unwrap().1;
        }
        base.push_str(rest);
        std::fs::write(dir.join("m.mpd"), base).unwrap();
    }
}

fn downloader(ffmpeg: Option<PathBuf>) -> DashDownloader {
    DashDownloader::new(
        rd_net::build_client().unwrap(),
        FileExistsPolicy::Rename,
        retry(),
        ffmpeg,
    )
}

fn transfer(base: &Url, path: &str) -> Transfer {
    Transfer::Dash {
        mpd: base.join(path).unwrap(),
        video: None,
        audio: None,
    }
}

fn assert_playable(outcome: DownloadOutcome, expected: &Path) {
    let DownloadOutcome::Completed { path } = outcome else {
        panic!("not completed: {outcome:?}");
    };
    assert_eq!(path, expected);
    let (streams, duration) = probe(&path);
    assert_eq!(streams, ["video", "audio"]);
    assert!((2.9..3.5).contains(&duration), "duration {duration}");
}

fn mpd(body: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT2S">
  <Period>{body}</Period>
</MPD>"#
    )
}

#[tokio::test]
async fn template_list_and_base_mpds_download_and_mux_to_mp4() {
    if !ffmpeg_installed() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    for fixture in [
        Fixture::Timeline,
        Fixture::Number,
        Fixture::List,
        Fixture::Base,
    ] {
        let name = format!("{fixture:?}");
        generate(fixture, &root.path().join(&name));
        let ctx = ctx(out.path().join(format!("{name}.mp4.part")));

        let outcome = downloader(None)
            .download(&transfer(&base, &format!("{name}/m.mpd")), &ctx)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));

        assert_playable(outcome, &out.path().join(format!("{name}.mp4")));
        assert!(!ctx.part_path.exists(), "{name}: part file left");
        assert!(
            !ctx.part_path.with_extension("segments").exists(),
            "{name}: segments left"
        );
    }
}

#[tokio::test]
async fn variants_are_video_representations_best_first_with_the_best_audio() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("av.mpd"),
        mpd(r#"
          <AdaptationSet mimeType="video/mp4" codecs="avc1.4d401f">
            <Representation id="sd" bandwidth="800000" width="640" height="360"/>
            <Representation id="hd" bandwidth="3000000" width="1280" height="720"/>
          </AdaptationSet>
          <AdaptationSet mimeType="audio/mp4">
            <Representation id="lo" bandwidth="64000" codecs="mp4a.40.5"/>
            <Representation id="hi" bandwidth="128000" codecs="mp4a.40.2"/>
          </AdaptationSet>
          <AdaptationSet mimeType="text/vtt"><Representation id="subs" bandwidth="1"/></AdaptationSet>"#),
    )
    .unwrap();
    std::fs::write(
        root.path().join("audio.mpd"),
        mpd(r#"<AdaptationSet contentType="audio">
                 <Representation id="a1" bandwidth="96000"/></AdaptationSet>"#),
    )
    .unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let client = rd_net::build_client().unwrap();

    let variants = dash::variants(&client, &base.join("av.mpd").unwrap())
        .await
        .unwrap();
    let audio_only = dash::variants(&client, &base.join("audio.mpd").unwrap())
        .await
        .unwrap();

    let summary: Vec<(&str, Option<u64>, Option<&str>)> = variants
        .iter()
        .map(|v| (v.label.as_str(), v.bitrate, v.codecs.as_deref()))
        .collect();
    assert_eq!(
        summary,
        [
            ("720p", Some(3_128_000), Some("avc1.4d401f,mp4a.40.2")),
            ("360p", Some(928_000), Some("avc1.4d401f,mp4a.40.2"))
        ]
    );
    let mpd_url = base.join("av.mpd").unwrap();
    assert_eq!(
        variants[1].transfer,
        Transfer::Dash {
            mpd: mpd_url,
            video: Some("sd".to_owned()),
            audio: Some("hi".to_owned())
        }
    );
    assert_eq!(audio_only.len(), 1);
    assert_eq!(audio_only[0].label, "96 kbit/s");
    assert!(
        matches!(&audio_only[0].transfer, Transfer::Dash { video: None, audio: Some(id), .. } if id == "a1")
    );
}

#[tokio::test]
async fn drm_mpds_are_refused_by_probe_and_downloader() {
    let root = tempfile::tempdir().unwrap();
    let widevine = mpd(r#"
      <AdaptationSet mimeType="video/mp4">
        <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc"
            xmlns:cenc="urn:mpeg:cenc:2013" cenc:default_KID="9eb4050d-e44b-4802-932e-27d75083e266"/>
        <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed">
          <cenc:pssh xmlns:cenc="urn:mpeg:cenc:2013">AAAAW3Bzc2gAAAAA</cenc:pssh>
        </ContentProtection>
        <Representation id="v" bandwidth="1" height="720">
          <SegmentTemplate media="$Number$.m4s" duration="1"/>
        </Representation>
      </AdaptationSet>"#);
    let playready = mpd(r#"
      <AdaptationSet mimeType="audio/mp4">
        <Representation id="a" bandwidth="1">
          <ContentProtection schemeIdUri="urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95" value="MSPR 2.0"/>
          <SegmentTemplate media="$Number$.m4s" duration="1"/>
        </Representation>
      </AdaptationSet>"#);
    std::fs::write(root.path().join("widevine.mpd"), widevine).unwrap();
    std::fs::write(root.path().join("playready.mpd"), playready).unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let client = rd_net::build_client().unwrap();
    let out = tempfile::tempdir().unwrap();

    for (path, expected) in [("widevine.mpd", "Widevine"), ("playready.mpd", "PlayReady")] {
        let probed = dash::variants(&client, &base.join(path).unwrap()).await;
        assert!(
            matches!(&probed, Err(ExtractError::Drm { scheme }) if scheme == expected),
            "{path}: {probed:?}"
        );
        let downloaded = downloader(None)
            .download(&transfer(&base, path), &ctx(out.path().join("v.mp4.part")))
            .await;
        assert!(
            matches!(&downloaded, Err(DownloadError::Drm { scheme }) if scheme == expected),
            "{path}: {downloaded:?}"
        );
    }
}

#[tokio::test]
async fn dynamic_mpd_is_refused_as_live() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("live.mpd"),
        r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="dynamic"
               availabilityStartTime="2026-01-01T00:00:00Z" minimumUpdatePeriod="PT2S">
             <Period start="PT0S"><AdaptationSet mimeType="video/mp4">
               <Representation id="v" bandwidth="1"><SegmentTemplate media="$Number$.m4s" duration="2"/></Representation>
             </AdaptationSet></Period></MPD>"#,
    )
    .unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let out = tempfile::tempdir().unwrap();

    let result = downloader(None)
        .download(
            &transfer(&base, "live.mpd"),
            &ctx(out.path().join("v.mp4.part")),
        )
        .await;

    assert!(
        matches!(&result, Err(DownloadError::Stream(message)) if message == "live streams not supported yet"),
        "{result:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aborted_download_resumes_without_fetching_finished_segments_again() {
    if !ffmpeg_installed() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    generate(Fixture::Number, &root.path().join("n"));
    // Video segments come first in the plan: init + chunks 1–2 finish, the rest waits.
    let held: Vec<String> = (3..=6)
        .map(|n| format!("n/chunk-stream0-{n:05}.m4s"))
        .collect();
    let held: Vec<&str> = held.iter().map(String::as_str).collect();
    let server = Server::new(root.path(), &held);
    let base = server.start().await;
    let out = tempfile::tempdir().unwrap();
    let ctx = ctx(out.path().join("video.mp4.part"));
    let transfer = transfer(&base, "n/m.mpd");
    let downloader = downloader(None);

    let first_two_done = async {
        loop {
            if let Some(DownloadState::Segments(state)) = &*ctx.state.lock().unwrap()
                && state.done.is_set(0)
                && state.done.is_set(1)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let first_run = async {
        tokio::select! {
            result = downloader.download(&transfer, &ctx) => panic!("finished while held: {result:?}"),
            () = first_two_done => {}
        }
    };
    tokio::time::timeout(Duration::from_secs(10), first_run)
        .await
        .expect("first two segments not done in time");
    server.release.send_replace(true);
    let outcome = downloader.download(&transfer, &ctx).await.unwrap();

    assert_playable(outcome, &out.path().join("video.mp4"));
    assert_eq!(server.requests("n/init-stream0.m4s"), 1);
    assert_eq!(server.requests("n/chunk-stream0-00001.m4s"), 1);
    assert_eq!(server.requests("n/chunk-stream0-00002.m4s"), 1);
    assert_eq!(
        server.requests("n/chunk-stream0-00003.m4s"),
        2,
        "held segment is fetched again"
    );
}

#[tokio::test]
async fn credentials_go_only_to_the_mpd_origin() {
    let mpd_root = tempfile::tempdir().unwrap();
    let cdn_root = tempfile::tempdir().unwrap();
    let mpd_server = Server::new(mpd_root.path(), &[]);
    let cdn_server = Server::new(cdn_root.path(), &[]);
    let mpd_base = mpd_server.start().await;
    let cdn_base = cdn_server.start().await;
    std::fs::write(
        mpd_root.path().join("m.mpd"),
        mpd(&format!(
            r#"<AdaptationSet mimeType="video/mp4"><Representation id="v" bandwidth="1">
                 <BaseURL>{cdn_base}</BaseURL>
                 <SegmentList><SegmentURL media="a.m4s"/><SegmentURL media="{mpd_base}b.m4s"/></SegmentList>
               </Representation></AdaptationSet>"#
        )),
    )
    .unwrap();
    std::fs::write(cdn_root.path().join("a.m4s"), b"first").unwrap();
    std::fs::write(mpd_root.path().join("b.m4s"), b"second").unwrap();
    let out = tempfile::tempdir().unwrap();
    let mut ctx = ctx(out.path().join("video.mp4.part"));
    ctx.headers = vec![
        ("Authorization".to_owned(), "Bearer secret".to_owned()),
        ("Cookie".to_owned(), "session=secret".to_owned()),
    ];

    let result = downloader(Some(out.path().join("no-ffmpeg")))
        .download(&transfer(&mpd_base, "m.mpd"), &ctx)
        .await;

    assert!(
        matches!(result, Err(DownloadError::FfmpegMissing)),
        "{result:?}"
    );
    assert_eq!(*mpd_server.credentialed.lock().unwrap(), ["m.mpd", "b.m4s"]);
    assert!(cdn_server.credentialed.lock().unwrap().is_empty());
    assert_eq!(cdn_server.requests("a.m4s"), 1);
}

fn video(representation: &str) -> String {
    mpd(&format!(
        r#"<AdaptationSet contentType="video"><Representation id="v" bandwidth="1">{representation}</Representation></AdaptationSet>"#
    ))
}

/// Downloads `m.mpd` without ffmpeg, so the segment files stay in `<out>/video.mp4.segments`.
async fn download_without_ffmpeg(base: &Url, out: &Path) -> Result<DownloadOutcome, DownloadError> {
    downloader(Some(out.join("no-ffmpeg")))
        .download(&transfer(base, "m.mpd"), &ctx(out.join("video.mp4.part")))
        .await
}

fn segment_files(out: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(out.join("video.mp4.segments"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "seg"))
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn single_file_is_fetched_in_8_mib_parts() {
    let root = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..20 * 1024 * 1024 + 3u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(root.path().join("big.bin"), &data).unwrap();
    std::fs::write(
        root.path().join("m.mpd"),
        video("<BaseURL>big.bin</BaseURL><SegmentBase/>"),
    )
    .unwrap();
    let server = Server::new(root.path(), &[]);
    let base = server.start().await;
    let out = tempfile::tempdir().unwrap();

    let result = download_without_ffmpeg(&base, out.path()).await;

    assert!(
        matches!(result, Err(DownloadError::FfmpegMissing)),
        "{result:?}"
    );
    assert_eq!(server.requests("big.bin"), 4, "size probe and three parts");
    let parts = segment_files(out.path());
    assert_eq!(parts.len(), 3);
    let joined: Vec<u8> = parts
        .iter()
        .flat_map(|part| std::fs::read(part).unwrap())
        .collect();
    assert!(joined == data, "joined parts differ from the file");
}

#[tokio::test]
async fn wrong_answers_to_a_range_request_write_nothing() {
    for wrong in ["ignored", "shifted"] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("all.bin"), [7u8; 100]).unwrap();
        std::fs::write(
            root.path().join("m.mpd"),
            video(r#"<BaseURL>all.bin</BaseURL><SegmentList><SegmentURL mediaRange="0-9"/></SegmentList>"#),
        )
        .unwrap();
        let server = Server::new(root.path(), &[]);
        match wrong {
            "ignored" => server.ignore_ranges.store(true, Ordering::Relaxed),
            _ => server.shift_ranges.store(true, Ordering::Relaxed),
        }
        let base = server.start().await;
        let out = tempfile::tempdir().unwrap();

        let result = download_without_ffmpeg(&base, out.path()).await;

        assert!(
            matches!(&result, Err(DownloadError::Network(m)) if m.contains("byte range")),
            "{wrong}: {result:?}"
        );
        assert!(segment_files(out.path()).is_empty(), "{wrong}");
    }
}

#[tokio::test]
async fn single_file_changing_its_size_after_the_probe_is_refused() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("one.bin"), [1u8; 1000]).unwrap();
    std::fs::write(
        root.path().join("m.mpd"),
        video("<BaseURL>one.bin</BaseURL><SegmentBase/>"),
    )
    .unwrap();
    let server = Server::new(root.path(), &[]);
    *server.change_after_first.lock().unwrap() = Some(("one.bin".to_owned(), vec![2u8; 1001]));
    let base = server.start().await;
    let out = tempfile::tempdir().unwrap();

    let result = download_without_ffmpeg(&base, out.path()).await;

    assert!(
        matches!(&result, Err(DownloadError::Network(m)) if m.contains("file changed")),
        "{result:?}"
    );
    assert!(segment_files(out.path()).is_empty());
}
