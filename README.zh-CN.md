<p align="center">
  <a href="https://lianyin.eztools.fun/zh-cn/">
    <img src="assets/lianyin_brand.png" alt="涟音 LianYin" width="600">
  </a>
</p>

# 涟音 LianYin

中文 · [English](README.md) · [官方网站](https://lianyin.eztools.fun) · [下载体验](https://lianyin.eztools.fun/zh-cn/#download) · [使用手册](https://lianyin.eztools.fun/zh-cn/manual)

**单机版源码** · [构建指南](BUILDING.md) · [UI 开发指南](UI.md) · [GPL-3.0-only](LICENSE)

单机版可管理和播放本机、挂载目录、WebDAV 和 Navidrome 中的音乐，可通过桌面界面或命令行操作。

从 v0.10.0 起，每次正式发版时，我们都会在本仓库的 `main` 分支更新一次单机版源码快照。日常开发在私有仓库进行。你可以直接克隆本仓库，也可以按版本标签查看源码和比较改动。

[Releases](https://github.com/shengyusi-SYS/lianyin/releases) 中的 **Source code** 归档对应该版本的单机版源码。官方完整版请下载安装包，公开源码无法构建其中的多设备功能。

欢迎通过 [Issues](https://github.com/shengyusi-SYS/lianyin/issues) 反馈问题和建议，目前不接收 PR。

## 官方完整版

以下多设备功能和购买说明适用于官方完整版。完整版由独立的私有源码构建，适用[完整版条款](https://lianyin.eztools.fun/zh-cn/legal#terms)。本仓库的产品介绍与根目录 `assets/` 中的宣传图片不在单机版源码许可范围内。

**涟音**是一款分布式跨平台本地音乐播放器——每台设备既是节点，也是中心。

不同于固定的 C/S 架构，涟音将所有设备上的“音源”、“控制”和“音频输出”彻底解耦，让它们能够自由连接、共享和同步。
任何一台设备都可以直接拉取家里 NAS 的曲库、将音频流路由到接了音箱的树莓派，或者作为中心节点协调多台设备同步播放。


<p align="center">
  <a href="https://downloads.lianyin.eztools.fun/lianyin-releases/media/lianyin.mp4"><img src="assets/lianyin-video-preview.webp" alt="笔记本、平板和手机播放同一首歌" width="17.5%"></a>
  <a href="assets/playback-landscape-dark.png"><img src="assets/playback-landscape-dark.png" alt="深色横屏播放页" width="48%" align="top"></a>
  <a href="assets/playback-portrait-dark.png"><img src="assets/playback-portrait-dark.png" alt="深色竖屏播放页" width="14%" align="top"></a>
  <a href="assets/queue-mobile.png"><img src="assets/queue-mobile.png" alt="手机播放队列" width="14%" align="top"></a>
  <br>
  <a href="https://downloads.lianyin.eztools.fun/lianyin-releases/media/lianyin.mp4">&#9654; 观看多设备同步播放</a>
</p>

## 核心特性

### 分布式与多设备协作
* **多房间同步播放**：将多台设备编为一组，实现精确时钟同步，适合聚会与多房间音频系统。
* **多分组独立播放**：让不同设备组互不干扰地播放不同内容（例如书房与客厅各自独立播歌）。
* **跨设备自由路由**：用手机浏览并操控电脑或 NAS 上的曲库，将音频流直接投送至任意设备及其连接的音箱。
* **好友共享一起听**：各自使用自己的设备与耳机，实时同步进度并一起听同一首歌。

### 曲库与队列管理
* **多源曲库接入**：原生支持本地文件夹、WebDAV 以及 Navidrome。
* **增量扫描与监听**：本地曲库支持高速扫描与文件系统变化实时监听；外部曲库支持启动自动同步或按需手动刷新。
* **曲库分享与订阅**：支持向好友分享曲库或歌单；订阅后可获取后续更新（更新时支持比对并筛选歌曲元数据），亦可另存为本地副本自行整理。
* **多播放队列（Multi-Queue）**：灵感源自 Musicolet，每个设备编组均拥有独立的多播放队列列表。支持可还原的字段排序、随机打乱、拖拽编排，以及跨分组复制或另存为歌单。

---

## 支持平台与资源占用

| 平台 | 架构 | GUI 桌面 / 移动端 | CLI 无头版（预览） |
| --- | --- | --- | --- |
| **Windows** | x86_64 | EXE 安装包 | 一键脚本 / ZIP |
| **macOS** | Apple Silicon | DMG 镜像 | 一键脚本 / tar.gz |
| **Linux** | x86_64 | AppImage | 一键脚本 / tar.gz |
| **Android** | arm64-v8a | APK 安装包 | — |
| **Docker / NAS** | linux/amd64, arm64 | — | 容器镜像 / Docker Compose |

* **快速部署指南**：[GUI 安装](https://lianyin.eztools.fun/zh-cn/manual?edition=gui#install) · [CLI 安装](https://lianyin.eztools.fun/zh-cn/manual?edition=cli#install) · [Docker 部署](https://lianyin.eztools.fun/zh-cn/manual?edition=cli#docker)
* **资源占用参考**：在 Windows 平台上，GUI 版常驻工作集内存约为 **400–600 MB**，无头 CLI 版仅约 **45 MB**。

---

## 体验、购买与激活

涟音目前处于 **Early Access（抢先体验）** 阶段：
* **基础功能永久免费**：所有本地播放、单机曲库与队列管理功能完全免费，**无需注册或登录**。
* **多设备互联试用**：新用户登录后可手动开启 **14 天多设备互联试用**，最多激活 3 台设备。

### 多设备互联（买断制）
**多设备互联功能**采用一次性买断制，一次购买全平台通用，当前提供 **[支持者版（Supporter Edition）](https://lianyin.eztools.fun/zh-cn/#early-access)**：
* **授权规格**：**US$19.99 起**，最多激活 **10 台设备**（支持在设备间自由解绑与重新绑定），覆盖 **0.x 和 1.x** 的多设备互联功能。

| 购买渠道 | 当前价格 | 备注 |
| --- | --- | --- |
| [itch.io](https://shengyusi-sys.itch.io/lianyin-founder) | **US$19.99 起** | 标准建议价 US$24.99 |
| Steam | — | 即将上线 |

---

## 技术栈概览

涟音核心完全使用 **Rust** 编写，打破常规地采用 **Bevy 游戏引擎** 作为跨平台 GUI 框架，并针对非游戏场景定制了按需事件驱动渲染管线以控制功耗。

| 技术模块 | 核心选型 | 用途说明 |
| --- | --- | --- |
| **跨平台 UI** | Bevy UI / ECS | 统一渲染与交互架构，定制按需唤醒帧率控制与虚拟列表 |
| **P2P 网络** | Iroh / QUIC | 节点自动发现、NAT 穿透、端到端加密双向通信 |
| **音频管线** | Rodio / Symphonia / CPAL | 多格式无损解码与跨平台低延迟音频输出 |
| **时钟同步** | Sendspin | 多设备精确同步 |

---

## 开源生态组件

除了公开维护的第三方依赖 Fork 外，我们将涟音开发中沉淀出的内部通用工具逐步开源，为同样探索 Bevy UI 开发的社区成员提供参考：

| 开源项目 | 简介 | 状态 |
| --- | --- | --- |
| [bevy_ui_scroll](https://github.com/shengyusi-SYS/bevy_ui_scroll) | **滚动增强**：支持鼠标滚轮、触摸惯性、边界吸附与下拉刷新 | 已用于涟音 |
| [bevy_ui_virtual_list](https://github.com/shengyusi-SYS/bevy_ui_virtual_list) | **定高虚拟列表**：按可视区域动态复用行实体，支持自定义行渲染 | 已用于涟音 |
| [bevy_ui_router](https://github.com/shengyusi-SYS/bevy_ui_router) | **UI 路由框架**：支持页面导航栈、历史返回、Keep-Alive、滚动位置恢复与过渡动画 | 已用于涟音 |
| [bevy_liquid_glass](https://github.com/shengyusi-SYS/bevy_liquid_glass_studio) | **液态玻璃材质**：基于 Bevy UI 实现共享实时背景、折射、高斯模糊与形状融合 | 已用于涟音 |
| [bevy_video](https://github.com/shengyusi-SYS/bevy_video) | **视频播放器组件**：基于 `libmpv` 解码并直接输出为 Bevy 纹理 | 开发中 |

> **开发说明**：上述组件主要由 AI 辅助编写完成，部分底层依赖基于涟音维护的 Bevy Fork。

---

<p align="center">
  <a href="mailto:contact@lianyin.eztools.fun">联系与反馈</a> ·
  <a href="https://lianyin.eztools.fun/zh-cn/legal">使用条款与隐私政策</a>
</p>
