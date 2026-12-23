# 歌单、播放列表页

musiclist-title = 歌单
musiclist-create = 新建
musiclist-empty = 还没有收藏歌单
musiclist-share = 共享
musiclist-cover = 封面图
musiclist-select-image = 选择图片
musiclist-delete = 删除
music-item-add-to-musiclist = 添加到歌单
search-track-liked = 已加入喜欢
search-track-unliked = 已取消喜欢
music-item-play-next = 下一首播放
music-item-add-to-playlist = 添加到播放列表
search-playlist-target-picker-title = 添加到播放列表
search-playlist-target-loading = 正在加载播放列表…
search-playlist-position-label = 添加到
search-playlist-position-next = 下一首
search-playlist-position-end = 末尾
search-playlist-target-summary = 已选择：{ $zone } / { $queue }
search-playlist-target-unselected = 请选择播放列表
search-playlist-target-empty = 暂无可选播放列表
search-playlist-target-load-failed = 无法加载播放列表，请重试
search-playlist-target-success = 已添加到 { $zone } / { $queue }
search-playlist-target-failed = 添加失败，请重试
music-item-remove-from-queue = 移出播放列表
music-item-remove-from-musiclist = 移出歌单
musiclist-target-picker-title = 添加到歌单
musiclist-default-favorites = 喜欢的音乐
musiclist-target-picker-success = 已添加到歌单
musiclist-target-picker-failed = 添加到歌单失败，请重试
musiclist-entry-remove-failed = 移除条目失败，请重试
musiclist-entry-move-failed = 移动条目失败，请重试
musiclist-actions-title = { $name }
musiclist-sync = 更新
musiclist-unfavorite = 取消收藏

musiclist-tab-favorites = 收藏
musiclist-from-source = 来自 { $name }

playlist-empty-hint = 播放音乐后将自动生成播放列表
playlist-save-as-musiclist = 保存为歌单
playlist-save-as-musiclist-title = 将播放列表保存为歌单
playlist-save-as-musiclist-success = 已保存为歌单「{ $name }」
playlist-save-as-musiclist-failed = 保存为歌单失败，请重试
playlist-copy-to-zone = 复制到其他区域
playlist-copy-to-zone-success = 已复制「{ $name }」到 { $zone }
playlist-copy-to-zone-failed = 复制失败，请重试。
playlist-remove-pending = 随机顺序仍在生成中，暂时无法删除该条目
playlist-refresh-failed = 页面未能刷新，请重新进入后再试
playlist-sort-failed = 排序未完成，页面已刷新
playlist-remove-failed = 删除未完成，页面已刷新
playlist-move-failed = 移动未完成，页面已刷新
playlist-delete-failed = 播放列表状态可能已变化，请返回列表后检查
playback-loop-mode-change-failed = 切换播放循环模式失败，请稍后重试
playback-order-mode-change-failed = 切换播放顺序失败，请稍后重试
musiclist-save-from-playlist = 保存为歌单
musiclist-save-dialog-title = 将播放列表保存为歌单
musiclist-save-success = 已保存为歌单「{ $name }」
musiclist-save-failed = 保存为歌单失败，请重试
musiclist-save-queue-changed = 队列已变化，请确认刷新后的队列，再次点击保存。
musiclist-save-empty = 播放列表为空，无法保存为歌单
musiclist-save-missing = 播放列表不存在或已被删除

# 远程歌单
musiclist-no-remote = { $name } 暂未共享歌单

# 歌单弹窗
musiclist-new = 新建歌单
musiclist-delete-title = 删除歌单
musiclist-field-name = 歌单名称
musiclist-name-placeholder = 输入歌单名称
musiclist-name-required = 请输入歌单名称
musiclist-field-description = 描述
musiclist-description-placeholder = 添加公开描述...
musiclist-description-public-hint = 公开描述会随共享和收藏快照同步给其他设备。
musiclist-description-full-edition-hint = 如果在完整版中共享歌单，其他设备也能看到这段描述。
musiclist-delete-confirm = 确定要删除歌单「{ $name }」吗？此操作不可撤销。
musiclist-create-success = 已创建歌单「{ $name }」
musiclist-create-failed = 创建歌单失败，请重试

# 导入歌单
musiclist-import = 导入
musiclist-import-draft = 导入歌单
musiclist-import-confirm = 确认导入
musiclist-import-format = 格式
musiclist-import-format-value = { $format }
musiclist-import-format-m3u = M3U
musiclist-import-format-m3u8 = M3U8
musiclist-import-format-pls = PLS
musiclist-import-format-xspf = XSPF
musiclist-import-total-entries = 总条目数
musiclist-import-matched-entries = 可导入条数
musiclist-import-skipped-entries = 跳过条数
musiclist-import-count-value = { $count }
musiclist-import-skip-breakdown = 跳过原因
musiclist-import-skip-breakdown-item = { $reason }：{ $count }
musiclist-import-skipped-samples = 跳过样本
musiclist-import-skipped-sample-item = { $display } · { $reason }
musiclist-import-none = 无
musiclist-import-skip-not-in-library = 未在音乐库中找到
musiclist-import-skip-library-path-missing = 库内路径已失效
musiclist-import-skip-ambiguous-match = 存在多个候选
musiclist-import-skip-remote-url-unsupported = 暂不支持远程 URL
musiclist-import-skip-invalid-entry = 无法解析条目
musiclist-import-title-match-warning = 其中 { $count } 首按音乐名匹配，请确认数量
musiclist-import-confirm-summary = 仅导入确定匹配项；未确定项会被跳过。
musiclist-import-no-matches-library-empty = 请先将音乐加入曲库，再重新导入歌单。
musiclist-import-no-matches-library-nonempty = 没有可确定匹配的音乐；请先添加对应音乐或处理同名项后重试。
musiclist-import-result = 已导入 { $imported } 首，跳过 { $skipped } 条
musiclist-import-no-match = 未找到可导入的已入库歌曲
musiclist-import-unsupported-format = 当前仅支持导入 M3U 或 M3U8 文件
musiclist-import-hls-unsupported = 该 M3U8 文件看起来是 HLS 清单，暂不支持导入
musiclist-import-parse-failed = 歌单文件解析失败
musiclist-import-file-too-large = 歌单文件过大，无法导入
musiclist-import-file-missing = 选中的歌单文件不存在
musiclist-import-failed = 导入歌单失败
musiclist-import-confirm-failed = 确认导入失败，请重试
musiclist-import-cancel-failed = 取消导入失败，请重试
musiclist-import-library-changed = 曲库内容已变化，请重新导入歌单
musiclist-sync-updated = 已更新
musiclist-sync-partial = 部分更新完成（{ $resolved }/{ $total }）
musiclist-sync-already-latest = 已是最新
musiclist-sync-already-syncing = 正在更新
musiclist-sync-needs-retry = 更新未完成，请稍后重试
musiclist-sync-failed = 更新失败，请重试
musiclist-sync-refresh-failed = { $result }。详情刷新失败，请重新打开歌单详情
musiclist-favorite-access-revoked = 授权已撤销
musiclist-favorite-permission-denied = 权限不足
musiclist-favorite-source-deleted = 来源已删除
musiclist-favorite-not-shared = 已取消共享
musiclist-favorite = 收藏
musiclist-favorite-success = 已收藏
musiclist-favorite-failed = 收藏失败，请重试
musiclist-clone = 保存
musiclist-clone-success = 已保存为本地歌单
musiclist-clone-failed = 保存失败，请重试
musiclist-sync-source-offline = 来源离线
musiclist-sync-pending-subscribe = 等待订阅
musiclist-sync-state-synced = 已同步
musiclist-sync-state-partial = 部分同步（{ $resolved }/{ $total }）
musiclist-sync-state-dirty = 可更新
musiclist-sync-state-failed = 更新失败
musiclist-field-note = 备注
musiclist-note-placeholder = 添加本机私有备注...
musiclist-note-private-hint = 本机私有备注不会共享或同步。
musiclist-save-note = 确认
musiclist-detail = 详情
musiclist-detail-basic = 基础
musiclist-detail-sharing = 共享
musiclist-detail-favorite = 收藏
musiclist-detail-source = 来源
musiclist-detail-sync = 同步
musiclist-detail-refresh = 刷新
musiclist-detail-refresh-available = 可刷新
musiclist-detail-refresh-current = 已是最新
musiclist-detail-refresh-none = 无需刷新
musiclist-detail-refresh-unavailable = 不可刷新
musiclist-detail-revision = 版本
musiclist-detail-save-failed = 保存详情失败，请重试
musiclist-detail-save-continue = 本次提交已保存，后续编辑请再次保存
musiclist-detail-load-failed = 加载详情失败，请重试
musiclist-unfavorite-failed = 取消收藏失败，请重试
musiclist-share-update-failed = 更新共享状态失败，请重试
musiclist-export = 导出歌单
musiclist-export-hint = 仅导出文件名和音乐名，不包含音频；重新导入前需先将音乐加入曲库。
musiclist-export-success = 已导出到 { $path }
musiclist-export-partial-success = 已导出到 { $path }，跳过 { $count } 条
musiclist-export-not-exportable = 此歌单无法导出
musiclist-export-destination-required = 请选择导出目录
musiclist-export-destination-not-allowed = 无法导出到所选目录，请选择其他目录
musiclist-export-destination-unavailable = 所选目录不可用，请选择其他目录
musiclist-export-safe-filename-unavailable = 无法生成安全的导出文件名，请重命名歌单后重试
musiclist-export-file-commit-failed = 写入导出文件失败，请重试
musiclist-export-failed = 导出歌单失败，请重试
musiclist-empty-value = -

playlist-sort-unavailable-shuffle = 随机播放时无法排序

music-item-detail = 详情
music-item-fetch-cover = 获取封面
music-item-fetch-cover-failed = 暂时无法获取封面
music-detail-track-info = 歌曲资料
music-detail-track-more = 更多资料
music-detail-local-file = 本机文件
music-detail-file-info = 音频文件
music-detail-copy-info = 副本资料
music-detail-copy-title = 标题
music-detail-copy-artist = 艺术家
music-detail-copy-album = 专辑
music-detail-title = 曲目详情
music-detail-refresh = 刷新
music-detail-refreshing = 刷新中…
music-detail-load-failed = 未能读取曲目详情，请重试。
music-detail-refresh-failed = 刷新失败，请重试
music-detail-refresh-partial = 元数据已更新，部分附加信息未完成，可重试刷新
music-detail-name = 标题
music-detail-artist = 艺术家
music-detail-album = 专辑
music-detail-path = 文件路径
music-detail-format = 格式
music-detail-size = 大小
music-detail-duration = 时长
music-detail-sample-rate = 采样率
music-detail-bitrate = 码率
music-detail-album-artist = 专辑艺术家
music-detail-track = 曲目编号
music-detail-disc = 碟片编号
music-detail-year = 发行年份
music-detail-genre = 流派
music-detail-composer = 作曲
music-detail-lyricist = 作词
music-detail-language = 语言
music-detail-comment = 注释
music-detail-alias = 别名
music-detail-bpm = BPM
music-detail-isrc = ISRC
music-detail-publisher = 发行商
music-detail-copyright = 版权

musiclist-import-directory = 导入此文件夹
musiclist-import-directory-hint = 包含子文件夹中的 M3U/M3U8；仅匹配已入库音乐
musiclist-import-directory-read-failed = 无法读取此目录或文件
musiclist-import-batch-title = 批量导入歌单
musiclist-import-batch-scanning = 正在查找 M3U/M3U8 歌单…
musiclist-import-batch-preparing = 正在解析 { $done } / { $total } 个歌单…
musiclist-import-batch-importing = 正在导入 { $done } / { $total } 个歌单…
musiclist-import-batch-closing = 正在清理未导入的草稿…
musiclist-import-batch-empty = 此文件夹及子文件夹中没有 M3U/M3U8 歌单
musiclist-import-batch-preview = 找到 { $total } 个歌单，可导入 { $ready } 个。每个文件创建独立歌单，仅导入已匹配曲目。
musiclist-import-batch-confirm = 导入全部可用歌单
musiclist-import-batch-result = 已导入 { $imported } 个，零匹配跳过 { $skipped } 个，失败 { $failed } 个
musiclist-import-batch-counts = 匹配 { $matched } 首，跳过 { $skipped } 首
musiclist-import-batch-imported = 已导入
musiclist-import-batch-skipped = 零匹配跳过
musiclist-import-batch-cancelled = 已取消
musiclist-import-batch-incomplete = 部分目录或文件无法读取，扫描结果不完整；详情见下方

playlist-remove-incomplete = 已删除，但播放交接或附属更新尚未完成
playlist-delete-incomplete = 已删除，但播放交接或附属更新尚未完成

music-detail-file = 音频副本
music-detail-file-count = { $count } 份副本
music-detail-no-parameters = 暂无文件参数
music-detail-no-file-facts = 暂无参数和副本资料
music-detail-file-placeholder = 选择要查看的文件
music-detail-file-available = 文件可用
music-detail-file-unknown = 可用性待确认
music-detail-file-missing = 文件已缺失
music-detail-file-unavailable = 文件暂不可用
music-detail-file-none = 没有本机音频副本

catalog-update-title = 更新元数据
catalog-update-action = 更新元数据
catalog-update-auto = 自动更新元数据
catalog-update-subscribe = 订阅这个音乐库
catalog-update-error = 元数据更新未能完成，请重试
catalog-update-counts = 已取得 { $obtained } 首 · 采用 { $accepted } · 保留 { $kept } · 保护 { $protected }
catalog-update-fetching = 正在获取元数据…
catalog-update-reviewing = 等待处理变化
catalog-update-partial = 部分元数据更新失败
catalog-update-finished = 已更新
catalog-update-aborted = 本轮更新已中止，已收录和采用的元数据仍保留
catalog-update-source-unavailable = 来源当前不可用，可在上线后重新更新
catalog-update-source-changed = 来源已变化，请重新更新。
catalog-update-fetch-failed = 部分元数据未能取得，可重新更新
catalog-update-publish-failed = 更新未能完成，请重新更新。
catalog-update-cancelled = 本轮更新已取消
catalog-update-position = 第 { $index } / { $count } 首待处理曲目
catalog-update-previous = 上一首
catalog-update-next = 下一首
catalog-update-track-position = 第 { $current } / { $total } 首待处理曲目
catalog-update-protected = 批量采用远端时保留手动修改，可在这里单独选择。
catalog-update-current = 本地
catalog-update-incoming = 远端
catalog-update-value-unavailable = 暂时无法显示
catalog-update-empty = 空
catalog-update-accept = 采用远端
catalog-update-keep = 保留本地
catalog-update-accept-all = 全部采用远端
catalog-update-keep-all = 全部保留本地
catalog-update-close = 完成
catalog-update-group-title = 标题
catalog-update-group-artist = 艺术家
catalog-update-group-release = 专辑与发行信息
catalog-update-group-covers = 封面
catalog-update-group-genre = 流派
catalog-update-group-credits = 署名
catalog-update-group-language = 语言
catalog-update-group-comment = 备注
catalog-update-group-aliases = 别名
catalog-update-group-extra_tags = 其它标签
catalog-update-group-bpm = BPM
catalog-update-group-isrc = ISRC
catalog-update-group-publisher = 发行商
catalog-update-group-copyright = 版权信息
catalog-update-track-cover = 曲目封面
catalog-update-album-cover = 专辑封面
catalog-update-guessed-language = 推测语言

catalog-update-failed-children = { $name }：未能读取子库。
catalog-update-failed-pages = { $name }：部分曲目未能读取。
catalog-update-failed-details = { $name }：{ $count } 首曲目的详情读取失败。
catalog-update-failed-whole = { $name }：请重新更新此库或歌单。
catalog-update-retry = 重试受影响范围
catalog-update-retry-unavailable = 此重试已失效，请重新更新。

catalog-update-created-not-started = 内容已保存，但初次元数据更新未能启动。可从本机库或歌单重新发起更新。

music-detail-play-file = 播放此文件
music-detail-delete-file = 删除这一份文件

music-detail-delete-confirm = 仅删除选中的音频文件，保留歌曲资料、歌单和其他副本。

music-detail-retention-cache = 可回收音频缓存

music-detail-retention-long-term = 长期保留音频

music-detail-delete-deleted = 已删除选中的文件。

music-detail-delete-missing = 选中的文件已缺失。

music-detail-delete-changed = 选中的文件已变化，请检查后重试。

music-detail-delete-busy = 文件正在使用，请在播放或取得结束后重试。

music-detail-delete-failed = 无法删除选中的文件。
music-detail-delete-confirm-action = 确认删除

catalog-update-artists = 艺术家成员
catalog-update-credit = 署名
catalog-update-sort-name = 排序名
catalog-update-join-phrase = 连接词
catalog-update-version = 发行版本
catalog-update-release-date = 发行日期
catalog-update-original-date = 原始发行日期
catalog-update-track-total = 总曲数
catalog-update-disc-total = 总碟数
catalog-update-identifiers = 变更标识
catalog-update-unassigned-identifiers = 变更的未关联标识
catalog-update-no-distinct-identifiers = 此侧无额外标识
catalog-update-id-artist = 艺术家 ID
catalog-update-id-release = 发行 ID
catalog-update-id-release-group = 发行组 ID
catalog-update-id-recording = 录音 ID
catalog-update-id-release-track = 发行曲目 ID

catalog-update-stop = 停止本次更新

catalog-update-no-current = 没有可继续的更新，可重新更新。

catalog-update-view = 查看变化与结果

catalog-update-subscribed = 已订阅音乐库

catalog-update-open-local = 打开音乐库

catalog-update-ready = 可更新元数据

catalog-update-pending = 等待更新

catalog-update-registration-pending = 已保存订阅 · 等待来源登记

catalog-update-back-list = 返回变化列表

catalog-update-subscribed-deferred = 已订阅，元数据稍后更新
catalog-update-starting = 正在开始更新…
catalog-update-background = 正在后台更新
catalog-update-obtained = 已取得 { $count } 首元数据
catalog-update-pending-tracks = { $count } 首歌曲待处理
catalog-update-pending-groups = { $count } 处元数据变化
catalog-update-finished-short = 更新完成
catalog-update-stopped-short = 更新已停止
catalog-update-view-changes = 查看变化
catalog-update-view-details = 查看详情
catalog-update-stop-short = 停止更新
catalog-update-review-title = 待处理元数据
catalog-update-stat-obtained = 已取得
catalog-update-stat-accepted = 采用远端
catalog-update-stat-kept = 保留本地
catalog-update-stat-protected = 手动保留
catalog-update-selected-count = 已选 { $selected } / { $total } 项
catalog-update-finish-track = 完成本首
catalog-update-saving = 保存中…
catalog-update-scan-active = 更新中…
catalog-update-collapse = 收起
catalog-update-manually-edited = 手动改过
catalog-update-result-title = 更新详情

playlist-manage-title = 管理播放列表
playlist-manage-reorder = 调整播放列表顺序
playlist-manage-rename = 重命名 { $name }
playlist-manage-remove = 移除 { $name }
playlist-remove-others = 移除其它列表
playlist-remove-others-confirm = 移除其它列表会停止播放，是否继续？
playlist-manage-failed = 未能完成修改，请重试。
playlist-update-incomplete = 修改已应用，部分后续操作未完成。
playlist-manage-failed-items = 未能移除：{ $names }

musiclist-detail-retry = 重试
musiclist-detail-back = 返回
playlist-rename-conflict = 名称已改为「{ $name }」，请确认后重试
playlist-rename-target-removed = 正在改名的队列已被移除，已结束本次编辑。
playlist-copy-to-zone-changed = 队列已变化，请查看最新内容后重新复制。
playlist-copy-to-zone-denied = 需要获得目标区域的队列编辑权限。

playlist-sort-changed = 队列已变化，请查看最新顺序后重新排序。

metadata-updates-title = 元数据更新

metadata-updates-select-all = 全选

metadata-updates-keep = 保留现有

metadata-updates-accept = 采用更新

metadata-updates-empty = 没有待处理的更新

metadata-updates-failed = 部分更新未完成，请查看后重试。

metadata-updates-selected = 已选 { $count } 项
metadata-updates-preserve-manual = 保留手动修改
metadata-updates-pending = { $count } 项待处理

metadata-updates-view = 查看

metadata-updates-library = 音乐库

metadata-updates-musiclist = 歌单

metadata-updates-zone = 区域

metadata-updates-external = 外部来源

metadata-updates-item-summary = 来自 { $source } · { $count } 首待确认

metadata-updates-item-fetching = 来自 { $source } · 正在获取元数据…

metadata-updates-item-failed = 来自 { $source } · 部分内容未能更新

metadata-updates-source = 来自
metadata-updates-review-count = { $count } 首待确认
playlist-delete-title = 删除播放列表
playlist-delete-playing-confirm = 移除「{ $name }」会停止播放，是否继续？
playlist-copy-directory-incomplete = 未能加载全部播放区域。
playlist-copy-empty = 没有其他播放区域。可在「连接」中新建或加入区域。
playlist-search-clear = 清除筛选

music-detail-bit-depth = 位深
music-detail-cover-pending = 获取中…
music-detail-cover-retry = 获取失败，重试
music-detail-source-count = { $count } 个来源
music-detail-metadata-only = 仅资料
music-detail-moving = 移入
music-detail-splitting = 拆出
music-detail-remaining = 留在原曲
music-detail-keep-target = 保留
music-detail-merge-note = 合并后在本机显示为一首歌，原文件不变。
music-detail-split-note = 拆出后在本机单独显示，原文件不变。
music-detail-association-only = 资料不同，合并后以目标歌曲为准。原文件不变。
music-detail-cache-clear-confirm = 仅清除此播放缓存，保留主库文件、歌曲资料和歌单。
music-detail-cache-cleared = 已清除此播放缓存。
music-detail-link-existing = 关联主库已有文件
music-detail-linked-existing = 已关联主库已有文件
catalog-version-files = { $count } 个文件
catalog-version-available = { $count } 个可用
musiclist-import-unmatched-subset = 其中未在库中找到

playlist-copy-description = 在目标区域新建队列，不影响当前播放。
playlist-copy-unavailable = 暂不可用
playlist-copy-no-access = 无队列编辑权限
playlist-copy-preparing = 准备中
playlist-copy-action = 复制
playlist-copy-submitting = 正在复制…
playlist-copy-retry = 重试
playlist-copy-partial = 已复制到 { $zone }，部分后续操作未完成。
playlist-copy-revoked = 「{ $zone }」已不可编辑，未复制。
musiclist-target-like-unavailable = 暂时无法读取喜欢状态，仍可添加到其他歌单。
search-playlist-target-submitting = 正在添加…
musiclist-view-list = 切换到列表视图
musiclist-view-covers = 切换到封面视图
musiclist-read-only = 只读
musiclist-tracks-empty = 歌单中暂无歌曲
