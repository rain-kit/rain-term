![Rain Term](./public/logo.svg)

# Rain Term

A lightweight SSH and remote desktop client built with Tauri: tabbed terminals, Windows remote desktop (RDP), jump hosts, an outbound proxy, SFTP and SSH tunnels.

Languages: English · [简体中文](./docs/README_zh-CN.md) · [繁體中文](./docs/README_zh-TW.md)

[![Release](https://img.shields.io/github/v/release/rain-kit/rain-term?style=flat-square)](https://github.com/rain-kit/rain-term/releases)
[![Downloads](https://img.shields.io/github/downloads/rain-kit/rain-term/total?style=flat-square)](https://github.com/rain-kit/rain-term/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)

<p align="center">
  <img src="./docs/images/screenshot-en.png" alt="Rain Term in English" width="100%">
</p>

## Install

Go to the [Release page](https://github.com/rain-kit/rain-term/releases) to download the installer for your platform.

| Platform | Architecture | File |
| :------- | :----------- | :--- |
| Windows 10 / 11 | x64 | `Rain.Term_windows_x.y.z_x64-setup.exe` |
| Windows 11 | ARM64 | `Rain.Term_windows_x.y.z_arm64-setup.exe` |
| macOS | Apple Silicon (M series) | `Rain.Term_macos_x.y.z_aarch64.dmg` |
| macOS | Intel | `Rain.Term_macos_x.y.z_x64.dmg` |
| Debian / Ubuntu | x64 | `Rain.Term_linux_x.y.z_amd64.deb` |
| Debian / Ubuntu | ARM64 | `Rain.Term_linux_x.y.z_arm64.deb` |
| RHEL / Fedora / CentOS | x64 | `Rain.Term_linux_x.y.z_x86_64.rpm` |
| RHEL / Fedora / CentOS | ARM64 | `Rain.Term_linux_x.y.z_aarch64.rpm` |

On Linux, install with `sudo apt install ./<file>.deb` or `sudo dnf install ./<file>.rpm`.

When you run a newer Windows installer over an existing installation, it recommends uninstalling the current version first. Choose "Do not uninstall" to install over it directly. Updating from inside the app skips this step. Your connections, settings and saved passwords are kept either way.

> [!NOTE]
> The installers are not code-signed yet.
>
> - **Windows**: if SmartScreen blocks the installer, click "More info", then "Run anyway".
> - **macOS**: if macOS says the app "is damaged and can't be opened", run this once in Terminal:
>
>   ```shell
>   xattr -cr "/Applications/Rain Term.app"
>   ```

## Features

- **Connection management**: groups, color labels, notes, search, drag-to-reorder connections and groups, and duplicate. Test a connection before saving. Export everything (connections, keys, users, tunnels and settings) or a single connection; private keys and passwords are encrypted with the export password. Import from FinalShell, MobaXterm, PuTTY / KiTTY, WinSCP, mRemoteNG, Tabby, WindTerm and electerm, or from an OpenSSH config, Xshell and SecureCRT. On Windows, PuTTY, KiTTY and WinSCP sessions can be read straight from this computer. Passwords come along when the source file contains them in readable form (FinalShell, electerm, WinSCP without a master password, mRemoteNG with the default master password); the others import without passwords.
- **Keys and login users**: import a private key (OpenSSH, PEM or PuTTY `.ppk`, with an optional passphrase) and store it encrypted in the app. Save a login user with a password or a key and reuse it across connections; editing the user updates every connection that uses it. A connection authenticates with a login user, a password, or a private key.
- **Terminal**
  - Open as many tabs as you like; tabs to the same server share one SSH connection.
  - Right-click to copy or paste, `Ctrl+Shift+C` / `V`, search with `Ctrl+Shift+F`, and clickable links. In full-screen programs such as vim and nano, a click can move the cursor.
  - Correct width for CJK characters and emoji; `vim`, `top` and `htop` render properly. WebGL rendering, with a fallback when WebGL is unavailable.
  - Shows why a session ended and the exit code; press Enter or use the button to reconnect. Keepalive detects dropped connections.
  - A server status panel (Linux only) shows CPU, memory, swap, disk, load, network speed, uptime and the busiest processes.
  - When the server has Docker and you're allowed to use it (directly or through passwordless sudo), a containers panel lists every container with its status, image and ports, optionally with CPU and memory usage. Click a container to open its recent logs below the terminal, in color, and follow new output live; search the logs with highlighted matches, or show only the matching lines. Right-click a container to start, stop or restart it, or to change its image: pick a tag from the latest ones in the image's registry or search all tags (private registries you've logged in to with docker login or a credential helper on the server work too), get a one-click update when the current tag has been updated in the registry (e.g. a new latest), the original settings are restored and editable, the new container is checked after it starts, the old one is restored automatically if anything fails, and the change keeps running in the background with progress. A button on the panel opens a Docker window with a table of every container's CPU and memory usage where you can right-click a container to start, stop or restart it, and also change images, a view of containers grouped by docker compose project and service where you can right-click a container to start, stop or restart it, or right-click a project to start, stop or restart it and to run Up or Down, and a list of all images on the server with their size and the containers using them, where you can also pull new images (picking the tag from the registry the same way) and push images to their own registry with a custom tag or to another registry under a name and tag of your choice (e.g. an image pulled from Docker Hub pushed to GitHub's ghcr.io), with progress shown in the background. The containers button is hidden on servers without Docker or without permission.
  - On the Compose page, change images for one or more services in a project. Automatic changes require Docker Compose v2 and `sha256sum` on the server. Rain Term checks the effective configuration and running containers before editing, backs up the files, and recreates only the selected services. If deployment fails, it attempts a rollback and reports whether the original images, replica counts and states were restored.
  - Quick connect with `Ctrl+Shift+K` (`⌘K` on macOS). Tabs from the last session are restored on restart, without connecting automatically.
- **Remote desktop (RDP)**: open Windows remote desktops in tabs with Network Level Authentication. The resolution follows the tab size or stays fixed, with fullscreen. Text can be copied and pasted both ways, and the toolbar sends `Ctrl+Alt+Del` and the Windows key. Server certificates are confirmed on first connection and again if they change. Share a local folder with the remote desktop, or transfer files by copy-paste and drag-and-drop.
- **Jump hosts**: connect through one or more jump hosts, for terminals, SFTP and remote desktops. Each hop's fingerprint is verified, and errors tell you which hop failed.
- **Outbound proxy**: set a SOCKS5 or HTTP proxy, with an optional username and password, and test it. Each connection uses a direct connection, a jump host, or the proxy. Terminals, SFTP, tunnels and remote desktops follow that choice. With a proxy configured, update checks and downloads can also go through it.
- **SFTP**
  - Opens in the terminal sidebar and shares its connection. Browsing stays smooth even in folders with tens of thousands of files.
  - Create folders, rename, delete and copy paths. Preview text files, and edit and save them when editing is enabled.
  - Right-click a log file (`.log` and `.out` by default, configurable, rotated files like `app.log.1` included) to follow it live below the terminal like `tail -F`, with the same search as container logs. Truncation, rotation and recreation are picked up automatically, and nothing needs to be installed on the server.
  - Right-click a Dockerfile (any file whose name contains `Dockerfile`, like `Dockerfile_dev`) to build it: the dialog shows the full `docker build` command, with the image name defaulting to the folder name, the tag to `latest`, and every `ARG` in the Dockerfile listed to fill in. Confirm to run it in the terminal.
  - Right-click a shell script (`.sh`, `.bash`, `.zsh`, `.ksh`) to run it: each argument the script uses (`$1`, `$2`…) gets its own field, with variable names, defaults and possible values (like `start` and `stop`) picked up from the script, along with its usage text if it has one. Change the interpreter or working directory, add other arguments, or run it with sudo, then confirm to run it in the terminal.
  - Right-click files or folders to compress them on the server as tar.gz, zip, tar.xz, tar.zst, tar.bz2 or tar, choosing the file name and destination folder. Right-click an archive to extract it into a folder you choose. Data never passes through your computer, if a command such as zip isn't installed on the server, it can be installed from the terminal with one click, and both run in the task list where they can be cancelled.
  - Upload and download files and whole folders, or drag files in from your system. Queued transfers show progress and speed and can be cancelled. A single download with a name conflict lets you keep both, replace or cancel. Folder and batch downloads automatically number duplicates. Uploads ask before overwriting. Existing files are replaced only after transfer; replacing a remote file requires `posix-rename@openssh.com` on the server.
  - Open as root with sudo, follow the terminal's current directory, and show folder sizes.
- **SSH tunnels**
  - Local (`-L`), remote (`-R`) and dynamic (`-D`, SOCKS5 / HTTP proxy with optional authentication) forwarding over any saved SSH connection, including ones behind a jump host or the outbound proxy.
  - Start with the app, reconnect automatically, and keep running in the tray. Editing the connection restarts its running tunnels. Create one from a connection's context menu, and copy a terminal proxy command.
  - Live and daily traffic charts, active connections you can close, and the app log. Test a running tunnel's latency, upload and download speed to the SSH server.
- **Safe by default**
  - Server fingerprints are verified on first connection and saved. Connections are refused if the fingerprint changes. Fingerprints in `~/.ssh/known_hosts` are trusted as well.
  - Passwords and private keys are stored encrypted on your device, separate from connection configs. Exported files encrypt them with the export password.
  - Mark a connection as production: it is shown in red, and pasting anything into its terminal asks for confirmation. Pasting multi-line text into any terminal asks too.
  - Incognito mode keeps this session's commands out of the server's history file.
- **Personalization**: terminal font (installed fonts, with a preview), size, color schemes (One Dark, Dracula, Nord, Solarized and more), cursor style and scrollback; light / dark / system theme; English, Simplified Chinese and Traditional Chinese.
- **More**: system tray with recent connections and tunnel controls; optional launch at login, silent start, and close-to-tray. In-app updates, directly, through the configured proxy, or through an SSH server you pick.

## Privacy

Rain Term has no telemetry and does not collect personal data. All data stays on your own device. It only makes these network connections:

- To the SSH servers, jump hosts and remote desktops you connect to.
- To the container image registry, through the SSH server, when you change a container's image or pull an image, to list the available tags. If you've logged in to that registry with `docker login` or a credential helper on the server, the saved login is read from the server and used for this request only; it isn't stored. If SSH forwarding can't reach the registry, the same request is sent from the server.
- To the SOCKS5 or HTTP proxy you configure, when a connection or an update check uses it.
- To GitHub, to check for updates: the app requests the latest release information from `api.github.com` after launch and every 6 hours. The request carries only the app version. The scheduled check connects directly first and retries through the proxy if that fails and a proxy is enabled; when you check or update manually, you choose direct, the proxy, or an SSH server. When you choose to update, the installer is downloaded from GitHub Releases. GitHub sees your IP address as with any web request; see the [GitHub Privacy Statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement).

## Development

Prerequisites:

- [Node.js](https://nodejs.org/) 22.12+
- [Rust](https://www.rust-lang.org/tools/install) 1.88+ (stable)
- The [Tauri prerequisites](https://tauri.app/start/prerequisites/) for your platform

```shell
# Install dependencies
npm install

# Start the app in development mode
npm run tauri dev

# Build installers for the current platform
npm run tauri build

# Type-check the frontend
npx tsc --noEmit

# Run backend tests
cd src-tauri
cargo test
```

`cargo test` also runs integration tests against real OpenSSH servers in Docker (`src-tauri/tests/docker`), which need Docker Compose v2. They are skipped when Docker is not available or `RAIN_TERM_SKIP_DOCKER` is set.

For trying the UI without a real server, `cargo run --example dev_sshd` (in `src-tauri`) starts a local test SSH server on port 2222 with user `tester` and password `pa55`.

### Release

Pushing a tag that starts with `v` triggers [GitHub Actions](./.github/workflows/release.yml), which builds installers for Windows, macOS and Linux (x64 and ARM64 each) and publishes them to Releases. Pushing to `main` only compiles, which checks the build and warms the cache for the next release.

Installers also produce signed in-app update packages and a `latest.json`, so building them requires the updater signing key. Set the repository secret `TAURI_SIGNING_PRIVATE_KEY` (and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` if the key has one); for a local `npm run tauri build`, set the same environment variables. The matching public key is `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`.

1. Update the version in `package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`.
2. Add a `## vX.Y.Z` section to [ChangeLog.md](./ChangeLog.md). It becomes the "What's new" part of the release notes and of the in-app update page; the release fails if the section is missing.
3. Commit, then create and push a matching tag:

   ```shell
   git tag v1.0.0
   git push origin main --tags
   ```

The workflow fails if the tag does not match the version in `tauri.conf.json`.

## Contributions

Issues and pull requests are welcome!

## Acknowledgement

Rain Term is built on these projects:

- [tauri-apps/tauri](https://github.com/tauri-apps/tauri): Build smaller, faster, and more secure desktop applications with a web frontend.
- [Eugeny/russh](https://github.com/Eugeny/russh): Rust SSH client and server library.
- [xtermjs/xterm.js](https://github.com/xtermjs/xterm.js): A terminal for the web.
- [tokio-rs/tokio](https://github.com/tokio-rs/tokio): An asynchronous runtime for Rust.
- [facebook/react](https://github.com/facebook/react): The library for web and native user interfaces.
- [vitejs/vite](https://github.com/vitejs/vite): Next generation frontend tooling.
- [tailwindlabs/tailwindcss](https://github.com/tailwindlabs/tailwindcss): A utility-first CSS framework.
- [lucide-icons/lucide](https://github.com/lucide-icons/lucide): Beautiful and consistent icons.

## License

[MIT](./LICENSE)
