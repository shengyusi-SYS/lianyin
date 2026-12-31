# 音乐库、主页、歌曲、专辑、艺术家相关页面

# 通用加载/占位
loading = 加载中...
library-detail-allsubtree-loading = 正在准备整个库的播放内容...
library-detail-allsubtree-failed = 无法播放整个库，请重试
library-detail-remote-read-started = 正在请求远端库...
library-detail-remote-read-progress = 正在加载远端库：已加载 {$loaded} / {$total} 首
library-detail-remote-read-timeout = 远端库加载超时：已加载 {$loaded} / {$total} 首
library-detail-remote-read-failed = 远端库加载失败：{$reason}

# 导航栏
app-name = 涟音
nav-home = 主页
nav-songs = 音乐
nav-albums = 专辑
nav-artists = 艺术家
nav-library = 音乐库
nav-playlists = 播放列表
nav-musiclists = 歌单
nav-settings = 设置
nav-queue = 队列
nav-connection = 连接
music-index-songs = 我的音乐
music-index-track-count = { $count } 首
music-index-library-empty = 暂无音乐库
music-index-collections-empty = 暂无歌单
music-index-collected-empty = 暂无已收录曲目
music-index-songs-empty = 暂无曲目
music-index-update = 有更新
music-index-preview-unavailable = 预览暂不可用
connection-devices-and-outputs = 设备与输出
connection-output-count = { $count } 个输出
connection-network-unavailable = 网络不可用
connection-outputs-unavailable = 输出不可用
connection-devices = 设备
connection-back = 返回连接
connection-regions = 播放区域
connection-outputs = 音频输出
connection-add-device = 添加设备
connection-device-list = 设备列表
connection-pending = 待处理
connection-pending-total = 待处理 { $count }
connection-pending-pairing = 配对请求
connection-pending-access = 访问授权请求
connection-pending-activation = 协助激活请求
connection-pending-device-count = { $count } 项设备请求
connection-pending-devices = 设备请求
connection-pending-count = { $count } 项
connection-pending-zone-join = { $peer } 申请加入「{ $zone }」
connection-pending-provider-join = { $zone }的输出请求
connection-pending-output-claims = 输出占用请求
connection-system-output = 系统默认输出
connection-no-output = 尚未添加音频输出
connection-paired-device-count = { $count } 台已配对
connection-device-pairing-pending = { $name } · 等待配对
connection-current-region = 当前区域
connection-no-current-region = 未选择播放区域
connection-view-only = 仅查看
connection-zone-unavailable = 区域所在设备离线
connection-zone-details = 区域详情
connection-zone-more = 区域更多操作
connection-zone-select-here = 切换到此区域
connection-output-view = 查看
connection-zone-local-host = 在本机运行
connection-zone-host = 运行客户端
connection-switch-zone = 切换区域
connection-zone-selected = 已选中
connection-region-name = 区域名称
connection-region-name-required = 请输入区域名称
connection-create-region = 新建播放区域
connection-create-sync = 播放方式 · 同步
connection-region-placeholder = 例如，客厅
connection-create-submit = 创建区域
connection-create-submit-with-outputs = 创建并添加输出
connection-create-outputs-optional = 可稍后添加
connection-create-outputs-selected = 已选 { $count } 项
connection-create-outputs-empty = 暂无可添加的音频输出，可先创建区域。
connection-create-outputs-unavailable = 暂时无法读取音频输出，可先创建区域。
connection-create-outputs-progress = 已选输出
connection-create-continue-later = 稍后继续
connection-create-failed = 未能新建区域，请重试。
connection-setup-finish = 完成
connection-setup-back = 返回选择
connection-sync-setup = 设置同步播放
connection-create-for-output = 用另一台设备的音箱播放
connection-join-for-control = 控制另一台设备的播放区域
nav-search-placeholder = 搜索歌曲、歌手、专辑（支持拼音、首字母）

status-online = 在线
status-offline = 离线

# 主页
home-title = 主页
home-retry-play = 重试播放
home-pause = 暂停播放
home-resume = 继续播放
home-play = 开始播放
home-interrupted = 音源中断
home-connect = 连接设备
home-welcome = 从你的音乐开始
home-my-music = 我的音乐
home-shortcuts = 快捷入口
home-shortcut-pair = 设备配对
home-shortcut-add = 添加音乐
home-action-activate = 登录激活
home-albums-next = 换一组
home-view-album = 查看专辑
home-album-preview-close = 关闭专辑预览
home-album-preview-count = { $count } 首歌曲
home-album-preview-more = 加载更多曲目
home-albums-retry = 重试加载专辑
home-albums-load-failed = 暂时无法加载专辑
home-section-remote-clients = 远程客户端
home-section-recent = 最近播放
home-section-library = 音乐库
home-section-musiclists = 歌单
home-action-pair = 配对远程客户端
home-action-add-library = 添加音乐库
home-action-import-musiclist = 导入歌单
home-more-manage = 管理 →
home-more-view-all = 查看全部 →
home-empty-no-recent = 暂无播放记录
home-empty-no-recent-hint = 播放音乐后将在此显示最近播放
home-empty-no-libraries = 还没有添加音乐库
home-empty-no-libraries-hint = 前往音乐库页面添加本地音乐文件夹
home-empty-no-clients = 暂无已连接的远程客户端
home-empty-no-clients-hint = 在设置 → 网络中添加和管理远程客户端
home-clients-load-failed-title = 远程客户端加载失败
home-clients-load-failed-desc = 网络可用后可重试加载此区域。
home-clients-load-retry = 重试

# 音乐库列表页
library-title = 音乐库
library-refresh = 扫描
library-add = 添加
library-add-failed = 无法添加音乐库：{$reason}
library-scan-summary-started = 已开始扫描 {$count} 个根音乐库
library-scan-summary-skipped-busy = 已跳过 {$count} 个忙碌中的根音乐库
library-scan-summary-partial = 已开始扫描 {$accepted} 个根音乐库，跳过 {$skipped} 个忙碌中的根音乐库
library-scrape-error = 刮削错误：{$reason}
library-stat-libraries = 音乐库
library-stat-folders = 文件夹
library-stat-songs = 歌曲
library-stat-shared = 已共享
library-settings-filter-duplicates = 按音乐库顺序过滤重复音乐
library-settings-auto-download = 保存远程音乐到歌单时自动下载到主库
library-tab-local = 本地
library-tab-favorites = 已订阅
library-tab-live = 电台与直播
library-location-local = 本机
library-location-shared = 远程共享
library-shared-devices-empty = 暂无远程共享
library-device-offline = 设备离线
library-browse = 浏览
library-section-local = 文件夹与媒体库
library-section-favorites = 订阅的音乐库
library-section-shared = 共享音乐库
library-shared-device-unavailable = 此共享设备暂不可用
library-location-count = { $count } 个音乐库
library-live-count = { $count } 个来源
library-device-count = { $count } 台设备
library-favorites-empty-title = 还没有订阅的音乐库
library-favorites-empty-hint = 在远端音乐库详情中订阅。
library-empty-title = 还没有添加音乐库
library-default-path = 内部路径
music-song-unavailable = 该曲目暂不可用
music-song-read-failed = 无法读取曲目信息
music-song-quality = 音质

# 音乐库详情页
library-detail-no-context = 未提供音乐库上下文
library-detail-load-failed = 加载失败
library-detail-back = 返回
library-detail-info = 音乐库详情
library-detail-tracks = 曲目
library-detail-play-current = 播放当前目录
library-detail-empty-folder = 该文件夹暂无内容
library-actions-title = 音乐库操作
library-root-stat-total = 全部歌曲
library-root-stat-direct = 当前目录
library-root-stat-completed = 元数据已读取
library-root-stat-failed = 读取失败
library-delete-title = 移除音乐库
library-delete-confirm = 确定要移除音乐库“{ $name }”吗？原文件、收藏、歌单和播放列表会保留。
library-delete-confirm-busy = 确定要移除音乐库“{ $name }”吗？本次扫描或更新会结束，原文件、收藏、歌单和播放列表会保留。
library-remove-action = 移除
library-remove-root-busy = 音乐库正在扫描或刮削，请在扫描或刮削完成后重试

# 远程库空状态
library-remote-empty = { $name } 没有共享音乐库

# 回退占位
library-unknown-album = 未知专辑
library-unknown-artist = 未知艺术家

# 全部音乐
songs-filter = 筛选曲目、艺术家或专辑
songs-title = 已收录
songs-empty-title = 暂无音乐
songs-empty-hint = 当前音乐库中还没有可显示的曲目

# 专辑
albums-title = 专辑
albums-empty-title = 暂无专辑
albums-empty-hint = 当前音乐库中还没有可显示的专辑
album-detail-no-description = 暂无专辑简介
album-detail-play-all = 播放全部
album-detail-shuffle = 随机播放
album-detail-all-songs = 所有歌曲

# 艺术家
artists-title = 艺术家
artists-empty-title = 暂无艺术家
artists-empty-hint = 当前音乐库中还没有可显示的艺术家
artist-detail-no-description = 暂无艺术家简介
artist-detail-play-all = 播放全部
artist-detail-shuffle = 随机播放
artist-detail-all-songs = 所有歌曲

library-default-name = 主库


catalog-primary-release = 主要发行
catalog-participation-release = 参与发行
catalog-known-release-positions = 已知 { $known } 个曲目位置 / 标注共 { $expected } 首


catalog-window-load-failed = 目录内容加载失败，请重试。

# External source connection and repair
external-source-add = 添加音乐库
library-import-cue = CUE 分轨
library-import-cue-hint = 将整轨 FLAC 拆成单曲，保留原文件
library-import-cue-confirm = 导入主库
library-cue-view = 查看主库
library-cue-manage = 管理主库
library-cue-scan-busy = 分轨已保存，主库正在扫描
library-cue-importing = 正在分轨…
library-cue-imported = 分轨已保存到主库
library-cue-reused = 主库中已有这些分轨
library-cue-rescan = 分轨已保存，请重新扫描主库
library-cue-invalid = 无法分轨，请检查 CUE 是否只引用同目录的一个 FLAC 文件
library-cue-main-unavailable = 主库不可用
library-cue-conflict = 已有分轨不完整，未覆盖原文件
library-cue-failed = 分轨失败，请检查原文件和主库可用空间
external-source-folder = 本地文件夹
external-source-network-folder = 网络文件夹
external-source-directory = 文件夹
library-resource-location = 资源位置
library-resource-location-local = 本地
library-location-network = 网络
library-initial-scan-failed = 已添加音乐库，首次扫描未启动，请重新扫描
external-source-navidrome = Navidrome
external-source-webdav = WebDAV
external-source-auth = 更新连接密码
external-source-password = 密码
external-source-name = 显示名称
external-source-name-hint = 默认使用服务器名称
external-source-optional = 选填
external-source-url = 服务地址
external-source-username = 用户名
external-source-check = 检查连接
external-source-save = 保存
external-source-connect = 添加来源
external-source-bound = 已添加
external-source-all = 全部音乐库
external-source-all-hint = 合并为一个音乐库，使用连接名称
external-source-ready = 连接成功
external-source-saved = 认证信息已保存。
external-source-failed = 操作失败
external-source-scope-selected = 已选择音乐目录。

external-source-error-authentication = 认证失败
external-source-error-forbidden = 无权访问
external-source-error-missing = 服务或目录不存在
external-source-error-address = 地址无效
external-source-error-timeout = 连接或读取超时
external-source-error-connection = 连接失败
external-source-error-network = 传输失败
external-source-error-webdav = WebDAV 响应无效
external-source-error-navidrome = Navidrome 响应无效
external-source-error-redirect = 地址发生跳转（HTTP { $status }）
external-source-error-http = 请求失败（HTTP { $status }）
external-source-connect-select = 连接并选择
external-source-new-connection = 连接数据源
external-source-new-webdav = 连接 WebDAV
external-source-new-navidrome = 连接 Navidrome
external-source-select-library = 选择音乐库
external-source-add-selected = 添加所选音乐库
external-source-error-in-use = 此数据源仍被音乐库使用
library-basic-mode = 快速扫描
library-basic-mode-hint = 优先读取歌名和封面
library-auto-watch = 自动更新
library-scan-settings-error = 无法更新音乐库设置，请重试

library-watch-error = 自动监听不可用，可手动重新扫描
library-auto-watch-hint = 文件夹有变化时更新
library-external-auto-update = 自动更新
library-external-auto-update-hint = 启动时检查变化
library-update-action = 更新音乐库
library-update-failed = 无法更新音乐库，请重试
library-share-title = 共享音乐库
library-remove-library = 移除音乐库…
external-source-select = 选择
external-source-connected = 已连接的数据源
external-source-remove-connection = 移除连接
external-source-connect-folder = 连接并选择目录
external-source-connect-library = 连接并选择音乐库
library-card-songs = 首
library-card-folders = 个文件夹
library-card-scanning = 扫描中…
library-card-details = {$name}的详情

# Artist cards include all releases visible in their detail scope.
catalog-album-count = { $count } 张专辑
library-dialog-shared = 共享音乐库
library-dialog-subscribed = 已订阅
library-dialog-local-metadata = 本机元数据
library-dialog-rescan = 重新扫描
library-dialog-unsubscribe = 取消订阅
library-dialog-share-local = 在本机共享
library-dialog-load-failed = 暂时无法读取音乐库
library-dialog-retry = 重试

library-detail-unavailable = 这个音乐库暂时无法访问

# iOS 系统文件交接
ios-import-files = 导入音频文件
ios-import-copy-hint = 文件将复制到应用音乐，占用手机存储空间；之后不会跟随原文件更新。
ios-import-success = 已导入 { $count } 个文件，正在扫描。
ios-import-partial = 已导入 { $count } 个文件，{ $failed } 个未能读取；正在扫描已导入文件。
ios-import-scan-pending = { $failed ->
    [0] 已导入 { $count } 个文件，扫描未启动。请稍后在应用音乐库中重新扫描。
   *[other] 已导入 { $count } 个文件，{ $failed } 个未能读取；扫描未启动。请稍后在应用音乐库中重新扫描。
    }
ios-import-register-failed = { $failed ->
    [0] 已复制 { $count } 个文件，曲库未能登记。请添加文件夹“应用音乐”后扫描。
   *[other] 已复制 { $count } 个文件，{ $failed } 个未能读取；曲库未能登记。请添加文件夹“应用音乐”后扫描。
    }
ios-import-failed = 未能导入文件。请重新选择可读取的音频文件。

library-dialog-clean-data = 清理数据
library-scan-stop = 停止扫描
library-scan-stopping = 正在停止
library-scan-stopped-processing = 扫描已停止，正在处理资料
library-scan-stopped-rescan = 扫描已停止 · 重新扫描
library-scan-status-retry = 重读扫描状态
library-scan-status-failed = 无法读取扫描状态，请重试
library-scan-failed = 扫描失败 · 重新扫描
catalog-update-stopping = 正在停止更新

catalog-artist-count = { $count } 位艺术家

connection-switch-action = 切换

audio-cache-empty = 暂无完整缓存
audio-cache-clear = 清除此缓存
audio-cache-previous = 上一页
audio-cache-next = 下一页
audio-cache-count = { $count } 个文件

catalog-position-title = 版本与来源
catalog-position-disc = 碟
catalog-position-track = 轨
catalog-position-merge = 合并到…
catalog-position-split = 拆分
catalog-position-choose = 选择合并目标
catalog-position-merge-title = 合并版本
catalog-position-split-title = 拆分版本
catalog-position-query = 歌名、艺术家或专辑
catalog-position-no-target = 没有其他可合并的歌曲
catalog-position-prev = 上一页
catalog-position-next = 下一页
catalog-position-confirm-merge = 确认合并
catalog-position-confirm-split = 确认拆分
catalog-position-stale = 版本已变化，请重新选择
catalog-position-updated = 已更新本机版本关联
catalog-position-failed = 操作失败，请重试

audio-cache-empty-hint = 完整缓存的网络音频会显示在这里。
external-source-servers = 连接服务器
external-source-folder-hint = 本机或外接存储中的音乐
external-source-network-folder-hint = 已挂载到本机的 NAS、MusicFS 等目录
external-source-webdav-hint = 浏览服务器上的文件夹
external-source-navidrome-hint = 添加全部或单个音乐库
external-source-invalid-address = 请输入以 http:// 或 https:// 开头的服务地址。
external-source-local-destination = 新音乐库将添加到本机。
external-source-connecting = 正在连接…
