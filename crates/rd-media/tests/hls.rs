// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeEncrypt, KeyIvInit};
use common::{Server, ctx, ffmpeg_installed, probe, retry};
use rd_core::plugin::{DownloadError, DownloadOutcome, Downloader, ExtractError};
use rd_core::{DownloadState, FileExistsPolicy, Transfer};
use rd_media::{HlsDownloader, hls};
use url::Url;

#[derive(Debug, Clone, Copy)]
enum Fixture {
    Ts,
    Fmp4,
    ByteRange,
    Aes,
    VideoOnly,
    AudioOnly,
}

/// A 3 s test stream (video + audio) as a VOD playlist `<dir>/index.m3u8` of 0.5 s segments.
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
        "mpeg2video",
        "-g",
        "5",
        "-c:a",
        "aac",
        "-b:a",
        "16k",
        "-f",
        "hls",
        "-hls_time",
        "0.5",
        "-hls_playlist_type",
        "vod",
    ]);
    match fixture {
        Fixture::Ts => {}
        Fixture::Fmp4 => {
            command.args(["-hls_segment_type", "fmp4"]);
        }
        Fixture::ByteRange => {
            command.args(["-hls_flags", "single_file"]);
        }
        Fixture::Aes => {
            std::fs::write(dir.join("key.bin"), b"0123456789abcdef").unwrap();
            std::fs::write(dir.join("keyinfo"), "key.bin\nkey.bin\n").unwrap();
            command.args(["-start_number", "5", "-hls_key_info_file", "keyinfo"]);
        }
        Fixture::VideoOnly => {
            command.args(["-map", "0:v"]);
        }
        Fixture::AudioOnly => {
            command.args(["-map", "1:a"]);
        }
    }
    let status = command
        .args(["-y", "-hls_segment_filename", "s%d.seg", "index.m3u8"])
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg failed for {fixture:?}");
    if let Fixture::Aes = fixture {
        // ffmpeg writes the IV; without it the IV is the media sequence number (starting at 5 here).
        let playlist = std::fs::read_to_string(dir.join("index.m3u8")).unwrap();
        let without_iv: Vec<&str> = playlist
            .lines()
            .map(|line| line.split(",IV=").next().unwrap())
            .collect();
        std::fs::write(dir.join("index.m3u8"), without_iv.join("\n")).unwrap();
    }
}

fn downloader(ffmpeg: Option<PathBuf>) -> HlsDownloader {
    HlsDownloader::new(
        rd_net::build_client().unwrap(),
        FileExistsPolicy::Rename,
        retry(),
        ffmpeg,
    )
}

fn transfer(base: &Url, path: &str, variant_id: &str) -> Transfer {
    Transfer::Hls {
        master_or_media: base.join(path).unwrap(),
        variant_id: variant_id.to_owned(),
    }
}

fn assert_playable(outcome: DownloadOutcome, expected: &Path) {
    let DownloadOutcome::Completed { path } = outcome else {
        panic!("not completed: {outcome:?}");
    };
    assert_eq!(path, expected);
    let (streams, duration) = probe(&path);
    assert_eq!(streams, ["video", "audio"]);
    assert!((3.0..3.5).contains(&duration), "duration {duration}");
}

#[tokio::test]
async fn ts_fmp4_byte_range_and_aes_streams_download_and_remux_to_mp4() {
    if !ffmpeg_installed() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    for fixture in [Fixture::Ts, Fixture::Fmp4, Fixture::ByteRange, Fixture::Aes] {
        let name = format!("{fixture:?}");
        generate(fixture, &root.path().join(&name));
        let ctx = ctx(out.path().join(format!("{name}.mp4.part")));

        let outcome = downloader(None)
            .download(&transfer(&base, &format!("{name}/index.m3u8"), ""), &ctx)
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
async fn master_playlist_lists_variants_best_first_and_downloads_the_chosen_one() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("hd")).unwrap();
    std::fs::write(
        root.path().join("master.m3u8"),
        "#EXTM3U\n\
         #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\"\n\
         Ts/index.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080\nhd/index.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=64000\naudio.m3u8\n\
         #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=90000,RESOLUTION=1920x1080,URI=\"iframes.m3u8\"\n",
    )
    .unwrap();
    // The probe reads every variant's playlist for keys. The segments do not exist; the chosen
    // variant's playlist is replaced by a real one below, so its download proves the selection.
    std::fs::create_dir_all(root.path().join("Ts")).unwrap();
    for path in ["hd/index.m3u8", "Ts/index.m3u8", "audio.m3u8"] {
        std::fs::write(
            root.path().join(path),
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nmissing.ts\n#EXT-X-ENDLIST\n",
        )
        .unwrap();
    }
    let base = Server::new(root.path(), &[]).start().await;
    let master = base.join("master.m3u8").unwrap();

    let variants = hls::variants(&rd_net::build_client().unwrap(), &master)
        .await
        .unwrap();

    let summary: Vec<(&str, Option<u32>, Option<u64>)> = variants
        .iter()
        .map(|variant| (variant.label.as_str(), variant.height, variant.bitrate))
        .collect();
    assert_eq!(
        summary,
        [
            ("1080p", Some(1080), Some(3_000_000)),
            ("720p", Some(720), Some(800_000)),
            ("64 kbit/s", None, Some(64_000)),
        ]
    );
    // Bandwidth × the 1 s of each VOD playlist / 8.
    let sizes: Vec<Option<u64>> = variants.iter().map(|variant| variant.size).collect();
    assert_eq!(sizes, [Some(375_000), Some(100_000), Some(8_000)]);
    assert_eq!(variants[1].codecs.as_deref(), Some("avc1.4d401f,mp4a.40.2"));
    assert_eq!(
        variants[1].transfer,
        transfer(&base, "master.m3u8", "Ts/index.m3u8")
    );

    if !ffmpeg_installed() {
        return;
    }
    generate(Fixture::Ts, &root.path().join("Ts"));
    let out = tempfile::tempdir().unwrap();
    let ctx = ctx(out.path().join("chosen.mp4.part"));
    let outcome = downloader(None)
        .download(&variants[1].transfer, &ctx)
        .await
        .unwrap();
    assert_playable(outcome, &out.path().join("chosen.mp4"));
}

#[tokio::test]
async fn drm_streams_are_refused_and_clear_key_aes_is_not() {
    let root = tempfile::tempdir().unwrap();
    let media = |key: &str| {
        format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n{key}\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n")
    };
    let files = [
        (
            "session-key.m3u8",
            "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"data:x\",\
             KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1\nclear.m3u8\n"
                .to_owned(),
        ),
        (
            "master.m3u8",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nfairplay.m3u8\n".to_owned(),
        ),
        (
            "fairplay.m3u8",
            media(
                "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\",KEYFORMAT=\"com.apple.streamingkeydelivery\"",
            ),
        ),
        (
            "playready.m3u8",
            media(
                "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"k\",KEYFORMAT=\"com.microsoft.playready\"",
            ),
        ),
        (
            "sample-aes.m3u8",
            media("#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\""),
        ),
        ("clear.m3u8", media("#EXT-X-KEY:METHOD=AES-128,URI=\"k\"")),
        (
            "drm-audio.m3u8",
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"en\",URI=\"playready.m3u8\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\nclear.m3u8\n"
                .to_owned(),
        ),
        (
            "drm-second-variant.m3u8",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2\nclear.m3u8\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1\nsample-aes.m3u8\n"
                .to_owned(),
        ),
    ];
    for (name, text) in &files {
        std::fs::write(root.path().join(name), text).unwrap();
    }
    let base = Server::new(root.path(), &[]).start().await;
    let client = rd_net::build_client().unwrap();

    for (path, expected) in [
        ("session-key.m3u8", "Widevine"),
        ("master.m3u8", "FairPlay"),
        ("playready.m3u8", "PlayReady"),
        ("sample-aes.m3u8", "SAMPLE-AES"),
        ("drm-audio.m3u8", "PlayReady"),
        ("drm-second-variant.m3u8", "SAMPLE-AES"),
    ] {
        let result = hls::variants(&client, &base.join(path).unwrap()).await;
        assert!(
            matches!(&result, Err(ExtractError::Drm { scheme }) if scheme == expected),
            "{path}: {result:?}"
        );
    }
    let clear = hls::variants(&client, &base.join("clear.m3u8").unwrap()).await;
    assert_eq!(clear.unwrap().len(), 1);

    let out = tempfile::tempdir().unwrap();
    let result = downloader(None)
        .download(
            &transfer(&base, "master.m3u8", ""),
            &ctx(out.path().join("x.mp4.part")),
        )
        .await;
    assert!(matches!(result, Err(DownloadError::Drm { scheme }) if scheme == "FairPlay"));
}

#[tokio::test]
async fn a_guarded_probe_refuses_a_media_playlist_on_a_local_address() {
    let root = tempfile::tempdir().unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let local_media = base.join("media.m3u8").unwrap();
    std::fs::write(
        root.path().join("master.m3u8"),
        format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n{local_media}\n"),
    )
    .unwrap();
    std::fs::write(
        root.path().join("media.m3u8"),
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
    )
    .unwrap();
    // The master stands in for a public host: only it may reach the local test server.
    let server = base.socket_addrs(|| None).unwrap()[0];
    let clients = rd_net::build_clients_resolving(&[("cdn.example", server)]).unwrap();
    let mut master = base.join("master.m3u8").unwrap();
    master.set_host(Some("cdn.example")).unwrap();

    let result = hls::variants(&clients.guarded, &master).await;

    assert!(
        matches!(result, Err(ExtractError::LocalAddress)),
        "{result:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aborted_download_resumes_without_fetching_finished_segments_again() {
    if !ffmpeg_installed() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    generate(Fixture::Ts, &root.path().join("Ts"));
    let held = ["Ts/s2.seg", "Ts/s3.seg", "Ts/s4.seg", "Ts/s5.seg"];
    let server = Server::new(root.path(), &held);
    let base = server.start().await;
    let out = tempfile::tempdir().unwrap();
    let ctx = ctx(out.path().join("video.mp4.part"));
    let transfer = transfer(&base, "Ts/index.m3u8", "");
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
    assert_eq!(server.requests("Ts/s0.seg"), 1);
    assert_eq!(server.requests("Ts/s1.seg"), 1);
    assert_eq!(
        server.requests("Ts/s2.seg"),
        2,
        "held segment is fetched again"
    );
}

#[tokio::test]
async fn missing_ffmpeg_fails_clearly_and_keeps_the_segments() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("index.m3u8"),
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\na.ts\n#EXTINF:1,\nb.ts\n#EXT-X-ENDLIST\n",
    )
    .unwrap();
    std::fs::write(root.path().join("a.ts"), b"first").unwrap();
    std::fs::write(root.path().join("b.ts"), b"second").unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let out = tempfile::tempdir().unwrap();
    let ctx = ctx(out.path().join("video.mp4.part"));

    let result = downloader(Some(out.path().join("no-ffmpeg")))
        .download(&transfer(&base, "index.m3u8", ""), &ctx)
        .await;

    let error = result.unwrap_err();
    assert!(matches!(error, DownloadError::FfmpegMissing));
    assert!(error.to_string().contains("ffmpeg not found"), "{error}");
    let segments = ctx.part_path.with_extension("segments");
    assert_eq!(
        std::fs::read(segments.join("000000.seg")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(segments.join("000001.seg")).unwrap(),
        b"second"
    );
    let Some(DownloadState::Segments(state)) = &*ctx.state.lock().unwrap() else {
        panic!("no segment state");
    };
    assert!(state.done.is_set(0) && state.done.is_set(1));
}

#[tokio::test]
async fn separate_audio_rendition_is_downloaded_and_muxed_with_the_video() {
    if !ffmpeg_installed() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    generate(Fixture::VideoOnly, &root.path().join("v"));
    generate(Fixture::AudioOnly, &root.path().join("a"));
    // The first rendition does not exist: only the group's default one may be fetched.
    std::fs::write(
        root.path().join("master.m3u8"),
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"other\",URI=\"missing/index.m3u8\"\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"main\",DEFAULT=YES,URI=\"a/index.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=64x48,AUDIO=\"aud\"\nv/index.m3u8\n",
    )
    .unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let out = tempfile::tempdir().unwrap();
    let ctx = ctx(out.path().join("video.mp4.part"));

    let outcome = downloader(None)
        .download(&transfer(&base, "master.m3u8", ""), &ctx)
        .await
        .unwrap();

    assert_playable(outcome, &out.path().join("video.mp4"));
    assert!(
        !ctx.part_path.with_extension("audio").exists(),
        "audio part left"
    );
}

#[tokio::test]
async fn credentials_go_only_to_the_master_playlist_origin() {
    let master_root = tempfile::tempdir().unwrap();
    let cdn_root = tempfile::tempdir().unwrap();
    let master_server = Server::new(master_root.path(), &[]);
    let cdn_server = Server::new(cdn_root.path(), &[]);
    let master_base = master_server.start().await;
    let cdn_base = cdn_server.start().await;
    std::fs::write(
        master_root.path().join("master.m3u8"),
        format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n{cdn_base}index.m3u8\n"),
    )
    .unwrap();
    std::fs::write(
        cdn_root.path().join("index.m3u8"),
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\na.ts\n\
             #EXTINF:1,\n{master_base}b.ts\n#EXT-X-ENDLIST\n"
        ),
    )
    .unwrap();
    std::fs::write(cdn_root.path().join("a.ts"), b"first").unwrap();
    std::fs::write(master_root.path().join("b.ts"), b"second").unwrap();
    let out = tempfile::tempdir().unwrap();
    let mut ctx = ctx(out.path().join("video.mp4.part"));
    ctx.headers = vec![
        ("Authorization".to_owned(), "Bearer secret".to_owned()),
        ("Cookie".to_owned(), "session=secret".to_owned()),
    ];

    let result = downloader(Some(out.path().join("no-ffmpeg")))
        .download(&transfer(&master_base, "master.m3u8", ""), &ctx)
        .await;

    assert!(
        matches!(result, Err(DownloadError::FfmpegMissing)),
        "{result:?}"
    );
    assert_eq!(
        *master_server.credentialed.lock().unwrap(),
        ["master.m3u8", "b.ts"]
    );
    assert!(cdn_server.credentialed.lock().unwrap().is_empty());
    assert_eq!(cdn_server.requests("index.m3u8"), 1);
}

#[tokio::test]
async fn aes_segment_without_iv_is_decrypted_with_the_media_sequence_number() {
    let key = *b"0123456789abcdef";
    let plaintext = b"a known plaintext segment".to_vec();
    let mut buffer = vec![0; plaintext.len() + 16];
    buffer[..plaintext.len()].copy_from_slice(&plaintext);
    let encrypted = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &7u128.to_be_bytes().into())
        .encrypt_padded::<Pkcs7>(&mut buffer, plaintext.len())
        .unwrap()
        .to_vec();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("index.m3u8"),
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:7\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n",
    )
    .unwrap();
    std::fs::write(root.path().join("key.bin"), key).unwrap();
    std::fs::write(root.path().join("a.ts"), encrypted).unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let out = tempfile::tempdir().unwrap();
    let ctx = ctx(out.path().join("video.mp4.part"));

    let result = downloader(Some(out.path().join("no-ffmpeg")))
        .download(&transfer(&base, "index.m3u8", ""), &ctx)
        .await;

    assert!(
        matches!(result, Err(DownloadError::FfmpegMissing)),
        "{result:?}"
    );
    let segment = ctx.part_path.with_extension("segments").join("000000.seg");
    assert_eq!(std::fs::read(segment).unwrap(), plaintext);
}

#[tokio::test]
async fn changed_playlist_of_the_same_length_starts_over() {
    let root = tempfile::tempdir().unwrap();
    let playlist = |a: &str, b: &str| {
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{a}\n#EXTINF:1,\n{b}\n#EXT-X-ENDLIST\n"
        )
    };
    for (name, data) in [("a.ts", "a"), ("b.ts", "b"), ("c.ts", "c"), ("d.ts", "d")] {
        std::fs::write(root.path().join(name), data).unwrap();
    }
    std::fs::write(root.path().join("index.m3u8"), playlist("a.ts", "b.ts")).unwrap();
    let base = Server::new(root.path(), &[]).start().await;
    let out = tempfile::tempdir().unwrap();
    let ctx = ctx(out.path().join("video.mp4.part"));
    let downloader = downloader(Some(out.path().join("no-ffmpeg")));
    let transfer = transfer(&base, "index.m3u8", "");
    let _ = downloader.download(&transfer, &ctx).await;

    std::fs::write(root.path().join("index.m3u8"), playlist("c.ts", "d.ts")).unwrap();
    let result = downloader.download(&transfer, &ctx).await;

    assert!(
        matches!(result, Err(DownloadError::FfmpegMissing)),
        "{result:?}"
    );
    let segments = ctx.part_path.with_extension("segments");
    assert_eq!(std::fs::read(segments.join("000000.seg")).unwrap(), b"c");
    assert_eq!(std::fs::read(segments.join("000001.seg")).unwrap(), b"d");
}
