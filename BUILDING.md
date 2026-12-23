# 涟音LianYin 单机预览版 · Local preview

在一台设备上管理和播放自己的音乐。可添加本地或挂载目录，也可连接自己的 WebDAV 和 Navidrome。曲库、歌单、播放队列和音频输出均由本机管理，无需登录涟音账号。

这个源码快照不含设备配对、跨设备曲库共享、远程播放控制、多设备同步播放或商业激活。访问外部音乐源时仍会联网。

Manage your collection, playlists, queues and audio outputs on one device. Play local files or connect to your WebDAV or Navidrome server. No 涟音LianYin account is required. This snapshot excludes device pairing, peer sharing, remote control, multi-device sync and commercial activation.

想直接安装或使用设备互联，请查看[官方完整版](https://lianyin.eztools.fun/)。下面的命令从源码构建单机版，完整版安装包另有使用条款。

For installers or multi-device playback, see the [official full edition](https://lianyin.eztools.fun/). The commands below build the single-device edition. Official full-edition packages have separate terms.

界面开发可从[组件与场景工作台](UI.md)开始。 See the [UI development guide](UI.md) for the component and scene workbenches.

## Linux 快速开始 · Quick start

需要 Git、Rustup 和项目指定的 Rust nightly。首次构建需联网下载锁定的依赖。桌面版需要图形会话、支持 Vulkan 的驱动和可用的音频输出。以下为 Ubuntu 的开发依赖示例，GStreamer 需要 1.22 或更高版本。

Install Git and Rustup. The toolchain file selects nightly. The first build downloads dependencies. Use a desktop session with Vulkan and an audio output. Example packages for Ubuntu with GStreamer 1.22 or newer follow.

```sh
sudo apt install build-essential pkg-config clang mold cmake git \
  libasound2-dev libpulse-dev libudev-dev libdbus-1-dev \
  libgtk-3-dev libayatana-appindicator3-dev libwayland-dev libxkbcommon-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good
```

从本目录运行。建议首次体验使用独立测试配置，避免修改日常曲库。

Run from this directory. Use the separate test profile for your first run to keep your normal library untouched.

```sh
cargo run --locked -p lianyin -- --test-profile
```

在首页的曲库面板中添加一个音乐目录。扫描完成后，选一首歌播放，再从播放队列中切歌。

Add a folder from the library panel on the home screen. After the scan, play a track and try selecting another from the queue.

## 本机命令行 · Local CLI

保持上面的窗口打开，在同一目录的另一个终端执行以下命令。CLI 使用相同的测试数据目录，控制已经运行的播放器。

Leave the window open. In a second terminal in the same directory, point the CLI at the same test profile.

```sh
cargo build --locked -p lianyin-cli
profile="${XDG_DATA_HOME:-$HOME/.local/share}/lianyin-test"
target/debug/lianyinctl --data-dir "$profile" status
target/debug/lianyinctl --data-dir "$profile" library list
target/debug/lianyinctl setup terms
target/debug/lianyinctl --help
```

同一台电脑上的程序可通过 CLI 播放文件、输入 PCM 或使用本机 HTTP 接收。先用以下命令查看参数。接收地址只监听本机回环接口，请勿转发端口或公开接收令牌。

Programs on this computer can play a file, pipe PCM through the CLI or send audio to the local HTTP receiver. Inspect the options below. The receiver listens on loopback only. Keep its token private and do not forward the port.

```sh
target/debug/lianyinctl play --help
target/debug/lianyinctl playback receiver --help
```

只需要无窗口播放器时，可用以下命令启动独立后端。每个数据目录同时只能运行一个宿主。CLI 的 `--data-dir` 须与后端一致。

For headless playback, start a separate host as shown below. Run only one host per data directory and pass that same directory to the CLI.

```sh
profile="${XDG_DATA_HOME:-$HOME/.local/share}/lianyin-headless-test"
cargo run --locked -p lianyin-backend --bin lianyin-backend -- --data-dir "$profile"
```

## 使用说明 · Notes

- 不带 `--test-profile` 或 `--data-dir` 时，默认使用与完整版相同的数据目录。测试配置也会保留到下次运行。切换版本前请先退出原宿主，重要数据请先备份。
- 保留默认 Cargo features。桌面调试构建会读取 `crates/frontend/assets/`。单独部署 Release 程序时，需在可执行文件旁提供完整的 `assets/`，并准备 GStreamer 和相应解码插件。
- Default profiles are shared with the full edition. The test profile also persists across runs. Exit the current host before switching editions and back up important data.
- Keep the default Cargo features. Debug builds can read assets from this checkout. A separate release installation needs an `assets/` directory beside the executable, GStreamer and the required decoder plugins.

## 反馈与许可 · Feedback and licensing

欢迎通过 [Issues](https://github.com/shengyusi-SYS/lianyin/issues) 反馈问题和建议，目前不接收 PR。请注明单机版或完整版、操作系统、版本号、复现步骤、预期和实际结果。可用 `lianyinctl --version` 查看版本。请隐去私人路径、服务器地址和凭据，无需上传音乐文件。

Please use [Issues](https://github.com/shengyusi-SYS/lianyin/issues) for bug reports and suggestions. We are not accepting pull requests at this time. Include the edition, OS, version (`lianyinctl --version`), steps to reproduce, and expected and actual results. Remove private paths, server addresses and credentials. No music files are needed.

除另有标注外，本快照的自有代码和视觉素材采用 GNU 通用公共许可证第 3 版（仅此版本，`GPL-3.0-only`），完整条款见 [LICENSE](LICENSE)。第三方组件和素材各自适用随附许可，汇总见 `crates/frontend/assets/licenses/THIRD_PARTY_NOTICES.txt`。

Unless otherwise marked, original code and visual assets in this snapshot are licensed under the [GNU General Public License, version 3 only](LICENSE) (`GPL-3.0-only`). Third-party code and assets retain their own licenses. See `crates/frontend/assets/licenses/THIRD_PARTY_NOTICES.txt`.

软件许可不授予音乐、歌词或封面的传播权。发布衍生版本时，请标明修改和发行者，避免用涟音LianYin 名称或 Logo 暗示官方发布或背书。

The software license grants no rights to redistribute music, lyrics or cover art. For modified builds, identify the changes and the distributor. Do not use the 涟音LianYin name or logo to imply an official release or endorsement.
