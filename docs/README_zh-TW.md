![Rain Term](../public/logo.svg)

# Rain Term

基於 Tauri 的輕量級 SSH / 遠端桌面用戶端：多分頁終端機、Windows 遠端桌面（RDP）、跳板機、代理、SFTP 檔案管理和 SSH 隧道。

Languages: [English](../README.md) · [简体中文](./README_zh-CN.md) · 繁體中文

[![Release](https://img.shields.io/github/v/release/rain-kit/rain-term?style=flat-square)](https://github.com/rain-kit/rain-term/releases)
[![Downloads](https://img.shields.io/github/downloads/rain-kit/rain-term/total?style=flat-square)](https://github.com/rain-kit/rain-term/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-blue?style=flat-square)

<p align="center">
  <img src="./images/screenshot-zh-TW.png" alt="Rain Term 繁體中文介面" width="100%">
</p>

## 安裝

請到[發布頁面](https://github.com/rain-kit/rain-term/releases)下載對應平台的安裝檔。

| 平台 | 架構 | 檔案 |
| :--- | :--- | :--- |
| Windows 10 / 11 | x64 | `Rain.Term_windows_x.y.z_x64-setup.exe` |
| Windows 11 | ARM64 | `Rain.Term_windows_x.y.z_arm64-setup.exe` |
| macOS | Apple Silicon（M 系列晶片） | `Rain.Term_macos_x.y.z_aarch64.dmg` |
| macOS | Intel | `Rain.Term_macos_x.y.z_x64.dmg` |
| Debian / Ubuntu | x64 | `Rain.Term_linux_x.y.z_amd64.deb` |
| Debian / Ubuntu | ARM64 | `Rain.Term_linux_x.y.z_arm64.deb` |
| RHEL / Fedora / CentOS | x64 | `Rain.Term_linux_x.y.z_x86_64.rpm` |
| RHEL / Fedora / CentOS | ARM64 | `Rain.Term_linux_x.y.z_aarch64.rpm` |

Linux 上用 `sudo apt install ./<檔名>.deb` 或 `sudo dnf install ./<檔名>.rpm` 安裝。

在 Windows 上執行新版安裝檔時，如果已經裝過舊版本，安裝程式會建議先解除安裝目前的版本。選擇「請勿解除安裝」即可直接覆蓋安裝；在應用程式內直接更新則不會出現這一步。無論選哪個，連線、設定和已儲存的密碼都會保留。

> [!NOTE]
> 安裝檔目前還沒有程式碼簽章。
>
> - **Windows**：如果 SmartScreen 攔截了安裝程式，點選「其他資訊」，再點「仍要執行」。
> - **macOS**：如果提示「已損毀，無法打開」，在終端機執行一次：
>
>   ```shell
>   xattr -cr "/Applications/Rain Term.app"
>   ```

## 功能

- **連線管理**：分組、顏色標記、備註、搜尋、拖曳調整連線和分組順序、複製。儲存前可以測試連線。可以匯出全部（連線、金鑰、使用者、隧道和設定）或單一連線，私鑰和密碼用匯出密碼加密；也可以從 FinalShell、MobaXterm、PuTTY / KiTTY、WinSCP、mRemoteNG、Tabby、WindTerm、electerm 匯入，或從 OpenSSH 設定、Xshell、SecureCRT 匯入；Windows 上可以直接讀取本機 PuTTY、KiTTY 和 WinSCP 儲存的工作階段。來源檔案裡的密碼能讀出來時一併匯入（FinalShell、electerm、沒有設定主密碼的 WinSCP、沒有改過預設主密碼的 mRemoteNG），其他來源不匯入密碼。
- **金鑰和登入使用者**：私鑰匯入後加密儲存在程式裡，支援 OpenSSH、PEM 和 PuTTY（`.ppk`），可以設定私鑰密碼。常用使用者名稱可以連同密碼或私鑰儲存成登入使用者，多個連線共用；修改使用者後，使用它的連線一起生效。連線的驗證方式可以是登入使用者、密碼或私鑰。
- **終端機**
  - 可以同時開啟多個分頁，同一台伺服器的多個分頁共用一條 SSH 連線。
  - 按右鍵開啟選單複製、貼上，`Ctrl+Shift+C` / `V` 複製貼上，`Ctrl+Shift+F` 搜尋，連結可點選。在 vim、nano 等全螢幕程式裡可以點選定位游標。
  - 中文、emoji 顯示寬度正確，`vim`、`top`、`htop` 顯示正常。使用 WebGL 繪製，不支援時自動改用一般繪製。
  - 中斷後顯示原因和結束代碼，按 Enter 或點重新連線即可恢復；依保活間隔偵測斷線。
  - 伺服器狀態面板（只支援 Linux）顯示 CPU、記憶體、交換、磁碟、負載、網路速度、執行時間和佔用最高的處理程序。
  - 伺服器裝了 Docker 並且有權限使用（直接使用或免密碼 sudo）時，容器面板列出全部容器的狀態、映像檔和連接埠，可以同時顯示 CPU 和記憶體用量；點擊容器在終端機下方查看最近的日誌並即時跟隨新輸出，日誌保留原有的顏色，可以搜尋並醒目標示符合項，也可以只顯示符合的行。右鍵容器可以啟動、停止、重新啟動或更換映像檔：版本號可以從映像檔倉庫的最新版本中選擇，也可以搜尋全部版本（伺服器上用 docker login 或憑證助手登入過的私有倉庫也可以），目前的版本在倉庫裡有更新（如 latest 發布了新版本）時會提示並可以一鍵更新，自動還原原本的啟動參數並可以修改，新容器啟動後檢查是否正常執行，失敗時自動還原原本的容器，更換在背景進行並顯示進度。面板上的按鈕可以開啟容器管理視窗，用表格查看全部容器的 CPU 和記憶體用量，右鍵容器可以啟動、停止、重新啟動或更換映像檔，依 docker compose 專案分組查看各服務的容器並右鍵啟動、停止或重新啟動，也可以右鍵專案整組啟動、停止、重新啟動，以及執行 Up 和 Down，並查看伺服器上的全部映像檔，以及每個映像檔的大小和使用它的容器，並拉取新映像檔（版本號同樣可以從映像檔倉庫裡選擇），或把映像檔推送到原來的倉庫（可以自訂版本號）或其他倉庫（名稱和版本號可以自訂，如把從 Docker Hub 拉取的映像檔推送到 GitHub 的 ghcr.io），拉取和推送在背景進行並顯示進度。沒有安裝 Docker 或沒有權限的伺服器上不顯示容器按鈕。
  - 容器管理視窗的 Compose 頁可以依專案一次更換多個服務的映像檔。自動更換要求伺服器有 Docker Compose v2 和 `sha256sum`，先核對生效的設定和容器狀態，備份設定檔後只重建選取的服務。部署失敗時嘗試還原，並回報原映像檔、副本數量和執行狀態是否已還原。
  - `Ctrl+Shift+K`（macOS 為 `⌘K`）快速連線。重新開啟程式時恢復上次的分頁，不會自動連線。
- **遠端桌面（RDP）**：在分頁中開啟 Windows 遠端桌面，支援網路層級驗證。解析度跟隨分頁大小，也可以固定，支援全螢幕。文字可以雙向複製貼上，工具列可傳送 `Ctrl+Alt+Del` 和 Win 鍵。首次連線時確認伺服器憑證，憑證變更時再次確認。可以把本機資料夾共用到遠端的「此電腦」，也可以用複製貼上或拖到畫面上傳輸檔案。
- **跳板機**：終端機、SFTP 和遠端桌面都支援多層跳板，每一層都確認主機指紋，連線失敗時提示是哪一台跳板機。
- **代理**：可設定 SOCKS5 或 HTTP 代理（支援使用者名稱和密碼），並測試是否可用。每個連線在直接連線、跳板機和代理中選一種。終端機、SFTP、隧道和遠端桌面都按這個選擇連線。設定代理後，檢查更新和直接更新時可以選擇直接存取或經代理存取 GitHub。
- **SFTP**
  - 顯示在終端機側欄，和終端機共用一條連線，上萬個檔案的目錄也能流暢瀏覽。
  - 新增資料夾、重新命名、刪除、複製路徑。可以預覽文字檔，開啟編輯後能改完儲存回伺服器。
  - 右鍵日誌檔（預設 `.log` 和 `.out`，可在設定裡修改，也包括 `app.log.1` 這類輪替檔案）可以像 `tail -F` 一樣在終端機下方即時查看，搜尋方式和容器日誌相同；檔案被清空、輪替或重新建立時自動接著讀，伺服器上不需要安裝任何東西。
  - 右鍵 Dockerfile（檔名含有 `Dockerfile` 的檔案，如 `Dockerfile_dev`）可以建置映像檔：彈出視窗顯示完整的 `docker build` 命令，映像檔名稱預設是所在目錄的名字，版本預設 `latest`，Dockerfile 裡的 `ARG` 參數逐一列出來填寫，確認後在終端機裡執行。
  - 右鍵 Shell 指令碼（`.sh`、`.bash`、`.zsh`、`.ksh`）可以執行：指令碼用到的參數（`$1`、`$2`……）逐一列出來填寫，從指令碼裡認出的變數名稱、預設值和可選的值（如 `start`、`stop`）一起顯示，指令碼寫了用法說明時也顯示出來；可以修改直譯器和執行目錄、追加其他參數、選擇用 sudo 執行，確認後在終端機裡執行。
  - 右鍵檔案或資料夾可以在伺服器上壓縮成 tar.gz、zip、tar.xz、tar.zst、tar.bz2 或 tar，自己選檔名和儲存到的目錄；右鍵壓縮檔可以解壓縮到指定目錄。資料不經過本機，伺服器上沒裝 zip 等指令時可以一鍵在終端機裡安裝；壓縮和解壓縮進入工作列表，可以隨時取消。
  - 上傳、下載檔案和整個資料夾，可從系統拖入檔案上傳。傳輸工作排隊執行，顯示進度和速度，可隨時取消。下載單一檔案遇到同名檔案時可選擇保留兩份、覆寫或取消，批次和資料夾下載遇到同名檔案時自動編號。上傳覆寫前先確認，檔案傳完才取代原檔案；覆寫上傳要求伺服器支援 `posix-rename@openssh.com`。
  - 可以用 sudo 以 root 身分開啟，可以跟隨終端機目前目錄，也可以顯示資料夾大小。
- **SSH 隧道**
  - 選一個已儲存的 SSH 連線（包括經跳板機或代理的連線）建立本機轉送（`-L`）、遠端轉送（`-R`）和動態轉送（`-D`，SOCKS5 / HTTP 代理，可設定驗證）。
  - 可設為隨程式啟動、斷線自動重連，視窗關到系統匣後繼續執行；修改連線後執行中的隧道自動重新啟動。連線清單按右鍵可以新增隧道，也可以複製終端機代理命令。
  - 即時流量和每日流量圖表，查看並中斷作用中的連線，查看程式日誌。可以對執行中的隧道測速，測出到 SSH 伺服器的延遲、上傳和下載速度。
- **預設安全**
  - 首次連線時確認伺服器指紋並儲存，指紋變更時拒絕連線；`~/.ssh/known_hosts` 裡的指紋同樣會被信任。
  - 密碼和私鑰加密儲存在本機，不和連線設定放在一起。匯出時用匯出密碼加密，匯入時需要同一個密碼。
  - 連線可以標記為「正式環境」：顯示為紅色，在它的終端機裡貼上任何內容前都要確認。在任何終端機貼上多行文字前也會確認。
  - 無痕模式：本次工作階段的命令不寫入伺服器上的歷史檔案。
- **個人化**：終端機字型（列出本機已安裝的字型並預覽）、字級、配色（內建 One Dark、Dracula、Nord、Solarized 等）、游標樣式和回捲行數；淺色、深色、跟隨系統三種主題；简体中文、繁體中文和 English。
- **其他**：系統匣選單列出最近的連線，可以啟動、停止隧道；可以開機自動啟動、靜默啟動，關閉視窗時可以選擇留在系統匣。支援應用程式內更新，可以直接更新，也可以經已設定的代理或指定的 SSH 伺服器檢查和下載。

## 隱私

Rain Term 沒有遙測，不收集任何個人資料，所有資料都儲存在你自己的裝置上。它只會發起以下網路連線：

- 連線到你設定的 SSH 伺服器、跳板機和遠端桌面。
- 更換容器映像檔或拉取映像檔時，經 SSH 伺服器存取映像檔所在的映像檔倉庫，列出可用版本。如果伺服器上用 `docker login` 或憑證助手登入過這個倉庫，會從伺服器讀取這份登入憑證，只用於這次查詢，不會儲存。SSH 轉發存取不了倉庫時，改在伺服器上發出同樣的要求。
- 連線到你設定的 SOCKS5 或 HTTP 代理（連線或檢查更新走代理時）。
- 存取 GitHub 檢查更新：啟動後以及之後每 6 小時，應用程式會向 `api.github.com` 要求最新版本資訊，要求中只包含應用程式版本號。定時檢查先直接存取，連不上且啟用了代理時再經代理發出；手動檢查和下載時可以選擇直接存取、經代理或經一台 SSH 伺服器。選擇更新時，會從 GitHub Releases 下載安裝檔。和任何網頁要求一樣，GitHub 能看到你的 IP 位址，詳見 [GitHub 隱私權聲明](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)。

## 開發

環境需求：

- [Node.js](https://nodejs.org/) 22.12+
- [Rust](https://www.rust-lang.org/tools/install) 1.88+（stable）
- 對應平台的 [Tauri 相依套件](https://tauri.app/start/prerequisites/)

```shell
# 安裝相依套件
npm install

# 以開發模式啟動
npm run tauri dev

# 建置目前平台的安裝檔
npm run tauri build

# 前端型別檢查
npx tsc --noEmit

# 執行後端測試
cd src-tauri
cargo test
```

`cargo test` 還會在 Docker 裡的真實 OpenSSH 伺服器（`src-tauri/tests/docker`）上執行整合測試，需要 Docker Compose v2。本機沒有 Docker 或設定了 `RAIN_TERM_SKIP_DOCKER` 時略過。

想在沒有真實伺服器的情況下試用介面，可以在 `src-tauri` 下執行 `cargo run --example dev_sshd`，它會在 2222 連接埠啟動一個本機測試 SSH 伺服器，使用者 `tester`，密碼 `pa55`。

### 發布

推送以 `v` 開頭的標籤會觸發 [GitHub Actions](../.github/workflows/release.yml)，建置 Windows、macOS 和 Linux（各含 x64 和 ARM64）的安裝檔並發布到 Releases。推送到 `main` 只編譯，用來檢查建置並為下次發布預熱快取。

安裝檔會同時產生簽章的應用程式內更新套件和 `latest.json`，所以建置時需要更新簽章私鑰。在儲存庫的 Secrets 裡設定 `TAURI_SIGNING_PRIVATE_KEY`（私鑰有密碼時再設定 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`）；本機執行 `npm run tauri build` 時設定同名環境變數。對應的公鑰在 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。

1. 修改 `package.json`、`src-tauri/tauri.conf.json` 和 `src-tauri/Cargo.toml` 中的版本號。
2. 在 [ChangeLog.md](../ChangeLog.md) 中新增 `## vX.Y.Z` 一節。它會成為 Release 說明和應用程式內更新頁面的「更新內容」；缺少這一節時發布會失敗。
3. 提交後建立並推送對應的標籤：

   ```shell
   git tag v1.0.0
   git push origin main --tags
   ```

標籤與 `tauri.conf.json` 中的版本不一致時，工作流程會失敗。

## 參與貢獻

歡迎提交 Issue 和 Pull Request！

## 致謝

Rain Term 基於以下專案建置：

- [tauri-apps/tauri](https://github.com/tauri-apps/tauri)：用 Web 前端建置更小、更快、更安全的桌面應用程式。
- [Eugeny/russh](https://github.com/Eugeny/russh)：Rust SSH 用戶端和伺服器端函式庫。
- [xtermjs/xterm.js](https://github.com/xtermjs/xterm.js)：Web 終端機元件。
- [tokio-rs/tokio](https://github.com/tokio-rs/tokio)：Rust 非同步執行環境。
- [facebook/react](https://github.com/facebook/react)：用於建置 Web 和原生介面的函式庫。
- [vitejs/vite](https://github.com/vitejs/vite)：下一代前端建置工具。
- [tailwindlabs/tailwindcss](https://github.com/tailwindlabs/tailwindcss)：實用優先的 CSS 框架。
- [lucide-icons/lucide](https://github.com/lucide-icons/lucide)：美觀、一致的圖示庫。

## 授權

[MIT](../LICENSE)
