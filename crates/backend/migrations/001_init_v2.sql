-- 001_init_v2.sql: 全新 schema（lianyin 数据库）

-- ============================================================================
-- music 表
-- ============================================================================

CREATE TABLE music (
    -- 主键
    id TEXT PRIMARY KEY,                   -- UUID v7

    -- Meta 字段（热数据，列表视图直读）
    hash TEXT NOT NULL DEFAULT '',
    cover_hash TEXT NOT NULL DEFAULT '',
    album_cover_hash TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    title_norm TEXT NOT NULL DEFAULT '',
    title_exact_key TEXT NOT NULL DEFAULT '',
    title_sort_key TEXT NOT NULL DEFAULT '',
    title_script_bucket INTEGER NOT NULL DEFAULT 0,
    title_script_local_key TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',        -- TPE1 主艺术家
    artist_norm TEXT NOT NULL DEFAULT '',
    artist_exact_key TEXT NOT NULL DEFAULT '',
    artist_sort_key TEXT NOT NULL DEFAULT '',
    artist_script_bucket INTEGER NOT NULL DEFAULT 0,
    artist_script_local_key TEXT NOT NULL DEFAULT '',
    artists TEXT NOT NULL DEFAULT '[]',     -- JSON 数组
    album TEXT NOT NULL DEFAULT '',
    album_norm TEXT NOT NULL DEFAULT '',
    album_exact_key TEXT NOT NULL DEFAULT '',
    album_sort_key TEXT NOT NULL DEFAULT '',
    album_script_bucket INTEGER NOT NULL DEFAULT 0,
    album_script_local_key TEXT NOT NULL DEFAULT '',
    album_artist TEXT NOT NULL DEFAULT '',  -- TPE2
    album_artist_norm TEXT NOT NULL DEFAULT '',
    album_artist_exact_key TEXT NOT NULL DEFAULT '',
    album_artist_sort_key TEXT NOT NULL DEFAULT '',
    album_artist_script_bucket INTEGER NOT NULL DEFAULT 0,
    album_artist_script_local_key TEXT NOT NULL DEFAULT '',
    quality TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL DEFAULT '',
    track_number INTEGER NOT NULL DEFAULT 0,
    disc_number INTEGER NOT NULL DEFAULT 0,
    year INTEGER NOT NULL DEFAULT 0,       -- 0=未知
    genre TEXT NOT NULL DEFAULT '',

    -- Detail（冷数据 JSON）
    detail TEXT NOT NULL DEFAULT '{}',

    -- Private 字段
    library_id TEXT REFERENCES library(id) ON DELETE SET NULL,
    local_path TEXT NOT NULL DEFAULT '',
    scrape_status TEXT NOT NULL DEFAULT 'pending',
    last_modified INTEGER NOT NULL DEFAULT 0,
    play_count INTEGER NOT NULL DEFAULT 0,
    play_progress INTEGER NOT NULL DEFAULT 0,
    origin_type TEXT NOT NULL DEFAULT 'Local',
    origin_endpoint_id TEXT NOT NULL DEFAULT '',
    origin_remote_id TEXT NOT NULL DEFAULT '',
    origin_endpoints TEXT NOT NULL DEFAULT '[]',

    -- 排序辅助
    artist_letter TEXT NOT NULL DEFAULT '',
    random_rank INTEGER NOT NULL DEFAULT 0,

    -- 去重
    canonical_id TEXT DEFAULT NULL
);

-- ============================================================================
-- music 索引
-- ============================================================================

-- 搜索索引
CREATE UNIQUE INDEX idx_music_hash_canonical ON music(hash) WHERE hash != '' AND canonical_id IS NULL;
CREATE INDEX idx_music_canonical_id ON music(canonical_id) WHERE canonical_id IS NOT NULL;
CREATE INDEX idx_music_local_path ON music(local_path);
CREATE INDEX idx_music_scrape_status ON music(scrape_status);

-- exact / prefix 查询索引
CREATE INDEX idx_music_title_exact ON music(title_exact_key, title_sort_key, id);
CREATE INDEX idx_music_album_exact ON music(album_exact_key, album_sort_key, id);
CREATE INDEX idx_music_artist_exact ON music(artist_exact_key, artist_sort_key, id);
CREATE INDEX idx_music_album_artist_exact ON music(album_artist_exact_key, album_artist_sort_key, id);

-- 库内排序分页复合索引（keyset 分页）
CREATE INDEX idx_music_lib_title_key ON music(
    library_id,
    title_sort_key,
    title_script_bucket,
    title_script_local_key,
    id
);
CREATE INDEX idx_music_lib_artist_key ON music(
    library_id,
    artist_sort_key,
    artist_script_bucket,
    artist_script_local_key,
    id
);
CREATE INDEX idx_music_lib_album_key ON music(
    library_id,
    album_sort_key,
    album_script_bucket,
    album_script_local_key,
    id
);
CREATE INDEX idx_music_lib_year ON music(library_id, year, id);
CREATE INDEX idx_music_lib_genre ON music(library_id, genre, id);
CREATE INDEX idx_music_lib_letter ON music(library_id, artist_letter, id);
CREATE INDEX idx_music_lib_duration ON music(library_id, duration_ms, id);
CREATE INDEX idx_music_lib_play_count ON music(library_id, play_count, id);
CREATE INDEX idx_music_lib_random ON music(library_id, random_rank, id);

-- 专辑内排序索引
CREATE INDEX idx_music_album_track ON music(album, disc_number, track_number, id);

-- 聚合索引（专辑/艺术家 GROUP BY）
CREATE INDEX idx_music_lib_album_group_key ON music(
    library_id,
    album_sort_key,
    album_script_bucket,
    album_script_local_key,
    album_artist_sort_key,
    album_artist_script_bucket,
    album_artist_script_local_key,
    album,
    album_artist
);
CREATE INDEX idx_music_lib_artist_group_key ON music(
    library_id,
    artist_sort_key,
    artist_script_bucket,
    artist_script_local_key,
    artist
);

-- 来源过滤索引
CREATE INDEX idx_music_origin ON music(origin_type);

-- 全局排序索引（AllSongs 跨库查询）
CREATE INDEX idx_music_title_key ON music(
    title_sort_key,
    title_script_bucket,
    title_script_local_key,
    id
);
CREATE INDEX idx_music_artist_key ON music(
    artist_sort_key,
    artist_script_bucket,
    artist_script_local_key,
    id
);
CREATE INDEX idx_music_album_key ON music(
    album_sort_key,
    album_script_bucket,
    album_script_local_key,
    id
);
CREATE INDEX idx_music_year ON music(year, id);
CREATE INDEX idx_music_duration ON music(duration_ms, id);
CREATE INDEX idx_music_random ON music(random_rank, id);

-- FTS5（多语言全文搜索，索引 *_norm 归一化列）
CREATE VIRTUAL TABLE music_fts USING fts5(
    title_norm, artist_norm, album_norm, album_artist_norm,
    content=music,
    content_rowid=rowid,
    tokenize="unicode61 remove_diacritics 2",
    prefix='2 3 4'
);

-- FTS5 同步触发器
CREATE TRIGGER music_fts_ai AFTER INSERT ON music BEGIN
    INSERT INTO music_fts(rowid, title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES (new.rowid, new.title_norm, new.artist_norm, new.album_norm, new.album_artist_norm);
END;

CREATE TRIGGER music_fts_ad AFTER DELETE ON music BEGIN
    INSERT INTO music_fts(music_fts, rowid, title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES ('delete', old.rowid, old.title_norm, old.artist_norm, old.album_norm, old.album_artist_norm);
END;

CREATE TRIGGER music_fts_au AFTER UPDATE OF title_norm, artist_norm, album_norm, album_artist_norm ON music BEGIN
    INSERT INTO music_fts(music_fts, rowid, title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES ('delete', old.rowid, old.title_norm, old.artist_norm, old.album_norm, old.album_artist_norm);
    INSERT INTO music_fts(rowid, title_norm, artist_norm, album_norm, album_artist_norm)
    VALUES (new.rowid, new.title_norm, new.artist_norm, new.album_norm, new.album_artist_norm);
END;

-- ============================================================================
-- music_lyrics 表
-- ============================================================================

CREATE TABLE music_lyrics (
    music_id TEXT PRIMARY KEY REFERENCES music(id) ON DELETE CASCADE,
    format TEXT NOT NULL DEFAULT 'plain',
    source TEXT NOT NULL DEFAULT 'embedded',
    raw_text TEXT NOT NULL DEFAULT '',
    raw_size INTEGER NOT NULL DEFAULT 0,
    content_hash TEXT NOT NULL DEFAULT '',
    parse_status TEXT NOT NULL DEFAULT 'empty',
    last_error TEXT NOT NULL DEFAULT '',
    sidecar_path TEXT NOT NULL DEFAULT '',
    sidecar_mtime_ms INTEGER NOT NULL DEFAULT 0,
    sidecar_size INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);

-- ============================================================================
-- artist_avatar 表
-- ============================================================================

CREATE TABLE artist_avatar (
    artist TEXT PRIMARY KEY,
    avatar_cover_hash TEXT NOT NULL DEFAULT ''
);

-- ============================================================================
-- library 表
-- ============================================================================

CREATE TABLE library (
    id TEXT PRIMARY KEY,
    path TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT '',
    parent_id TEXT REFERENCES library(id) ON DELETE SET NULL,

    -- 统计缓存
    music_count INTEGER NOT NULL DEFAULT 0,
    children_count INTEGER NOT NULL DEFAULT 0,
    total_size INTEGER NOT NULL DEFAULT 0,

    -- 管理字段
    enabled BOOLEAN NOT NULL DEFAULT 1,
    shared BOOLEAN NOT NULL DEFAULT 0,
    is_scanning BOOLEAN NOT NULL DEFAULT 0,
    scrape_ready BOOLEAN NOT NULL DEFAULT 1,
    is_default BOOLEAN NOT NULL DEFAULT 0,
    last_scanned INTEGER,
    source TEXT,                           -- JSON: ContentSource
    cover_hash TEXT NOT NULL DEFAULT ''
);

CREATE INDEX idx_library_path ON library(path);
CREATE INDEX idx_library_parent ON library(parent_id);

-- library.music_count 触发器（增量维护）
CREATE TRIGGER trg_music_insert AFTER INSERT ON music
WHEN NEW.library_id IS NOT NULL
BEGIN
    UPDATE library SET music_count = music_count + 1 WHERE id = NEW.library_id;
END;

CREATE TRIGGER trg_music_delete AFTER DELETE ON music
WHEN OLD.library_id IS NOT NULL
BEGIN
    UPDATE library SET music_count = music_count - 1 WHERE id = OLD.library_id;
END;

CREATE TRIGGER trg_music_update_library AFTER UPDATE OF library_id ON music
WHEN OLD.library_id IS NOT NEW.library_id
BEGIN
    UPDATE library SET music_count = music_count - 1
    WHERE id = OLD.library_id AND OLD.library_id IS NOT NULL;
    UPDATE library SET music_count = music_count + 1
    WHERE id = NEW.library_id AND NEW.library_id IS NOT NULL;
END;

-- ============================================================================
-- music_list 表（统一播放列表 + 歌单）
-- ============================================================================

CREATE TABLE music_list (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,                    -- 'queue' | 'collection'
    name TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL DEFAULT '',
    cover TEXT NOT NULL DEFAULT '',
    creator TEXT NOT NULL DEFAULT '',

    -- 内容来源
    source_type TEXT NOT NULL DEFAULT 'explicit',
    source_filter TEXT,                    -- JSON

    -- 排序
    sort_by TEXT NOT NULL DEFAULT 'sort_order',
    sort_order_dir TEXT NOT NULL DEFAULT 'asc',
    baseline_revision INTEGER NOT NULL DEFAULT 0,

    -- 仅 collection
    shared BOOLEAN NOT NULL DEFAULT 0,
    source_mode TEXT,
    source_data TEXT,                      -- JSON: ContentSource

    -- 统计
    music_count INTEGER NOT NULL DEFAULT 0,
    is_visible BOOLEAN NOT NULL DEFAULT 1
);

CREATE INDEX idx_ml_kind ON music_list(kind);
CREATE INDEX idx_music_list_favorited_visible
    ON music_list(source_mode, is_visible)
    WHERE source_mode = 'Favorited';

CREATE TABLE musiclist_revision (
    musiclist_id TEXT PRIMARY KEY REFERENCES music_list(id) ON DELETE CASCADE,
    revision_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

-- ============================================================================
-- list_music（统一 junction 表）
-- ============================================================================

CREATE TABLE list_music (
    entry_id TEXT PRIMARY KEY,
    list_id TEXT NOT NULL REFERENCES music_list(id) ON DELETE CASCADE,
    music_id TEXT NOT NULL,
    sort_order INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX idx_lm_list_order ON list_music(list_id, sort_order);
CREATE INDEX idx_lm_music ON list_music(music_id);
CREATE INDEX idx_lm_list_entry ON list_music(list_id, entry_id);

-- ============================================================================
-- queue_working_order（Queue 当前工作顺序）
-- ============================================================================

CREATE TABLE queue_working_order_meta (
    queue_id TEXT PRIMARY KEY REFERENCES music_list(id) ON DELETE CASCADE,
    current_epoch INTEGER NOT NULL DEFAULT 0,
    authority_revision INTEGER NOT NULL DEFAULT 0,
    origin TEXT NOT NULL DEFAULT 'baseline_mirrored',
    current_base_kind TEXT NOT NULL DEFAULT 'default_baseline',
    baseline_revision INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE queue_working_order_entry (
    queue_id TEXT NOT NULL REFERENCES music_list(id) ON DELETE CASCADE,
    epoch INTEGER NOT NULL,
    rank INTEGER NOT NULL,
    entry_id TEXT NOT NULL REFERENCES list_music(entry_id) ON DELETE CASCADE,
    PRIMARY KEY (queue_id, epoch, entry_id),
    UNIQUE (queue_id, epoch, rank)
);

CREATE INDEX idx_qwo_entry_window ON queue_working_order_entry(queue_id, epoch, rank);
CREATE INDEX idx_qwo_entry_id ON queue_working_order_entry(entry_id);

-- ============================================================================
-- queue_sorted_baseline（Queue 非默认排序基线）
-- ============================================================================

CREATE TABLE queue_sorted_baseline_meta (
    queue_id TEXT PRIMARY KEY REFERENCES music_list(id) ON DELETE CASCADE,
    current_revision INTEGER NOT NULL DEFAULT 0,
    sort_field TEXT NOT NULL DEFAULT 'sort_order',
    sort_order_dir TEXT NOT NULL DEFAULT 'asc',
    baseline_revision INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE queue_sorted_baseline_entry (
    queue_id TEXT NOT NULL REFERENCES music_list(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    rank INTEGER NOT NULL,
    entry_id TEXT NOT NULL REFERENCES list_music(entry_id) ON DELETE CASCADE,
    PRIMARY KEY (queue_id, revision, entry_id),
    UNIQUE (queue_id, revision, rank)
);

CREATE INDEX idx_qsb_entry_window ON queue_sorted_baseline_entry(queue_id, revision, rank);
CREATE INDEX idx_qsb_entry_id ON queue_sorted_baseline_entry(entry_id);

-- ============================================================================
-- queue_playback_state（Queue 级播放顺序状态）
-- ============================================================================

CREATE TABLE queue_playback_state (
    queue_id TEXT PRIMARY KEY REFERENCES music_list(id) ON DELETE CASCADE,
    order_mode TEXT NOT NULL DEFAULT 'sequential',
    current_entry_id TEXT REFERENCES list_music(entry_id) ON DELETE SET NULL,
    last_entry_id TEXT REFERENCES list_music(entry_id) ON DELETE SET NULL,
    shuffle_seed INTEGER,
    shuffle_base_kind TEXT
);

CREATE INDEX idx_qps_current_entry ON queue_playback_state(current_entry_id);
CREATE INDEX idx_qps_last_entry ON queue_playback_state(last_entry_id);

-- music_list.music_count 触发器
CREATE TRIGGER trg_lm_insert AFTER INSERT ON list_music
BEGIN
    UPDATE music_list SET music_count = music_count + 1 WHERE id = NEW.list_id;
END;

CREATE TRIGGER trg_lm_delete AFTER DELETE ON list_music
BEGIN
    UPDATE music_list SET music_count = music_count - 1 WHERE id = OLD.list_id;
END;

-- ============================================================================
-- 响度信息
-- ============================================================================

CREATE TABLE loudness (
    music_hash TEXT PRIMARY KEY,
    data TEXT NOT NULL
);

-- ============================================================================
-- 共享内容订阅者
-- ============================================================================

CREATE TABLE content_subscribers (
    content_type TEXT NOT NULL,
    content_id TEXT NOT NULL,
    subscriber_endpoint_id TEXT NOT NULL,
    subscribed_at INTEGER NOT NULL,
    PRIMARY KEY (content_type, content_id, subscriber_endpoint_id)
);

CREATE INDEX idx_subscribers_endpoint ON content_subscribers(subscriber_endpoint_id);

-- ============================================================================
-- 离线待重试操作队列
-- ============================================================================

CREATE TABLE pending_operations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    endpoint_id TEXT NOT NULL,
    operation TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    retry_count INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX idx_pending_ops_endpoint ON pending_operations(endpoint_id);

-- 为 find_endpoints_for_covers 查询提供部分索引
CREATE INDEX IF NOT EXISTS idx_music_cover_hash_remote
    ON music(cover_hash)
    WHERE cover_hash != '' AND origin_type = 'Remote';
