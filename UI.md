# 涟音LianYin 界面开发 · UI development

在源码根目录执行下列命令。先按构建指南安装桌面依赖，使用仓库指定的 Rust nightly，保留默认特性。运行工作台需要图形会话。两个工作台都使用示例数据，无需导入个人曲库。

Run these commands from the source root after installing the desktop dependencies in the build guide. Use the repository toolchain and default features. Both workbenches use sample data and need a graphical session.

## 从一个控件开始 · Start with a component

```sh
cargo run --locked -p lianyin-frontend --features component-workbench --example component_workbench
```

1. 在 `crates/frontend/examples/component_workbench.rs` 找到设置面板的创建入口，控件定义在同目录的 `component_workbench/controls.rs`。
2. 在 `crates/frontend/workbench-assets/component_workbench/base.css` 中把 `.card` 的 `gap` 从 `24px` 暂时改为 `12px`。保存后观察卡片内部间距，切换明暗主题并缩窄窗口，检查文字、焦点和点击区域。完成后恢复间距。
3. 这个样式文件只影响工作台。要修改实际应用，请按下表定位共享控件或业务组件，再在播放器中验证。

Follow the settings panel from `component_workbench.rs` to `component_workbench/controls.rs`. Try changing the workbench-only `.card` gap in `base.css` from `24px` to `12px`. Check spacing, focus and hit areas in both themes and a narrow window, then restore the gap. Verify application changes in the player as well.

在命令末尾加 `-- --interaction` 可查看交互示例。组件工作台默认在 `127.0.0.1:15702` 开启 Bevy 调试接口，可读取画面和模拟输入。端口冲突时设置环境变量 `LIANYIN_UI_DEBUG_PORT`，勿转发此端口。

Append `-- --interaction` for the interaction demo. The component workbench exposes a local Bevy debug interface for screenshots and input on `127.0.0.1:15702`. Set `LIANYIN_UI_DEBUG_PORT` to change the port. Keep it local.

## 播放场景 · Playback scene

```sh
cargo run --locked -p lianyin-scene-workbench --features dev -- --no-debug
```

用合成封面观察背景、倒影和玻璃效果。增加 `--composition` 可查看组合布局。工作台读取 `crates/frontend/workbench-assets/` 和 `crates/frontend/assets/`，请保留目录结构。

Inspect background colors, reflections and glass effects with a sample cover. Append `--composition` for the composed layout. Keep both asset directories in place.

## 代码位置 · Where to edit

| 用途 · Purpose | 目录 · Path |
| --- | --- |
| 通用控件、焦点和主题 · Shared controls, focus and themes | `crates/ui_widget/src/` |
| 跨页面业务组件 · Reusable player widgets | `crates/frontend/src/ui/widget/` |
| 页面布局与交互 · Views and interactions | `crates/frontend/src/ui/view/` |
| 主题样式和多语言文案 · Styles and translations | `crates/frontend/assets/native-ui/`, `crates/frontend/assets/locales/` |
| 播放场景与工作台 · Playback scene and workbench | `crates/player_scene/src/`, `crates/scene_workbench/src/` |

优先复用已有控件和主题变量。业务状态变更时只更新受影响的控件，保留焦点与滚动位置。新增文案同步中英文。关闭工作台后，用独立测试配置检查真实页面。

Reuse existing controls and theme variables. Update affected controls in place to preserve focus and scroll position. Add both English and Chinese text. Close the workbench and check the actual page with a separate test profile.

```sh
cargo run --locked -p lianyin -- --test-profile
```
