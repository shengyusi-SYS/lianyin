//! 多语言搜索性能基准。
//!
//! 运行：`cargo bench -p lianyin-backend --features benchmarks --bench search_multilang`
//!
//! 默认生成 10k 条数据（快速）；设置 `LIANYIN_BENCH_SIZE=100000` 切到 100k 档。
//! 验收阈值：100k 档单次查询 ≤ 50 ms（冷 Cache 可放宽到 150 ms，见 spec §9）。

use std::env;
use std::fs;
use std::path::PathBuf;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use iroh::SecretKey;
use lianyin_backend::db::sqlite_store::SqliteStore;
use lianyin_share::structs::music::{Music, MusicId, MusicMeta, MusicPrivate};
use uuid::Uuid;

const CH_SAMPLES: &[(&str, &str, &str)] = &[
    ("七里香", "周杰伦", "七里香"),
    ("稻香", "周杰伦", "魔杰座"),
    ("青花瓷", "周杰伦", "我很忙"),
    ("重庆森林", "王菲", "重庆之歌"),
    ("月亮代表我的心", "邓丽君", "淡淡幽情"),
    ("千里之外", "周杰伦", "依然范特西"),
    ("红豆", "王菲", "唱游"),
];
const EN_SAMPLES: &[(&str, &str, &str)] = &[
    ("Halo", "Beyoncé", "I Am Sasha Fierce"),
    ("Love Story", "Taylor Swift", "Fearless"),
    ("Yesterday", "The Beatles", "Help!"),
    ("Rolling in the Deep", "Adele", "21"),
    ("Shape of You", "Ed Sheeran", "Divide"),
];
const JP_SAMPLES: &[(&str, &str, &str)] = &[
    ("First Love", "宇多田ヒカル", "First Love"),
    ("残酷な天使のテーゼ", "高橋洋子", "NEON GENESIS EVANGELION"),
    ("炎", "LiSA", "炎"),
];
const KR_SAMPLES: &[(&str, &str, &str)] = &[("Dynamite", "방탄소년단", "BE"), ("Gangnam Style", "싸이", "PSY 6甲")];

fn gen_dataset(n: usize) -> Vec<Music> {
    let mut out = Vec::with_capacity(n);
    let groups: [&[(&str, &str, &str)]; 4] = [CH_SAMPLES, EN_SAMPLES, JP_SAMPLES, KR_SAMPLES];
    // 比例 4:3:2:1
    let weights = [4, 3, 2, 1];
    let total_w: usize = weights.iter().sum();
    for i in 0..n {
        let bucket_pos = i % total_w;
        let mut cumulative = 0usize;
        let mut g_idx = 0usize;
        for (gi, w) in weights.iter().enumerate() {
            cumulative += w;
            if bucket_pos < cumulative {
                g_idx = gi;
                break;
            }
        }
        let g = groups[g_idx];
        let (t, a, al) = g[i % g.len()];
        let id = MusicId::from(Uuid::from_u128(i as u128 + 1));
        out.push(Music {
            meta: MusicMeta {
                id: id.clone(),
                hash: format!("hash-{i}"),
                title: format!("{t} #{i}"),
                artist: a.into(),
                album: al.into(),
                album_artist: a.into(),
                origin_type: "Local".into(),
                ..Default::default()
            },
            detail: Default::default(),
            private: MusicPrivate {
                local_path: format!("/tmp/bench/{id}.mp3"),
                ..Default::default()
            },
        });
    }
    out
}

fn setup_store(n: usize) -> (SqliteStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("lianyin-bench-{}", uuid::Uuid::now_v7()));
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("bench.db");
    let store = SqliteStore::new(&db_path, SecretKey::generate().public()).unwrap();

    // 模拟扫描流程：DROP triggers → 批量写入 → 重装 → 重建索引
    store.drop_fts_triggers().unwrap();
    let data = gen_dataset(n);
    for chunk in data.chunks(2000) {
        store.batch_insert_music(chunk.to_vec()).unwrap();
    }
    store.reinstall_fts_triggers().unwrap();
    store.rebuild_fts_index().unwrap();
    (store, dir)
}

fn bench_search(c: &mut Criterion) {
    let size: usize = env::var("LIANYIN_BENCH_SIZE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);

    let (store, dir) = setup_store(size);

    let mut group = c.benchmark_group("search_multilang");
    let queries = [
        ("zhou", "zhou"),
        ("zhou_jielun_cn", "周杰伦"),
        ("重", "重"),
        ("love", "love"),
        ("hikaru", "hikaru"),
        ("bangtan", "bangtan"),
    ];
    for (label, q) in queries {
        group.bench_with_input(BenchmarkId::new(format!("size_{size}"), label), q, |b, q| {
            b.iter(|| {
                let _ = store.search_musics(q, 0, 50).unwrap();
            })
        });
    }
    group.finish();

    fs::remove_dir_all(&dir).ok();
}

criterion_group!(benches, bench_search);
criterion_main!(benches);
