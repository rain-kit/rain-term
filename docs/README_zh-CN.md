![Rain Term](../public/logo.svg)

# Rain Term

基于 Tauri 的轻量级 SSH / 远程桌面客户端：多标签终端、Windows 远程桌面（RDP）、跳板机、代理、SFTP 文件管理和 SSH 隧道。

Languages: [English](../README.md) · 简体中文 · [繁體中文](./README_zh-TW.md)

[![Release](https://img.shields.io/github/v/release/rain-kit/rain-term?style=flat-square)](https://github.com/rain-kit/rain-term/releases)
[![Downloads](https://img.shields.io/github/downloads/rain-kit/rain-term/total?style=flat-square)](https://github.com/rain-kit/rain-term/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)

<p align="center">
  <img src="./images/screenshot-zh-CN.png" alt="Rain Term 简体中文界面" width="100%">
</p>

## 安装

请到[发布页面](https://github.com/rain-kit/rain-term/releases)下载对应平台的安装包。

| 平台 | 架构 | 文件 |
| :--- | :--- | :--- |
| Windows 10 / 11 | x64 | `Rain.Term_windows_x.y.z_x64-setup.exe` |
| Windows 11 | ARM64 | `Rain.Term_windows_x.y.z_arm64-setup.exe` |
| macOS | Apple Silicon（M 系列芯片） | `Rain.Term_macos_x.y.z_aarch64.dmg` |
| macOS | Intel | `Rain.Term_macos_x.y.z_x64.dmg` |
| Debian / Ubuntu | x64 | `Rain.Term_linux_x.y.z_amd64.deb` |
| Debian / Ubuntu | ARM64 | `Rain.Term_linux_x.y.z_arm64.deb` |
| RHEL / Fedora / CentOS | x64 | `Rain.Term_linux_x.y.z_x86_64.rpm` |
| RHEL / Fedora / CentOS | ARM64 | `Rain.Term_linux_x.y.z_aarch64.rpm` |

Linux 上用 `sudo apt install ./<文件名>.deb` 或 `sudo dnf install ./<文件名>.rpm` 安装。

在 Windows 上运行新版安装包时，如果已经装过旧版本，安装程序会推荐先卸载当前版本。选择“请勿卸载”即可直接覆盖安装；在应用内直接更新则不会出现这一步。无论选哪个，连接、设置和已保存的密码都会保留。

> [!NOTE]
> 安装包目前还没有代码签名。
>
> - **Windows**：如果 SmartScreen 拦截了安装程序，点击“更多信息”，再点“仍要运行”。
> - **macOS**：如果提示“已损坏，无法打开”，在终端执行一次：
>
>   ```shell
>   xattr -cr "/Applications/Rain Term.app"
>   ```

## 功能

- **连接管理**：分组、颜色标记、备注、搜索、拖动调整连接和分组顺序、复制。保存前可以测试连接。可以导出全部（连接、密钥、用户、隧道和设置）或单个连接，私钥和密码用导出密码加密；也可以从 FinalShell、MobaXterm、PuTTY / KiTTY、WinSCP、mRemoteNG、Tabby、WindTerm、electerm 导入，或从 OpenSSH 配置、Xshell、SecureCRT 导入；Windows 上可以直接读取本机 PuTTY、KiTTY 和 WinSCP 保存的会话。来源文件里的密码能读出来时一并导入（FinalShell、electerm、没有设置主密码的 WinSCP、没有改过默认主密码的 mRemoteNG），其他来源不导入密码。
- **密钥和登录用户**：私钥导入后加密保存在程序里，支持 OpenSSH、PEM 和 PuTTY（`.ppk`），可以带私钥密码。常用用户名可以连同密码或私钥保存成登录用户，多个连接共用；修改用户后，使用它的连接一起生效。连接的认证方式可以是登录用户、密码或私钥。
- **终端**
  - 可以同时开多个标签，同一台服务器的多个标签共用一条 SSH 连接。
  - 右键菜单复制、粘贴，`Ctrl+Shift+C` / `V` 复制粘贴，`Ctrl+Shift+F` 搜索，链接可点击。在 vim、nano 等全屏程序里可以点击定位光标。
  - 中文、emoji 显示宽度正确，`vim`、`top`、`htop` 显示正常。使用 WebGL 渲染，不支持时自动改用普通渲染。
  - 断开后显示原因和退出码，按回车或点重新连接即可恢复；按保活间隔检测断线。
  - 服务器状态面板（只支持 Linux）显示 CPU、内存、交换、磁盘、负载、网络速度、运行时间和占用最高的进程。
  - 服务器装了 Docker 并且有权限使用（直接使用或免密 sudo）时，容器面板列出全部容器的状态、镜像和端口，可以同时显示 CPU 和内存占用；点击容器在终端下方查看最近的日志并实时跟随新输出，日志保留原有的颜色，可以搜索并高亮匹配，也可以只显示匹配的行。右键容器可以启动、停止、重启或更换镜像：版本号可以从镜像仓库的最新版本中选择，也可以搜索全部版本（服务器上用 docker login 或凭据助手登录过的私有仓库也可以），当前版本在仓库里有更新（如 latest 发布了新版本）时会提示并可以一键更新，自动还原原来的启动参数并可以修改，新容器启动后检查是否正常运行，失败时自动恢复原来的容器，更换在后台进行并显示进度。面板上的按钮可以打开容器管理窗口，用表格查看全部容器的 CPU 和内存占用，右键容器可以启动、停止、重启或更换镜像，按 docker compose 项目分组查看各服务的容器并右键启动、停止或重启，也可以右键项目整组启动、停止、重启，以及执行 Up 和 Down，并查看服务器上的全部镜像，以及每个镜像的大小和使用它的容器，并拉取新镜像（版本号同样可以从镜像仓库里选择），或把镜像推送到原来的仓库（可以自定义版本号）或其他仓库（名称和版本号可以自定义，如把从 Docker Hub 拉取的镜像推送到 GitHub 的 ghcr.io），拉取和推送在后台进行并显示进度。没有安装 Docker 或没有权限的服务器上不显示容器按钮。
  - 容器管理窗口的 Compose 页可以按项目一次更换多个服务的镜像。自动更换要求服务器有 Docker Compose v2 和 `sha256sum`，先核对生效的配置和容器状态，备份配置文件后只重建选中的服务。部署失败时尝试回滚，并报告原镜像、副本数量和运行状态是否恢复。
  - `Ctrl+Shift+K`（macOS 为 `⌘K`）快速连接。重新打开程序时恢复上次的标签，不会自动连接。
- **远程桌面（RDP）**：在标签页中打开 Windows 远程桌面，支持网络级身份验证。分辨率跟随标签大小，也可以固定，支持全屏。文字可以双向复制粘贴，工具栏可发送 `Ctrl+Alt+Del` 和 Win 键。首次连接时确认服务器证书，证书变化时再次确认。可以把本机文件夹共享到远程的“此电脑”，也可以用复制粘贴或拖到画面上传输文件。
- **跳板机**：终端、SFTP 和远程桌面都支持多级跳板，每一级都确认主机指纹，连接失败时提示是哪一台跳板机。
- **代理**：可配置 SOCKS5 或 HTTP 代理（支持用户名和密码），并测试是否可用。每个连接在直接连接、跳板机和代理中选一种。终端、SFTP、隧道和远程桌面都按这个选择连接。配置代理后，检查更新和直接更新时可以选择直接访问或经代理访问 GitHub。
- **SFTP**
  - 显示在终端侧栏，和终端共用一条连接，上万个文件的目录也能流畅浏览。
  - 新建文件夹、重命名、删除、复制路径。可以预览文本文件，开启编辑后能改完保存回服务器。
  - 右键日志文件（默认 `.log` 和 `.out`，可在设置里修改，也包括 `app.log.1` 这类轮转文件）可以像 `tail -F` 一样在终端下方实时查看，搜索方式和容器日志相同；文件被清空、轮转或重新创建时自动接着读，服务器上不需要安装任何东西。
  - 右键 Dockerfile（文件名含有 `Dockerfile` 的文件，如 `Dockerfile_dev`）可以构建镜像：弹窗显示完整的 `docker build` 命令，镜像名称默认是所在目录的名字，版本默认 `latest`，Dockerfile 里的 `ARG` 参数逐个列出来填写，确认后在终端里执行。
  - 右键 Shell 脚本（`.sh`、`.bash`、`.zsh`、`.ksh`）可以执行：脚本用到的参数（`$1`、`$2`……）逐个列出来填写，从脚本里认出的变量名、默认值和可选的值（如 `start`、`stop`）一起显示，脚本写了用法说明时也显示出来；可以修改解释器和执行目录、追加其他参数、选择用 sudo 执行，确认后在终端里执行。
  - 右键文件或文件夹可以在服务器上压缩成 tar.gz、zip、tar.xz、tar.zst、tar.bz2 或 tar，自己选文件名和保存到的目录；右键压缩包可以解压到指定目录。数据不经过本机，服务器上没装 zip 等命令时可以一键在终端里安装；压缩和解压进入任务列表，可以随时取消。
  - 上传、下载文件和整个文件夹，可从系统拖入文件上传。传输任务排队执行，显示进度和速度，可随时取消。单文件下载重名时可选保留两份、覆盖或取消，批量和目录下载重名自动编号。上传覆盖前先确认，文件传完才替换原文件；覆盖上传要求服务器支持 `posix-rename@openssh.com`。
  - 可以用 sudo 以 root 身份打开，可以跟随终端当前目录，也可以显示文件夹大小。
- **SSH 隧道**
  - 选一个已保存的 SSH 连接（包括经跳板机或代理的连接）建立本地转发（`-L`）、远程转发（`-R`）和动态转发（`-D`，SOCKS5 / HTTP 代理，可设置认证）。
  - 可设为随程序启动、断线自动重连，窗口关到托盘后继续运行；修改连接后运行中的隧道自动重启。连接列表右键可以新建隧道，也可以复制终端代理命令。
  - 实时流量和每日流量图表，查看并断开活动连接，查看程序日志。可以对运行中的隧道测速，测出到 SSH 服务器的延迟、上传和下载速度。
- **默认安全**
  - 首次连接时确认服务器指纹并保存，指纹变化时拒绝连接；`~/.ssh/known_hosts` 里的指纹同样会被信任。
  - 密码和私钥加密保存在本机，不和连接配置放在一起。导出时用导出密码加密，导入时需要同一个密码。
  - 连接可以标记为“生产环境”：显示为红色，往它的终端粘贴任何内容前都要确认。往任何终端粘贴多行文本前也会确认。
  - 无痕模式：本次会话的命令不写入服务器上的历史文件。
- **个性化**：终端字体（列出本机已安装的字体并预览）、字号、配色方案（内置 One Dark、Dracula、Nord、Solarized 等）、光标样式和回滚行数；浅色、深色、跟随系统三种主题；简体中文、繁體中文和 English。
- **其他**：托盘菜单列出最近的连接，可以启动、停止隧道；可以开机自动启动、静默启动，关闭窗口时可以选择留在托盘。支持应用内更新，可以直接更新，也可以经已配置的代理或指定的 SSH 服务器检查和下载。

## 隐私

Rain Term 没有遥测，不收集任何个人数据，所有数据都保存在你自己的设备上。它只会发起以下网络连接：

- 连接你配置的 SSH 服务器、跳板机和远程桌面。
- 更换容器镜像或拉取镜像时，经 SSH 服务器访问镜像所在的镜像仓库，列出可用版本。如果服务器上用 `docker login` 或凭据助手登录过这个仓库，会从服务器读取这份登录凭据，只用于这次查询，不会保存。SSH 转发访问不了仓库时，改在服务器上发出同样的请求。
- 连接你配置的 SOCKS5 或 HTTP 代理（连接或检查更新走代理时）。
- 访问 GitHub 检查更新：启动后以及之后每 6 小时，应用会向 `api.github.com` 请求最新版本信息，请求中只包含应用版本号。定时检查先直接访问，连不上且启用了代理时再经代理发出；手动检查和下载时可以选择直接访问、经代理或经一台 SSH 服务器。选择更新时，会从 GitHub Releases 下载安装包。和任何网页请求一样，GitHub 能看到你的 IP 地址，详见 [GitHub 隐私声明](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)。

## 开发

环境要求：

- [Node.js](https://nodejs.org/) 22.12+
- [Rust](https://www.rust-lang.org/tools/install) 1.88+（stable）
- 对应平台的 [Tauri 依赖](https://tauri.app/start/prerequisites/)

```shell
# 安装依赖
npm install

# 以开发模式启动
npm run tauri dev

# 构建当前平台的安装包
npm run tauri build

# 前端类型检查
npx tsc --noEmit

# 运行后端测试
cd src-tauri
cargo test
```

`cargo test` 还会在 Docker 里的真实 OpenSSH 服务器（`src-tauri/tests/docker`）上跑集成测试，需要 Docker Compose v2。本机没有 Docker 或设置了 `RAIN_TERM_SKIP_DOCKER` 时跳过。

想在没有真实服务器的情况下试用界面，可以在 `src-tauri` 下运行 `cargo run --example dev_sshd`，它会在 2222 端口启动一个本地测试 SSH 服务器，用户 `tester`，密码 `pa55`。

### 发布

推送以 `v` 开头的标签会触发 [GitHub Actions](../.github/workflows/release.yml)，构建 Windows、macOS 和 Linux（各含 x64 和 ARM64）的安装包并发布到 Releases。推送到 `main` 只编译，用来检查构建并为下次发布预热缓存。

安装包会同时生成签名的应用内更新包和 `latest.json`，所以构建时需要更新签名私钥。在仓库的 Secrets 里设置 `TAURI_SIGNING_PRIVATE_KEY`（私钥有密码时再设置 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`）；本地运行 `npm run tauri build` 时设置同名环境变量。对应的公钥在 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。

1. 修改 `package.json`、`src-tauri/tauri.conf.json` 和 `src-tauri/Cargo.toml` 中的版本号。
2. 在 [ChangeLog.md](../ChangeLog.md) 中添加 `## vX.Y.Z` 一节。它会成为 Release 说明和应用内更新页面的“更新内容”；缺少这一节时发布会失败。
3. 提交后创建并推送对应的标签：

   ```shell
   git tag v1.0.0
   git push origin main --tags
   ```

标签与 `tauri.conf.json` 中的版本不一致时，工作流会失败。

## 参与贡献

欢迎提交 Issue 和 Pull Request！

## 致谢

Rain Term 基于以下项目构建：

- [tauri-apps/tauri](https://github.com/tauri-apps/tauri)：用 Web 前端构建更小、更快、更安全的桌面应用。
- [Eugeny/russh](https://github.com/Eugeny/russh)：Rust SSH 客户端和服务端库。
- [xtermjs/xterm.js](https://github.com/xtermjs/xterm.js)：Web 终端组件。
- [tokio-rs/tokio](https://github.com/tokio-rs/tokio)：Rust 异步运行时。
- [facebook/react](https://github.com/facebook/react)：用于构建 Web 和原生界面的库。
- [vitejs/vite](https://github.com/vitejs/vite)：下一代前端构建工具。
- [tailwindlabs/tailwindcss](https://github.com/tailwindlabs/tailwindcss)：实用优先的 CSS 框架。
- [lucide-icons/lucide](https://github.com/lucide-icons/lucide)：美观、统一的图标库。

## 许可证

[MIT](../LICENSE)
