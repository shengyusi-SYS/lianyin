//! A synthetic half-second AAC tone in each HLS container, served over loopback.
use super::{InputTime, Pipeline, gst, monotonic_usec};
use axum::{Router, extract::Path, http::header::CONTENT_TYPE, routing::get};
use gst::prelude::*;
use std::time::Duration;

const TS: &[u8] = include_bytes!("../../../../../tests/fixtures/network_audio/tone.mpegts");
const INIT: &[u8] = include_bytes!("../../../../../tests/fixtures/network_audio/init.mp4");
const MP4: &[u8] = include_bytes!("../../../../../tests/fixtures/network_audio/tone.m4s");

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_heavy_bundled_hls_includes_wait_before_decode() {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serve = Router::new().route(
        "/{name}",
        get(|Path(name): Path<String>| async move {
            let manifest = |part: &str| {
                format!("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n{part}#EXT-X-ENDLIST\n").into_bytes()
            };
            let (mime, bytes) = match name.as_str() {
                "ts.m3u8" => (
                    "application/vnd.apple.mpegurl",
                    manifest("#EXTINF:0.510844,\ntone.ts\n"),
                ),
                "mp4.m3u8" => (
                    "application/vnd.apple.mpegurl",
                    manifest("#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:0.510839,\ntone.m4s\n"),
                ),
                "tone.ts" => ("video/mp2t", TS.to_vec()),
                "init.mp4" => ("audio/mp4", INIT.to_vec()),
                "tone.m4s" => ("audio/mp4", MP4.to_vec()),
                _ => unreachable!(),
            };
            ([(CONTENT_TYPE, mime)], bytes)
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, serve).await.unwrap() });
    let result = tokio::task::spawn_blocking(move || {
        for source in ["ts", "mp4"] {
            let input = Pipeline::open(&format!("http://{addr}/{source}.m3u8")).unwrap();
            input.pcm.pipeline.connect_deep_element_added(|_, _, element| {
                if element.factory().is_some_and(|f| {
                    f.has_type(gst::ElementFactoryType::DECODER | gst::ElementFactoryType::MEDIA_AUDIO)
                }) && let Some(pad) = element.static_pad("sink")
                {
                    pad.add_probe(gst::PadProbeType::BUFFER, |_, _| {
                        std::thread::sleep(Duration::from_millis(160));
                        gst::PadProbeReturn::Remove
                    });
                }
            });
            input.pcm.pipeline.set_state(gst::State::Playing).unwrap();
            let first = input
                .pcm
                .sink
                .try_pull_sample(gst::ClockTime::from_seconds(5))
                .expect("HLS PCM");
            let InputTime::Network { earliest_us, latest_us } = input.receive_window(first.buffer().unwrap()) else {
                panic!("{source}: no fragment reception on first PCM");
            };
            let age = monotonic_usec() - latest_us;
            assert!(
                earliest_us <= latest_us && age >= 150_000,
                "{source}: {age} µs since media reception"
            );
            eprintln!("{source}: first decoded frame is {age} µs past fragment reception");
        }
    })
    .await;
    server.abort();
    let _ = server.await;
    result.unwrap();
}
