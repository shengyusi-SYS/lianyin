<h1 align="center"><img src="crates/frontend/assets/icons/lianyin-icon.svg" width="42" align="absmiddle" alt=""> 涟音LianYin</h1>

<p align="center">A cross-platform music player.<br>
  <strong>Shared libraries · P2P streaming · Remote&nbsp;control · Multi-room&nbsp;sync</strong></p>

<p align="center">
  <a href="https://lianyin.eztools.fun/en/#download"><strong>Download</strong></a> ·
  <a href="BUILDING.md">Build</a> ·
  <a href="https://lianyin.eztools.fun/en/manual">Guide</a> ·
  <a href="README.zh-CN.md">中文</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/lianyin-en-dark.jpg">
    <img src="assets/lianyin-en-light.jpg" width="100%" alt="LianYin preview showing the album library on a laptop, the queue on a phone, and Paper Boat playing on a tablet">
  </picture>
</p>

<p align="center">
  <strong>Use your phone to pick an album from your computer and play it on your tablet.</strong><br>
  <a href="https://downloads.lianyin.eztools.fun/lianyin-releases/media/lianyin.mp4">▶ Watch three devices play in sync</a>
</p>

> [**New in v0.11.0**](https://github.com/shengyusi-SYS/lianyin/releases/tag/v0.11.0) · Split a FLAC album with its CUE sheet, assign left and right channels to separate speakers, and play APE, WavPack, and DSD files.

## Listen across devices

With the full edition, **your music can live on one device, play on another, and be controlled from a third**. The computer that holds your collection can stream it directly, so there's no dedicated server to set up.

- **Stream from your collection.** Stream tracks from your computer or NAS to your phone. Tracks are cached as you go, and you can keep a local copy of your favorites.
- **Use your phone as a remote.** Browse albums, skip tracks, and adjust the volume from the couch. You can even choose speakers connected to another computer.
- **Take your queue with you.** Switch from headphones to the living room speakers without losing your place or the songs coming up next. You can also copy a queue and keep both versions.
- **Play in sync or independently.** [Group the speakers](https://lianyin.eztools.fun/en/manual?edition=gui#synchronized-mode) in two rooms to play the same track in sync, or give each room its own zone and its own queues.

### Connecting and sharing

Devices on the same network discover each other automatically. You can also scan a QR code with your phone to find a device, then [pair the two](https://lianyin.eztools.fun/en/manual?edition=gui#pair-devices) by matching the six-digit codes. When you're away, LianYin tries NAT traversal to establish a direct, end-to-end encrypted connection without a VPN or manual port forwarding.

- **Let everyone pick a song.** Invite others to a zone and build a queue together. Choose which devices can edit the queue, adjust the volume, or control the speakers.
- **Share your collection.** Friends can [browse and subscribe to a shared library](https://lianyin.eztools.fun/en/manual?edition=gui#share-music) or tune in to your radio stations. They can follow a playlist as you update it or save a copy to edit.

## Search your entire collection

Connect [local folders](https://lianyin.eztools.fun/en/manual?edition=gui#local-music), mounted drives, WebDAV, and Navidrome. Search across all of them by track, artist, or album. Fuzzy matching works with partial names, and you can look up Chinese titles by pinyin or initials.

- **Fill in missing details.** LianYin combines track information from your sources to fill gaps while preserving your own edits.
- **One track, multiple sources.** Keep MP3 and FLAC copies of an album track under one entry. If a source goes offline, LianYin tries another. Live and studio recordings can stay separate.
- **Split a full-album FLAC.** Use the CUE sheet in the same folder to split the album into individual tracks without quality loss and add them to your main library.
- **Bring your playlists.** [Import a folder of M3U or M3U8 playlists](https://lianyin.eztools.fun/en/manual?edition=gui#music-lists), pick custom artwork, and export playlists as M3U8.

## Everyday listening

- **Open files directly.** Select tracks or an M3U or M3U8 playlist in your file manager. They play in order without being added to your main library.
- **Keep multiple queues.** Each zone can hold several queues. Pick songs and drag them into order in a second queue while the first one plays. Save any queue as a playlist.
- **Follow the lyrics.** Read translations alongside word-by-word highlighting and choose your own font. The full-screen player picks up the colors of the cover art and can show its reflection in rippling water.
- **Tune in to live radio.** Save favorite stations and live streams from direct audio links, M3U, PLS, or HLS.

## From the source file to your speakers

**Channel mapping** lets one speaker play just the left channel and another play the right. On multichannel devices, you can assign each channel to a specific output.

![Channel mapping example with two speakers playing the left and right channels of Paper Boat](assets/channels-en.jpg)

- **Audio formats.** Play FLAC, MP3, WAV, AAC, ALAC, Opus, Ogg Vorbis, AIFF, APE, WavPack, and DSD. You can also play and seek through these files across devices in a shared library.
- **Audio quality.** LianYin uses 32-bit floating-point processing and supports 24-bit lossless playback. For streaming, [send the original file or uncompressed PCM](https://lianyin.eztools.fun/en/manual?edition=gui#sync-modes), or use Opus to save bandwidth.
- **Audio path.** See which device supplies the track, which controls playback, how the audio is converted, and what format each output receives.

<details>
<summary>Playback details for APE, DSD, and other formats</summary>

| Format | Support |
| --- | --- |
| APE | Version 3.95 or later, mono or stereo |
| WavPack | Lossless PCM (.wv) |
| DSF / DFF | Uncompressed stereo DSD64 and DSD128, converted to 88.2 kHz PCM for playback |
| M4A / M4B | AAC and ALAC, including high sample rates |
| MKA / WebA | Independently seekable audio tracks |

</details>

## Connect other players, scripts, and AI assistants

Run LianYin headless on a NAS or Raspberry Pi and [activate it from another device](https://lianyin.eztools.fun/en/manual?edition=cli#account-access). The [CLI](https://lianyin.eztools.fun/en/manual?edition=cli#cli-session) also controls the desktop app. Scripts and AI assistants with shell access can search your library, skip tracks, adjust the volume, and choose a room.

**Keep using your favorite player.** A plugin or script can send a stream URL or decoded PCM to LianYin for synchronized playback across devices. It can also pass along the track title, artist, artwork, and progress.

**Play a spoken reminder.** Your home automation system can send an announcement to the kitchen through the local HTTP API or with a single command. The music returns to its previous state when the message ends.

```sh
lianyinctl play \
  --zone Kitchen \
  --file "reminder.wav" \
  --behavior overlay
```

## Download the full edition

| Install | Platforms |
| --- | --- |
| [App](https://lianyin.eztools.fun/en/#download) | Windows and Linux (x86_64), macOS (Apple silicon), Android (arm64) |
| [CLI](https://lianyin.eztools.fun/en/manual?edition=cli#install) | Windows and Linux (x86_64), macOS (Apple silicon) |
| [Docker](https://lianyin.eztools.fun/en/manual?edition=cli#docker) | Linux (amd64 or arm64) on a NAS or home server |

**Local playback is free. No account needed.** New users can sign in to try multi-device features for 14 days on up to 3 devices.

The [Supporter Edition](https://lianyin.eztools.fun/en/#early-access) costs US$19.99 during Early Access. A single purchase covers multi-device features in versions 0.x and 1.x on up to 10 devices.

## Single-device source code

LianYin is written in Rust. Its cross-platform interface runs on the Bevy game engine. The [build guide](BUILDING.md) walks you through running the single-device desktop app or CLI. The [UI workbenches](UI.md) include sample data so you can try out individual controls and screens.

<details>
<summary>Open-source Bevy components used in LianYin</summary>

- [bevy_ui_scroll](https://github.com/shengyusi-SYS/bevy_ui_scroll) handles mouse wheels, touch inertia, and snapping.
- [bevy_ui_virtual_list](https://github.com/shengyusi-SYS/bevy_ui_virtual_list) recycles rows as you scroll through long lists.
- [bevy_ui_router](https://github.com/shengyusi-SYS/bevy_ui_router) manages navigation, history, and scroll restoration.
- [bevy_liquid_glass](https://github.com/shengyusi-SYS/bevy_liquid_glass_studio) adds real-time refraction and blur to the interface.

</details>

Since v0.10.0, we've published a snapshot of the single-device source on `main` with each release. On the [Releases page](https://github.com/shengyusi-SYS/lianyin/releases), choose **Source code** for that snapshot or an official installer for the full edition with multi-device support.

The single-device source is licensed under [GPL-3.0-only](LICENSE). The license excludes the product descriptions in this README and promotional images in `assets/`. The full edition is built from private sources under [separate terms](https://lianyin.eztools.fun/en/legal#terms).

We develop in a private repository and aren't accepting pull requests at the moment. Found a bug or have an idea? We'd love to hear from you in [Issues](https://github.com/shengyusi-SYS/lianyin/issues).

---

<p align="center">
  <a href="https://lianyin.eztools.fun/en/">Website</a> ·
  <a href="https://github.com/shengyusi-SYS/lianyin/releases/latest">Release notes</a> ·
  <a href="mailto:contact@lianyin.eztools.fun">Email</a> ·
  <a href="https://lianyin.eztools.fun/en/legal#privacy">Privacy</a>
</p>
