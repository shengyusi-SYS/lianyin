use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Router,
    body::{Body, Bytes},
    http::{StatusCode, header::CONTENT_TYPE},
    response::Redirect,
    routing::get,
};
use tokio::net::TcpListener;

use super::{
    PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceOutcome, PlaybackSourceScope, PlaybackSourceStage,
    SourceWorkerTasks, open,
};
use crate::music_player::audio_input::buffered::FeedMessage;

const MP3: &[u8] = include_bytes!("../../../../tests/fixtures/network_audio/unified-supply-vbr.mp3");

async fn expect_radio_recovery(url: &str, requests: &AtomicUsize) {
    let tasks = SourceWorkerTasks::default();
    let source = open(uuid::Uuid::now_v7(), url, &tasks);
    let mut reader = source.subscribe().await.expect("radio decoded");
    assert!(matches!(reader.next_block_message().await, FeedMessage::Pcm(_)));
    loop {
        match reader.next_block_message().await {
            FeedMessage::Pcm(_) => {}
            FeedMessage::Discontinuity => break,
            FeedMessage::End(outcome) => panic!("radio ended before reconnection: {outcome:?}"),
        }
    }
    assert!(reader.next_block().await.is_ok());
    assert_eq!(requests.load(Ordering::Relaxed), 2);
    drop(reader);
    drop(source);
    tasks.join(true).await;
}

#[tokio::test]
async fn t2_heavy_gst_network_input_radio_recovers_when_bytes_arrive_without_audio() {
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let radio = get(move || {
        let first = count.fetch_add(1, Ordering::Relaxed) == 0;
        async move {
            let body = async_stream::stream! {
                // Keep the HTTP read alive without completing another MP3 frame.
                yield Ok::<_, std::convert::Infallible>(Bytes::from_static(&MP3[..12_288]));
                if first {
                    for byte in MP3[12_288..].chunks(1) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        yield Ok(Bytes::from_static(byte));
                    }
                }
                std::future::pending::<()>().await;
            };
            (
                [(CONTENT_TYPE.as_str(), "audio/mpeg"), ("icy-name", "Test radio")],
                Body::from_stream(body),
            )
        }
    });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/live", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/live", radio))
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(12), expect_radio_recovery(&url, &requests))
        .await
        .expect("stalled radio should deliver fresh audio to the same subscriber");
    server.abort();
}

#[tokio::test]
async fn t2_heavy_gst_network_input_radio_playlist_reconnects_on_clean_close() {
    let requests = Arc::new(AtomicUsize::new(0));
    let radio = {
        let requests = requests.clone();
        get(move || {
            requests.fetch_add(1, Ordering::Relaxed);
            async {
                let body = futures_util::stream::iter(
                    MP3.chunks(2048)
                        .map(|chunk| Ok::<_, std::convert::Infallible>(Bytes::from_static(chunk))),
                );
                (
                    [(CONTENT_TYPE.as_str(), "audio/mpeg"), ("icy-name", "Test radio")],
                    Body::from_stream(body),
                )
            }
        })
    };
    let routes = Router::new()
        .route("/listen.pls", get(|| async { Redirect::temporary("/tune/listen.pls") }))
        .route(
            "/tune/listen.pls",
            get(|| async { "[Playlist]\nFile2=radio\nFile1=offline\nNumberOfEntries=2\nVersion=2\n" }),
        )
        .route("/tune/offline", get(|| async { StatusCode::NOT_FOUND }))
        .route("/tune/radio", radio)
        .route("/listen.m3u", get(|| async { "#EXTM3U\n#EXTINF:-1,Finite\n/file\n" }))
        .route(
            "/file",
            get(|| async { ([(CONTENT_TYPE, "audio/mpeg")], Bytes::from_static(MP3)) }),
        )
        .route(
            "/station",
            get(|| async {
                (
                    [(CONTENT_TYPE, "text/html")],
                    "<!doctype html><html><title>Radio</title></html>",
                )
            }),
        );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let tasks = SourceWorkerTasks::default();
    tokio::time::timeout(Duration::from_secs(10), async {
        expect_radio_recovery(&format!("{base}/listen.pls"), &requests).await;

        let finite = open(uuid::Uuid::now_v7(), &format!("{base}/listen.m3u"), &tasks);
        let mut reader = finite.subscribe().await.expect("file decoded through M3U");
        assert!(reader.next_block().await.is_ok());
        loop {
            if let Err(outcome) = reader.next_block().await {
                assert_eq!(outcome, PlaybackSourceOutcome::Completed);
                break;
            }
        }
        tasks.join(true).await;

        for (path, cause) in [
            ("tune/offline", PlaybackSourceCause::HttpStatus(404)),
            ("station", PlaybackSourceCause::Unsupported),
        ] {
            let source = open(uuid::Uuid::now_v7(), &format!("{base}/{path}"), &tasks);
            assert!(
                matches!(
                    source.subscribe().await,
                    Err(PlaybackSourceOutcome::Failed(PlaybackSourceFailure {
                        stage: PlaybackSourceStage::Read,
                        scope: PlaybackSourceScope::InputStream,
                        cause: actual,
                    })) if actual == cause
                ),
                "unexpected failure classification for {path}"
            );
        }
        tasks.join(true).await;
    })
    .await
    .expect("radio reconnects and finite track ends");
    server.abort();
}
