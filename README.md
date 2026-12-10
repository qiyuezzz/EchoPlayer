# EchoPlayer

用 Rust、GTK4、libadwaita 和 WebKitGTK 编写的 QQ 音乐桌面播放器。可搜索歌曲和歌单，浏览推荐歌单、分类、排行榜和新歌；支持 QQ 官方快捷登录（含本机已登录 QQ 点击头像一键授权）以及手机 QQ / 微信扫码登录，登录后凭据保存在系统凭据库（Secret Service）中，重启自动恢复登录。登录后可访问自建与收藏歌单、收藏列表、每日 30 首、猜你喜欢和私人 FM。播放器支持暂停、进度、音量、播放队列、自动切歌、红心收藏及封面模糊渐变背景。

## 启动

需要 Rust 1.92+、GTK 4.14+、libadwaita 1.5+、WebKitGTK 6.0（`webkitgtk-6.0`）的开发包，以及 GTK 的 GStreamer 媒体后端和对应音频解码插件与系统 Secret Service（如 GNOME Keyring）。构建需要 `pkg-config`。以 Linux 为目标开发。

```sh
cargo run --locked
```

从侧栏顶部的「主菜单」选择「登录 QQ 音乐」，推荐点击「QQ 快捷登录」打开官方授权窗口（支持本机已登录 QQ 点击头像一键授权或手机 QQ 扫码），也可以直接生成手机 QQ 或微信二维码扫码。登录成功后凭据会自动保存到系统凭据库，下次启动自动登录；在「偏好设置」（`Ctrl+,`）中可开关专辑封面模糊渐变背景。点击「搜索」按钮或按 `Ctrl+F` 展开搜索栏，输入关键词并按 Enter 搜索；可通过左上角按钮随时收起或展开导航侧栏。右侧「正在播放」面板提供大封面、进度条、红心收藏、音量与播放队列控制，窄窗口会自动切换为底部紧凑播放条。在歌曲行点击或按 Enter 播放，或用「播放全部」从头播放。音源由 QQ 音乐按账号权限和曲目提供，只有试听音源时播放器会标注「试听」。

## 开发导航

应用从 `src/main.rs` 启动。各功能的入口和共享状态放在 `src/<模块名>.rs`，具体实现放在同名目录中。

| 功能 | 代码位置 |
| --- | --- |
| 窗口与页面 | `ui/window.rs` 组装窗口，`actions.rs` 绑定操作，`navigation.rs` 切换页面，`lists.rs` 渲染列表 |
| 分页与队列 | `ui/pagination.rs` 追加当前页面，`ui/queue_feed.rs` 管理后台预取、重试游标和播完续播 |
| 搜索与乐库 | `catalog.rs` 定义页面和数据模型，按页面分派到 `catalog/` 下的搜索、发现、推荐和乐库模块 |
| 登录与请求 | `login/` 处理授权窗口和二维码交互，`api/` 处理会话、请求传输、收藏和媒体地址 |
| 播放器 | `player/playback.rs` 编排播放流程，`order.rs` 决定曲目顺序，`media.rs` 管理媒体生命周期和跳转 |
| 音频流 | `stream/imp.rs` 对接 GIO，`buffer.rs` 管理分块缓存，`worker.rs` 处理 HTTP 预取和重试 |
| 歌词与背景 | `lyrics.rs` 解析歌词，`player/lyrics.rs` 同步进度，`player/lyrics_view.rs` 渲染歌词，`theme/blur.rs` 处理封面像素 |
| 桌面控制 | `player/desktop.rs` 连接播放器与 MPRIS，`mpris.rs` 注册 D-Bus 服务，`mpris/` 处理元数据与封面缓存 |

新增页面时，从 `catalog::Page` 和 `catalog::load` 开始，按数据来源实现加载函数并返回 `Content`。不同接口分别使用页码或偏移量，加载函数负责计算 `Content.next`，界面直接回传该值。修改播放模式时，可在 `player/order.rs` 中单独测试切歌规则。

### 本地检查

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

音频流测试会在本机回环地址启动临时 HTTP 服务，需要允许绑定本地端口。

## 打包与发布

### 本地打包

在 Fedora / RHEL 系发行版上构建 `.rpm`（需要 `rpm-build`、`desktop-file-utils` 及上述开发包）：

```sh
./packaging/build-rpm.sh
# 产物位于 target/rpm/echoplayer-*.rpm
sudo dnf install ./target/rpm/echoplayer-*.rpm
```

在 Debian / Ubuntu 系发行版上构建 `.deb`（需要 `cargo-deb` 及上述开发包）：

```sh
cargo deb --locked
# 产物位于 target/debian/echoplayer_*.deb
sudo apt install ./target/debian/echoplayer_*.deb
```

### GitHub 自动发布

仓库配置了 `.github/workflows/release.yml`：

1. 更新 `Cargo.toml` 中的 `version` 并提交；
2. 创建并推送与版本号对应的 tag（例如 `git tag v0.1.0 && git push origin v0.1.0`）；
3. GitHub Actions 会自动在 `ubuntu-24.04` 和 `fedora:44` 容器中分别打包 `.deb` 与 `.rpm`，生成 `SHA256SUMS.txt` 并发布到 GitHub Releases。

也可以在 GitHub Actions 页面手动触发 `workflow_dispatch` 进行试构建（产物保存在 workflow artifacts，不会发布 Release）。
