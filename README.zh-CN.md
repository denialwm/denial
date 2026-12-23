<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/branding/denial-dark.svg">
    <img alt="Denial" src="assets/branding/denial.svg" width="768">
  </picture>
</h1>

<p align="center"><strong>一个 Wayland 合成器。写着写着，有点上头了。</strong></p>

<p align="center">
  <a href="https://github.com/denialwm/denial/tags"><img alt="最新版本标签" src="https://img.shields.io/github/v/tag/denialwm/denial?sort=semver&amp;style=flat-square&amp;label=version&amp;color=8b5cf6"></a>
  <a href="https://github.com/denialwm/denial/actions/workflows/branch-validation.yml?query=branch%3Amain"><img alt="主分支构建状态" src="https://img.shields.io/github/actions/workflow/status/denialwm/denial/branch-validation.yml?branch=main&amp;style=flat-square&amp;label=build"></a>
  <a href="LICENSE"><img alt="许可证：GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue?style=flat-square"></a>
  <a href="https://discord.gg/4Fjjg3Q55r"><img alt="Discord" src="https://img.shields.io/badge/Discord-Join-5865f2?style=flat-square&amp;logo=discord&amp;logoColor=white"></a>
  <a href="https://sponsor.denialwm.org/cn"><img alt="赞助 Denial" src="https://img.shields.io/badge/%E2%99%A5-Sponsor-ea4aaa?style=flat-square"></a>
</p>

<p align="center"><a href="README.md" lang="en">English</a> | <strong>简体中文</strong></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/branding/poem-zh-CN-dark.svg">
    <img src="assets/branding/poem-zh-CN.svg" width="540" alt="让窗轻滑，映着微光；让每处细节，都如你所想。不让配置文件，耗尽夜的漫长；不为强大，舍去漂亮。我们造窗，风景由你来定；最后一笔，是你为它点睛。">
  </picture>
</p>

<p align="center">
  <a href="https://denialwm.org/?lang=zh-CN">官网</a> ·
  <a href="https://manual.denialwm.org/zh-cn/">手册</a> ·
  <a href="#安装">安装</a> ·
  <a href="#移动与多屏融合">移动</a> ·
  <a href="#插件与自定义外壳">插件</a> ·
  <a href="docs/README.md">文档</a>
</p>

https://github.com/user-attachments/assets/2c7335bb-7363-46b1-8e3a-0d98c36c64b1

## 功能

### 桌面体验，开箱即用

- **三种布局，一套桌面：**堆叠、平铺、滚动平铺三种窗口布局，搭配工作区与触控板手势。你那些“总有一天会做完”的项目，这下都有地方放了。
- **玻璃与主题：**流畅的动画、模糊与可自定义的玻璃效果（想低调一点，去设置里调），以及浅色/深色主题，强调色可以自己选，也可以从壁纸里取。
- **无需拼凑十几个组件：**内置锁屏（`Super+L`）、Polkit 身份验证弹窗、通知中心、应用启动器、活动概览（`Super+A`）、应用切换器（`Super+Tab`）、截图、屏幕共享和桌面门户（portal）。
- **用鼠标配置桌面：**原生设置与欢迎应用（使用 GPUI 编写），涵盖布局、显示器、输入、快捷键、权限和外观。桌面嘛，用鼠标就该能配置。
- **Wayland 与 X11：**支持原生 Wayland 应用、可选的 Xwayland（X11 应用）以及多显示器。

欢迎 Hyprland 和 niri 用户。我们不会说出去的。

| 玻璃控制面板 | 换个心情 |
| --- | --- |
| [![Denial 桌面，带有半透明控制面板和终端可视化效果](assets/screenshots/glass-dashboard.png)](assets/screenshots/glass-dashboard.png) | [![紫色壁纸下的 Denial 桌面，带有 btop、应用启动器和音频可视化效果](assets/screenshots/desktop-purple.png)](assets/screenshots/desktop-purple.png) |
| **启动器，凑近看看** | **《鸣潮》，还有点别的** |
| [![桌面壁纸上的玻璃应用启动器特写](assets/screenshots/glass-launcher.png)](assets/screenshots/glass-launcher.png) | [![运行中的《鸣潮》，上方叠放着熔岩灯和音频可视化终端窗口](assets/screenshots/wuthering-waves.png)](assets/screenshots/wuthering-waves.png) |

### 显示、色彩与游戏

- **Stagecraft 直接 Vulkan 渲染器：**在 Vulkan 上，Stagecraft 完全跳过 Impeller：Flutter 只负责 Dart 界面与布局，`deniald` 在单个 Vulkan 通道中直接绘制形状、字形、图片、模糊、实时玻璃与零拷贝客户端窗口，并内置遮挡剔除（无 Vulkan 设备回退至 Impeller GLES）。
- **Direct scanout 直出：**不透明的全屏游戏和视频直接送入显示器主平面，外壳浮层则交给硬件叠加平面显示。
- **无黑屏刷新率切换与帧节奏：**在驱动支持时为全屏内容无模式切换地调整刷新率，并为焦点全屏游戏自动设置逐帧 CPU 性能下限。
- **色彩管理与 HDR：**支持 10-bit 输出、基于 EDID 的色域校正、PQ HDR、面向整个桌面或单个应用的 3D `.cube` LUT，以及内置多种预设风格的实时调色面板（`Super+Alt+P`）。

## 移动与多屏融合

Denial 不止于桌面。同一套代码也可在 Linux 手机和平板上作为触控优先外壳运行，自带主屏幕、最近任务、整片玻璃下拉的通知与快捷设置面板、锁屏，以及支持多布局的内置屏幕键盘。

- **真机硬件集成：**屏下指纹解锁、息屏显示、移动数据与 SIM 卡解锁、自动旋转、振动反馈和旁路供电。对应硬件与系统服务就绪后，功能会自动出现。
- **手机 + 显示器：**把运行 Denial 的手机或平板接上显示器，两块屏幕都能各司其职。手机保留触控外壳，显示器运行完整的桌面外壳（堆叠、平铺、滚动布局），应用可在两屏之间自由移动。
- **输入板（Input Deck）：**把触控屏变成另一块显示器的全屏键盘和触控板（[指南](docs/INPUT_DECK.md)）。
- **Linux 与 Android 应用同台运行：**搭配 [Droidloom](https://github.com/denialwm/droidloom)，将 Android 应用和游戏作为真正的 Wayland 窗口运行，共享 Denial 的安全区布局、屏幕键盘和通知历史。

| 主屏幕 | 最近任务 | 快捷设置 | 锁屏 |
| :---: | :---: | :---: | :---: |
| [![Denial Mobile 主屏幕，显示应用图标、时钟和程序坞](assets/screenshots/mobile-home.webp)](assets/screenshots/mobile-home.webp) | [![最近任务视图，打开的应用以卡片形式排列](assets/screenshots/mobile-recents.webp)](assets/screenshots/mobile-recents.webp) | [![快捷设置，包含 Wi-Fi、Bluetooth、移动数据、亮度和音量磁贴](assets/screenshots/mobile-quick-settings.webp)](assets/screenshots/mobile-quick-settings.webp) | [![锁屏，显示时间、日期和电量](assets/screenshots/mobile-lock.webp)](assets/screenshots/mobile-lock.webp) |

[了解 Denial Mobile](https://denialwm.org/mobile.html?lang=zh-CN) ·
[在手机上安装](https://manual.denialwm.org/zh-cn/docs/install-on-a-phone/) ·
[手机与显示器指南](docs/PHONE_AND_MONITOR.md)

## 安装

Denial 目前处于**公开测试阶段**，运行于 Linux（**x86-64 与 ARM64**）。还有人把它跑在了 StarryOS 的 [starry-kernel](https://github.com/rcore-os/tgoskits/tree/dev/os/StarryOS/kernel) 上。看来一个内核还不够。在 1.0 之前，配置和开发接口可能会发生变化。

下列发行版的官方签名软件源同时提供 x86-64 与 ARM64 软件包。请先查看[软件源配置脚本](install.sh)，再添加已签名的软件源：

```sh
curl -fsSL https://install.denialwm.org | sh
```

脚本会校验发布密钥指纹、展示将要执行的操作，并在使用 `sudo` 前请求确认。完成后，运行对应发行版的命令安装 Denial：

| 发行版 | 安装命令 |
| --- | --- |
| Arch Linux / CachyOS / Omarchy 4.0 | `sudo pacman -Syu denial` |
| Debian 13 / Ubuntu 24.04 / 26.04 LTS | `sudo apt update && sudo apt install denial` |
| Fedora 44 / 45 | `sudo dnf install denial` |

其他平台：

- **Alpine Linux 3.24：**[已签名的 x86-64 APK 软件包下载](docs/INSTALL.md#alpine-linux-324)。
- **NixOS 26.05：**[官方源码 flake 与 `programs.denial` 模块](packaging/nixos/README.md)。
- **openSUSE Tumbleweed：**[原生本地 RPM 构建适配器](packaging/opensuse/README.md)（尚未接入在线软件源）。
- **Void Linux 与其他发行版：**已验证[从源码构建](docs/BUILDING.md)。
- **手机与平板：**见[手机安装指南](https://manual.denialwm.org/zh-cn/docs/install-on-a-phone/)与[支持设备列表](https://denialwm.org/mobile.html?lang=zh-CN#devices)。

安装完成后，在显示管理器的会话菜单中选择 **Denial**。

[安装、更新与卸载](docs/INSTALL.md) ·
[会话设置与渲染器选项](docs/SESSION_STARTUP.md)

## 插件与自定义外壳

桌面外壳的界面是用 Flutter 写的，你无需 fork Denial 就能按自己的想法改造它。

安装可选的 `denial-plugin-manager` 软件包（NixOS 可设置 `programs.denial.plugins.enable = true`），即可在设置界面或通过 `denial-plugins` 发现、安装和开发通过 Git 分发的外壳插件：把顶栏换成 [Windows 风格任务栏](https://github.com/denialwm/denial-plugins/tree/main/plugins/denial_taskbar)、在任意屏幕边缘添加自定义面板，并在 Wayland 应用照常运行的情况下直接生效。

如果改出了问题，`denialctl ui restore` 可以恢复软件包自带的桌面外壳，哪怕设置界面打不开也没关系。

> **关于实时 JIT 热重载：**Flutter 3.50.3 代际目前仅随附 release 引擎，可选的 `denial-ui-development` 软件包（`denialctl ui setup`）在该代际暂缓发布；其源码工具仍保留在仓库中，待后续开发引擎更新时恢复。

[插件开发指南](docs/PLUGIN_DEVELOPMENT.md) ·
[官方插件仓库](https://github.com/denialwm/denial-plugins) ·
[实时界面开发](docs/UI_DEVELOPMENT.md) ·
[自定义桌面外壳框架](docs/CUSTOM_SHELLS.md)

## 底层实现

- **Rust 与 Smithay** 负责 Wayland、DRM/KMS、输入、Direct scanout 与色彩管理。
- **Flutter** 驱动桌面与移动外壳的界面与布局。对，就是那个 Flutter。它升职了。
- **Stagecraft** 在 Vulkan 上完全跳过 Impeller，在单个 Vulkan 通道中直接渲染 Flutter 的显示列表、实时玻璃与零拷贝客户端窗口（支持 Impeller GLES 回退）。
- **GPUI** 驱动横跨桌面与移动端的原生设置和欢迎应用。

[架构说明](docs/architecture.md) ·
[Stagecraft 渲染器](docs/STAGECRAFT.md) ·
[从源码构建](docs/BUILDING.md)

## 生态与社区

- **官网与手册：**[denialwm.org](https://denialwm.org/?lang=zh-CN) · [manual.denialwm.org](https://manual.denialwm.org/zh-cn/)
- **社区：**QQ 群 `1105410423` · [Discord](https://discord.gg/4Fjjg3Q55r) · [r/denialwm](https://www.reddit.com/r/denialwm/)
- **相关项目：**
  - [Droidloom](https://github.com/denialwm/droidloom)：让 Android 应用和游戏成为真正的 Linux Wayland 窗口
  - [denial-plugins](https://github.com/denialwm/denial-plugins)：官方外壳插件（包含 `denial_taskbar`）
  - [Linux Perpetua](https://github.com/denialwm/linux-perpetua)：供 Denial 手机和平板共用的主线 Linux 内核

## 支持 Denial

比写合成器省心的爱好多的是。偏偏我们就喜欢这个。

Denial 免费、开源，由一位开发者打造。如果它已经成了你的桌面（或者你的手机），欢迎赞助开发。

**[赞助 Denial](https://sponsor.denialwm.org/cn)**

## 为什么叫 Denial

**Denial** 是一个英语单词。这个名字里藏着 **Denia**，后面再加一个字母。

这是对《鸣潮》中 Denia 的一个小小致意。她的故事从未简单说明她最初究竟是什么，
而这份不确定性本身就很重要。可以确定的是，别人把她当作一种资产：
被挑选、被塑造，被赋予不属于自己的用途。她本应一直只是一个容器。
但通过观察人们、学习与人相处，她逐渐有了自己的心，也获得了选择自己未来的能力。

她的故事也映照着 Denial 的核心想法：为某种用途而生，不意味着只能止步于此。

## 在对话中诞生

Denial 由 Doctor Logix 构思、设计架构、主导并测试，
在与 AI 模型（主要是 Gemini 4 Neon 和 Opus 5.5）的持续协作中开发。最初的实现正是在这些对话中生成的。

Doctor Logix 做出设计与技术决策，在真实硬件上测试结果，不满意就打回去重做。
这些模型调查问题、提出方案，并编写代码。

创作不只是敲下源代码。

## 文档

除手册外，仓库内的其余文档目前仍为英文。

[用户手册](https://manual.denialwm.org/zh-cn/) ·
[全部仓库指南](docs/README.md) ·
[控制与恢复](docs/DENIALCTL.md) ·
[截图与屏幕共享](docs/SCREEN_CAPTURE.md)

[更新日志](CHANGELOG.md) · [参与贡献](CONTRIBUTING.md) ·
[Denial 如何运作](https://manual.denialwm.org/zh-cn/docs/how-denial-is-run/) ·
[安全](SECURITY.md) · [商标](TRADEMARKS.md)

## 许可证

Denial 的原创源代码采用 [GPL-3.0-or-later](LICENSE) 许可证。
随附的第三方组件和媒体资源保留各自的许可证与署名声明。

## 商标

Denial™ 及 Denial 标志是 Doctor Logix 的商标。GPL 授权的是源代码，不包括名称和标志。
[TRADEMARKS.md](TRADEMARKS.md)（英文）说明了如何使用它们；大多数用途无需许可。
