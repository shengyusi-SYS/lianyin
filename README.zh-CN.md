<h1 align="center"><img src="crates/frontend/assets/icons/lianyin-icon.svg" width="42" align="absmiddle" alt=""> 涟音LianYin</h1>

<p align="center">给喜欢存歌的人做的跨平台音乐播放器<br>
  <strong>多源曲库 · 跨设备串流 · 多房间同步</strong></p>

<p align="center">
  <a href="https://lianyin.eztools.fun/zh-cn/#download"><strong>下载</strong></a> ·
  <a href="BUILDING.md">构建单机版</a> ·
  <a href="https://lianyin.eztools.fun/zh-cn/manual">手册</a> ·
  <a href="README.md">English</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/lianyin-zh-CN-dark.jpg">
    <img src="assets/lianyin-zh-CN-light.jpg" width="100%" alt="涟音LianYin 界面示意。电脑上是专辑封面墙，手机上是播放队列，平板上正在播放《纸船入海》">
  </picture>
</p>

<p align="center">
  <strong>电脑上存歌，手机上点歌，平板上播放。</strong><br>
  <a href="https://downloads.lianyin.eztools.fun/lianyin-releases/media/lianyin.mp4">▶ 看三台设备同步播放</a>
</p>

> [**v0.11.0**](https://github.com/shengyusi-SYS/lianyin/releases/tag/v0.11.0)　整轨 FLAC 可以按 CUE 无损分轨，两台音箱可以分别播放左右声道。新增 APE、WavPack 和 DSD 支持。

## 从手机点歌到多房间同步

官方完整版可以把你手边的几台设备连起来。**哪台存歌、哪台点歌、哪台播放，都由你选。** 家里有台存歌的电脑，就不用另搭音乐服务器。

- **跨设备串流**　用手机听电脑或 NAS 里的歌，边听边缓存。常听的歌可以单独保存在手机上。
- **遥控与音频输出共享**　手机能遥控电脑播放、切歌、调音量，也能选用其他设备共享的音箱。
- **播放转移**　从耳机换到客厅音箱，播放进度和队列一起转过去。想让两边各留一份，也能复制队列。
- **多房间同步**　把客厅和书房的音箱加入[同一个播放区域](https://lianyin.eztools.fun/zh-cn/manual?edition=gui#synchronized-mode)，两边就能同步放歌。分成两个区域，就能各听各的。

### 配对、共享和一起听

涟音会自动发现同一局域网里的设备，也可以用手机扫码查找。核对两边的六位数字，就能[完成配对](https://lianyin.eztools.fun/zh-cn/manual?edition=gui#pair-devices)。跨网时，涟音会自动尝试 NAT 穿透，建立端到端加密的 P2P 直连，不用自己配 VPN 或端口转发。

- **一起点歌**　邀请家人加入同一个播放区域，大家轮流加歌。谁能控制播放、编辑队列或使用音箱，都能按设备设置。
- **共享与订阅**　[分享曲库、歌单和电台](https://lianyin.eztools.fun/zh-cn/manual?edition=gui#share-music)后，朋友能订阅曲库、收藏歌单，随时获取更新，或另存一份歌单自己编辑。

## 一次搜索，找遍你的曲库

[本地文件夹](https://lianyin.eztools.fun/zh-cn/manual?edition=gui#local-music)、挂载的 NAS 目录、WebDAV 和 Navidrome 都能接入。文件留在原处，就能跨库搜歌名、歌手和专辑，支持模糊匹配、拼音和首字母。

- **自动整理曲目资料**　涟音会从不同来源补齐缺失的曲目信息，保留你手动改过的内容。
- **一首歌，多个音源**　同一首歌的 MP3 和 FLAC 可以合并显示，两个文件都留着。一个音源不可用时，涟音会自动尝试另一个。现场版和录音室版也能手动分开。
- **整轨 FLAC 无损分轨**　把 CUE 曲目表和整轨 FLAC 放在同一目录，就能按曲目拆成单曲，导入主库。
- **沿用已有歌单**　可以[整批导入 M3U、M3U8 歌单](https://lianyin.eztools.fun/zh-cn/manual?edition=gui#music-lists)，给歌单换上自己挑的封面，也能导出为 M3U8。

## 日常听歌

- **直接打开文件**　从文件管理器选几首歌或一份 M3U / M3U8 清单，打开就能听，不会自动导入主库。
- **多条播放队列**　每个区域都能建多条队列。听着专辑，也可以在另一条队列里挑歌、拖动排序，排好了再存成歌单。
- **歌词和译文**　歌词支持逐字高亮、多语言译文和自定义字体。全屏播放页随封面取色，还能开启动态水面倒影。
- **电台与直播**　保存常听的电台和直播流，支持音频直链、M3U、PLS 和 HLS。

## 从源文件到每一台音箱

通过**声道映射**，可以让两台音箱分别播放左、右声道，也能给多声道设备逐路指定输出。

![左右声道分配示意。两台音箱分别播放《纸船入海》的左声道和右声道](assets/channels-zh-CN.jpg)

- **音频格式**　支持 FLAC、MP3、WAV、AAC、ALAC、Opus、Ogg Vorbis、AIFF、APE、WavPack 和 DSD。跨设备播放这些格式时也能拖动进度条。
- **音质与传输**　采用 32 位浮点处理，支持 24 位无损播放。跨设备时可[优先传原文件](https://lianyin.eztools.fun/zh-cn/manual?edition=gui#sync-modes)，也可以传未压缩的 PCM，或用 Opus 节省带宽。
- **音频链路**　查看哪台设备提供音源、哪台负责控制，音频经过哪些转换，最后以什么格式输出。

<details>
<summary>查看 APE、DSD 等格式的播放规格</summary>

| 格式 | 支持范围 |
| --- | --- |
| APE | 3.95 及以上，单声道或双声道 |
| WavPack | 无损 PCM（.wv） |
| DSF / DFF | 未压缩双声道 DSD64、DSD128，播放时转换为 88.2 kHz PCM |
| M4A / M4B | AAC、ALAC，支持高采样率 |
| MKA / WebA | 可独立定位的音轨 |

</details>

## 接入其他播放器、脚本和 AI 助手

[命令行版](https://lianyin.eztools.fun/zh-cn/manual?edition=cli#cli-session)可以常驻在 NAS 或树莓派上，还能[用另一台设备帮它激活](https://lianyin.eztools.fun/zh-cn/manual?edition=cli#account-access)。CLI 也能控制桌面版，方便脚本和 AI 助手搜歌、切歌、调音量，指定在哪个房间播放。

**继续用熟悉的播放器选歌。** 通过插件或脚本，把播放地址或 PCM 音频交给涟音，就能在多台设备上同步播放。发送端还可以一起传入曲名、歌手、封面和进度。

**插播语音提醒。** 家里的自动化脚本可以通过本机 HTTP 接口或命令行，在指定房间播报提醒，播完后音乐自动恢复。下面这条命令会把提醒发到「客厅」。

```sh
lianyinctl play --zone 客厅 \
  --file "提醒.wav" \
  --behavior overlay
```

## 下载完整版

| 安装 | 支持平台 |
| --- | --- |
| [播放器](https://lianyin.eztools.fun/zh-cn/#download) | Windows 和 Linux（x86_64）、macOS（Apple 芯片）、Android（arm64） |
| [命令行](https://lianyin.eztools.fun/zh-cn/manual?edition=cli#install) | Windows 和 Linux（x86_64）、macOS（Apple 芯片） |
| [Docker](https://lianyin.eztools.fun/zh-cn/manual?edition=cli#docker) | Linux（amd64 或 arm64），适合 NAS 和家用服务器 |

**本地播放免费，无需登录。** 新用户登录后可以开启 14 天的多设备互联试用，最多 3 台设备。

[支持者版](https://lianyin.eztools.fun/zh-cn/#early-access)抢先体验价为 US$19.99。一次购买，最多激活 10 台设备，覆盖 0.x 和 1.x 的多设备互联功能。

## 单机版源码

涟音LianYin 用 Rust 编写，跨平台界面基于 Bevy 游戏引擎。按照[构建指南](BUILDING.md)可以运行单机版桌面应用或命令行工具。[UI 工作台](UI.md)自带示例数据，方便单独调试控件和页面。

<details>
<summary>涟音用到的开源 Bevy 组件</summary>

- [bevy_ui_scroll](https://github.com/shengyusi-SYS/bevy_ui_scroll) 处理滚轮、触摸惯性和滚动吸附。
- [bevy_ui_virtual_list](https://github.com/shengyusi-SYS/bevy_ui_virtual_list) 在滚动长列表时复用可见行。
- [bevy_ui_router](https://github.com/shengyusi-SYS/bevy_ui_router) 管理页面切换、返回和滚动位置。
- [bevy_liquid_glass](https://github.com/shengyusi-SYS/bevy_liquid_glass_studio) 为界面提供实时折射与模糊效果。

</details>

从 v0.10.0 起，每次正式发版都会在 `main` 上更新单机版源码。[Releases](https://github.com/shengyusi-SYS/lianyin/releases) 中的 **Source code** 对应单机版，官方安装包则包含多设备互联功能。

单机版源码采用 [GPL-3.0-only](LICENSE)。本页的产品介绍和 `assets/` 中的宣传图不在该许可范围内。官方完整版由私有源码构建，适用[单独的使用条款](https://lianyin.eztools.fun/zh-cn/legal#terms)。

日常开发在私有仓库进行，目前不接收 PR。有什么建议，或是哪里用着不顺手，欢迎到 [Issues](https://github.com/shengyusi-SYS/lianyin/issues) 聊聊。

---

<p align="center">
  <a href="https://lianyin.eztools.fun/zh-cn/">官网</a> ·
  <a href="https://github.com/shengyusi-SYS/lianyin/releases/latest">更新日志</a> ·
  <a href="mailto:contact@lianyin.eztools.fun">邮件联系</a> ·
  <a href="https://lianyin.eztools.fun/zh-cn/legal#privacy">隐私说明</a>
</p>
