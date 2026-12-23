<p align="center">
  <a href="https://lianyin.eztools.fun/en/">
    <img src="assets/lianyin_brand.png" alt="LianYin" width="600">
  </a>
</p>

# LianYin

English · [中文](README.zh-CN.md) · [Website](https://lianyin.eztools.fun) · [Download](https://lianyin.eztools.fun/en/#download) · [Manual](https://lianyin.eztools.fun/en/manual)

**Single-device source** · [Build instructions](BUILDING.md) · [UI development](UI.md) · [GPL-3.0-only](LICENSE)

Manage and play music from local folders, mounted drives, WebDAV and Navidrome using the desktop app or CLI.

Starting with v0.10.0, we update the single-device source on `main` with one snapshot per official release. Day-to-day development takes place in a private repository. Clone this repository to build locally, or browse and compare versions using Git tags.

The **Source code** archives on [Releases](https://github.com/shengyusi-SYS/lianyin/releases) contain the single-device source for that tag. Download an official full-edition package for multi-device features. Their implementation is not included in the public source.

Please share bug reports and suggestions through [Issues](https://github.com/shengyusi-SYS/lianyin/issues). We are not accepting pull requests at this time.

## Official full edition

The multi-device features and purchase options below apply to the official full edition, built from private sources under [separate terms](https://lianyin.eztools.fun/en/legal#terms). The product descriptions and promotional images in the top-level `assets/` directory are outside the single-device source license.

**LianYin** is a distributed, cross-platform local music player where **every device acts as both a node and a hub**.

Instead of a rigid client-server model, LianYin completely decouples **audio sources**, **playback control**, and **audio outputs** across all your devices so they can freely connect, share, and stay in sync. Any node can pull tracks directly from your home NAS, route the audio stream to a Raspberry Pi hooked up to speakers, or act as a hub coordinating synchronized playback across multiple devices.


<p align="center">
  <a href="https://downloads.lianyin.eztools.fun/lianyin-releases/media/lianyin.mp4"><img src="assets/lianyin-video-preview.webp" alt="A laptop, tablet, and phone playing the same track" width="17.5%"></a>
  <a href="assets/playback-landscape-dark.png"><img src="assets/playback-landscape-dark.png" alt="Dark landscape playback" width="48%" align="top"></a>
  <a href="assets/playback-portrait-dark.png"><img src="assets/playback-portrait-dark.png" alt="Dark portrait playback" width="14%" align="top"></a>
  <a href="assets/queue-mobile.png"><img src="assets/queue-mobile.png" alt="Mobile queue" width="14%" align="top"></a>
  <br>
  <a href="https://downloads.lianyin.eztools.fun/lianyin-releases/media/lianyin.mp4">&#9654; Watch devices play in sync</a>
</p>

## Key Features

### Distributed & Multi-Device Collaboration
- **Multi-Room Synchronized Playback**: Group multiple devices together for precise multi-room synchronization—ideal for parties and whole-home audio setups.
- **Independent Multi-Zone Playback**: Play different music across separate device groups simultaneously without interference (e.g., independent playback in your study and living room).
- **Cross-Device Audio Routing**: Browse and control libraries stored on your PC or NAS from your phone, and route the audio stream directly to another device or its connected speakers.
- **Listen Together with Friends**: Listen to the exact same track in real-time sync using your own devices and headphones.

### Library & Queue Management
- **Multi-Source Libraries**: Native support for local folders, WebDAV, and Navidrome.
- **Incremental Scanning & Watchers**: Fast scanning and real-time filesystem watching for local libraries; automatic sync on startup or on-demand manual refresh for external libraries.
- **Library Sharing & Subscriptions**: Share libraries or playlists with friends. Subscribing allows you to receive future updates (with metadata diffing and selective updates) or save an independent local copy to organize yourself.
- **Multi-Queue Management**: Inspired by Musicolet, each device group maintains its own independent list of playback queues. Supports reversible field sorting, shuffling, drag-and-drop reordering, copying queues across groups, and saving queues as playlists.

---

## Supported Platforms & Resource Footprint

| Platform | Architecture | GUI (Desktop / Mobile) | Headless CLI (Preview) |
| --- | --- | --- | --- |
| **Windows** | x86_64 | EXE Installer | One-line Script / ZIP |
| **macOS** | Apple Silicon | DMG Image | One-line Script / tar.gz |
| **Linux** | x86_64 | AppImage | One-line Script / tar.gz |
| **Android** | arm64-v8a | APK Package | — |
| **Docker / NAS** | linux/amd64, arm64 | — | Container Image / Docker Compose |

- **Quick Deployment Guides**: [GUI Installation](https://lianyin.eztools.fun/en/manual?edition=gui#install) · [CLI Installation](https://lianyin.eztools.fun/en/manual?edition=cli#install) · [Docker Deployment](https://lianyin.eztools.fun/en/manual?edition=cli#docker)
- **Resource Footprint**: On Windows, the resident working set memory is approximately **400–600 MB** for the GUI edition, and only **~45 MB** for the headless CLI edition.

---

## Try, Buy & Activate

LianYin is currently in **Early Access**:
- **Core Features Free Forever**: All local playback, single-device library, and queue management features are completely free—**no account or login required**.
- **Multi-Device Trial**: New users can sign in and manually activate a **14-day free trial** of multi-device interconnection features across up to 3 devices.

### Multi-Device Features (One-Time Purchase)
**Multi-device interconnection features** are licensed via a one-time purchase valid across all supported platforms. Currently available as the **[Supporter Edition](https://lianyin.eztools.fun/en/#early-access)**:
- **License Terms**: The Supporter Edition starts at **US$19.99** and covers all **0.x and 1.x** multi-device features. Activate up to **10 devices** and reassign slots as needed.

| Storefront | Current Price | Notes |
| --- | --- | --- |
| [itch.io](https://shengyusi-sys.itch.io/lianyin-founder) | **From US$19.99** | Early Access pricing (Standard MSRP: US$24.99) |
| Steam | — | Coming soon |

---

## Tech Stack Overview

LianYin's core is written entirely in **Rust**, taking an unconventional approach by using the **Bevy game engine** as a cross-platform GUI framework, paired with a custom event-driven render loop to minimize power consumption in non-game workloads.

| Component | Core Tech | Role & Implementation |
| --- | --- | --- |
| **Cross-Platform UI** | Bevy UI / ECS | Unified rendering and interaction architecture with custom on-demand frame pacing and virtualized lists |
| **P2P Networking** | Iroh / QUIC | Automatic node discovery, NAT traversal, and E2E encrypted bidirectional streams |
| **Audio Pipeline** | Rodio / Symphonia / CPAL | Multi-format lossless decoding and cross-platform low-latency audio output |
| **Clock Sync** | Sendspin | Precision multi-device playback synchronization |

---

## Open-Source Ecosystem Crates

In addition to publicly maintained forks of upstream dependencies, we are progressively open-sourcing general-purpose internal tools built for LianYin to help other developers working with Bevy UI:

| Repository | Description | Status |
| --- | --- | --- |
| [bevy_ui_scroll](https://github.com/shengyusi-SYS/bevy_ui_scroll) | **Enhanced Scrolling**: Mouse wheel, touch inertia, snapping, and pull-to-refresh | Used in LianYin |
| [bevy_ui_virtual_list](https://github.com/shengyusi-SYS/bevy_ui_virtual_list) | **Fixed-Height Virtual List**: Viewport-based row entity recycling with customizable row content | Used in LianYin |
| [bevy_ui_router](https://github.com/shengyusi-SYS/bevy_ui_router) | **UI Router**: Navigation stack, history back, keep-alive, scroll position restoration, and transitions | Used in LianYin |
| [bevy_liquid_glass](https://github.com/shengyusi-SYS/bevy_liquid_glass_studio) | **Liquid Glass Material**: Bevy UI material supporting shared real-time backgrounds, refraction, blur, and fused shapes | Used in LianYin |
| [bevy_video](https://github.com/shengyusi-SYS/bevy_video) | **Video Player Component**: `libmpv`-backed video decoding rendered directly to Bevy textures | In Development |

> **Development Note**: These crates were primarily written with AI assistance, and several rely on our custom Bevy forks maintained for LianYin.

---

<p align="center">
  <a href="mailto:contact@lianyin.eztools.fun">Contact & Feedback</a> ·
  <a href="https://lianyin.eztools.fun/en/legal">Terms & Privacy</a>
</p>
