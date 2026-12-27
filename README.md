# onlyoffice-lite

繁體中文 | [English](README.en.md)

輕量、純記憶體的 ONLYOFFICE 相容文件服務，可獨立部署成單一 Docker 容器，供 WebMailA 及其他整合端共用，以內嵌檢視／編輯 Office 附件。

它不是重寫 Office 引擎，而是把 ONLYOFFICE 前端（`web-apps` / `sdkjs`）與 C++ 轉換核心（`x2t`）保留下來，用單一 Rust（Axum + Tokio）服務取代原本的 Node.js DocService、Nginx、supervisord/cron 等常駐服務（舊版官方部署所需的 PostgreSQL／RabbitMQ／Redis 等，本服務也完全不需要）。

本目錄是一個獨立的專案（與 WebMailA 等整合端分離），可單獨建置、執行與版本控制。

## 授權與商用

本專案內含並修改了 ONLYOFFICE Document Server 的 `web-apps`、`sdkjs` 與 `x2t`，這些元件由 Ascensio System SIA 以 **GNU AGPL v3** 授權（並附有 Section 7 附加條款）。因此**本專案（整個 onlyoffice-lite 專案）是 AGPL-3.0-only 授權**，不是 MIT；完整條款見 [`LICENSE`](LICENSE)，原開發者與修改聲明見 [`NOTICE`](NOTICE) 與 `/about` 頁面。

商用時的實務重點（非法律意見；正式商用前建議請律師確認）：

1. **開源範圍**：只要你的商用產品與 `onlyoffice-lite` 是各自獨立的程式（不同容器、透過 HTTP/WebSocket/JWT 等網路介面互動，沒有互相連結或合併成同一衍生作品），AGPL 的義務原則上只落在 `onlyoffice-lite` 這一邊。像 WebMailA 只透過 URL、JWT 與簽章回呼與它溝通，並未包含 ONLYOFFICE 原始碼或資產，可維持閉源。但這是「獨立程式」的界線問題，取決於實際整合方式。
2. **必須提供對應原始碼**：AGPL §13 要求你對透過網路與 `onlyoffice-lite` 互動的使用者提供 Corresponding Source（包含你對它的修改、建置方式與 Dockerfile）。請把 `onlyoffice-lite` 的原始碼公開（或提供書面要約），並在 `.env` 設定 `OO_LITE_SOURCE_URL` 指向原始碼網址；`/about` 頁面會顯示該連結與授權資訊。
3. **保留標示與修改聲明**：必須保留 ONLYOFFICE 的著作權／授權標示、標明這是修改過的版本（含修改日期）與原開發者 Ascensio System SIA；`LICENSE`、`3rd-Party.txt`、第三方授權檔已隨映像放在 `/opt/onlyoffice/licenses/`，並可從 `/about`、`/license`、`/3rd-party` 取得。非程式內容（圖示、插圖、文件）為 CC BY-SA 4.0。
4. **商標**：AGPL 不授予 ONLYOFFICE 商標權，使用名稱／Logo 需遵守 [ONLYOFFICE Trademark Policy](https://www.onlyoffice.com/trademark-policy)；不要讓使用者誤以為這是官方產品或獲官方背書。
5. **不想承擔 AGPL 義務**：可向 Ascensio System SIA 購買 ONLYOFFICE 的商業授權，再依其商業條款部署（是否可閉源、SaaS 限制等以購買條款為準）。單純「只開源 onlyoffice-lite」已能涵蓋 AGPL 的主要義務，但仍需完成上述原始碼提供、標示與商標要求。

> 若你的商業模式不允許公開 `onlyoffice-lite` 原始碼，就必須改採商業授權，現行 AGPL 授權不允許閉源提供網路服務。

## 設計

- **單一 Rust 執行檔**：`onlyoffice-lite` 直接提供
  - 靜態資源：`/web-apps`、`/sdkjs`、`/fonts`、`/dictionaries`、`document_editor_service_worker.js`、`themes.json`
  - ONLYOFFICE 前端相容 API：`/web-apps/apps/api/documents/api.js`、`/document-formats`、`/cache/files/*`、`/upload/*`
  - Engine.IO v4 / Socket.IO WebSocket：`/doc/:docid/c/`
  - 健康檢查：`/healthcheck`
- **文件全程在記憶體**：
  - 開啟時下載來源附件，呼叫 `x2t` 產生 `Editor.bin`（含圖片等資源）存入記憶體 session。
  - 編輯期間接收 `saveChanges`，把增量變更累積在記憶體。
  - `forceSave` 或最後一個編輯者關閉時，呼叫 `x2t` 以 `m_bFromChanges=true` 重組 OOXML/ODF/RTF/CSV，再透過簽章回呼交給整合端（例如 WebMailA）。
  - 不寫入 PostgreSQL / RabbitMQ / Redis，也不需要持久化 volume；程序重啟即清空。
- **前端狀態機相容**：連線建立後主動推送 `license` 訊息，觸發官方前端 `asc_LoadDocument()` / `auth` 流程；回傳 `auth`、`documentOpen`、`saveLock`、`saveChanges`、`unSaveLock`、`forceSaveStart`、`forceSave`、`locks` 等事件。
- **官方 C++ 引擎**：`x2t` 與所需動態函式庫取自 `onlyoffice/documentserver:10.0.0` donor image（僅在 Docker build 階段使用）。字型清單、簡報主題與 JS cache 也在 build 時預先產生，因此容器啟動不需要再做數分鐘的初始化。
- **安全**：JWT（HS256）驗證 `document.url` / `callbackUrl` / 簽章快取 URL；SSRF 防護（預設禁止私有 IP，可用 `OO_LITE_ALLOW_PRIVATE_IP` 與 `OO_LITE_ALLOW_FETCH_HOSTS` 放行內網主機）；限制上傳、文件、變更與 session 大小。

## 支援格式

- Word：`.docx`、`.doc`、`.odt`、`.rtf`、`.txt`、`.docm`、`.dotx`、`.dot`
- Excel：`.xlsx`、`.xls`、`.ods`、`.csv`、`.xlsm`、`.xltx`
- PowerPoint：`.pptx`、`.ppt`、`.odp`、`.pptm`、`.potx`

可編輯格式以 `src/util.rs` 的 `editable_ext` 為準（例如 `.docx/.xlsx/.pptx/.odt/.ods/.odp/.rtf/.csv` 等），儲存時輸出回原格式。

## 建置與執行（獨立容器，可供多個容器共用）

本目錄可獨立建置與部署，不依賴 WebMailA 或其他整合端的原始碼。以下指令皆在本專案目錄（`onlyoffice-lite/`）執行。

```powershell
# 1. 準備設定（第一次）
copy .env.example .env
#    編輯 .env 的 ONLYOFFICE_JWT_SECRET（所有整合端都要用同一組，或列在 OO_LITE_JWT_SECRETS）

# 2. 建置並啟動獨立容器（建立固定名稱的 Docker network：onlyoffice-net）
docker compose up -d --build

# 3. 確認健康狀態
curl http://localhost:8082/healthcheck
```

也可不用 Compose、直接 `docker run`（記得自行建立 `onlyoffice-net` 並加入）：

```powershell
docker build -t onlyoffice-lite:local .
docker network create onlyoffice-net
docker run -d --name onlyoffice-lite --network onlyoffice-net -p 8082:80 `
  -e OO_LITE_JWT_SECRET=e2e-secret `
  -e OO_LITE_PUBLIC_URL=http://localhost:8082 `
  -e OO_LITE_INTERNAL_URL=http://onlyoffice-lite `
  -e OO_LITE_ALLOW_PRIVATE_IP=true `
  onlyoffice-lite:local
```

### 讓其它容器共用

> **完整的跨專案整合指南（Compose 設定、JWT 簽章 config、前端嵌入、callback 實作與疑難排解）請見 [`INTEGRATION.md`](INTEGRATION.md)。**

- 這個容器是一個**共用服務**：不限於 WebMailA，其他 Compose 專案只要把服務加入 `external` 的 `onlyoffice-net` 網路即可。
- 整合端容器在 `onlyoffice-net` 上可用主機名稱 `onlyoffice-lite` 連到此服務；瀏覽器則使用 `ONLYOFFICE_PUBLIC_URL`（預設 `http://localhost:8082`）。
- 整合端傳給編輯器的 `document.url` 與 `editorConfig.callbackUrl` 必須是 onlyoffice-lite 容器可連到的位址（同一網路上的整合端主機名稱，例如 `http://webmaila:8080/...`）。
- 預設 `OO_LITE_ALLOW_PRIVATE_IP=true` 允許下載／回呼 Docker 內網私有 IP；如整合端使用其他主機名稱，可另加 `OO_LITE_ALLOW_FETCH_HOSTS=webmaila,otherapp`。
- **JWT secret**：所有整合端共用 `OO_LITE_JWT_SECRET` 即可；若不同容器想各用各的 secret，可把它們以逗號列在 `OO_LITE_JWT_SECRETS`（`OO_LITE_JWT_SECRET` 仍為主 secret）。驗證通過後，該文件的 session token 與保存回呼 JWT 會用**該整合端自己的 secret** 簽章。
- 共用時 `document.key`（docid）需全域唯一（各整合端自行加前綴，例如 `webmaila-<id>`），避免不同整合端的 session 撞名。
- 共用實例的同時 session 上限由 `OO_LITE_MAX_SESSIONS`（預設 32）控制；記憶體內 session 於最後一條連線關閉後收尾，重新啟動容器即清空。

整合端（例如獨立的 WebMailA 專案）只需在自己的 Compose 設定以 `external: true` 連到 `onlyoffice-net`，並填入相符的 JWT secret，不需複製本專案原始碼。

以 WebMailA 為例（位於同層的 `../WebMailA`）：

1. 在 `onlyoffice-lite/.env` 設定 `ONLYOFFICE_JWT_SECRET`，執行 `docker compose up -d --build`。
2. 在 `WebMailA/.env` 設定相同的 `ONLYOFFICE_JWT_SECRET`，執行 `docker compose up -d --build`。
3. WebMailA 的 `docker-compose.yml` 已宣告：

```yaml
networks:
  onlyoffice-net:
    external: true
```

WebMailA 容器在網路上以 `http://webmaila:8080` 被 onlyoffice-lite 回呼；瀏覽器則透過 `http://localhost:8082` 載入編輯器。

### 環境變數

| 變數 | 預設 | 說明 |
| --- | --- | --- |
| `OO_LITE_JWT_SECRET`（或 `JWT_SECRET`） | 必填 | 主 HS256 JWT secret；多個整合端共用時的第一組 |
| `OO_LITE_JWT_SECRETS` | 空 | 額外接受的 JWT secret（逗號分隔），供不同 secret 的整合端共用本服務；回呼與 session token 會用相符的那組簽章 |
| `OO_LITE_CACHE_SECRET` | 同 JWT secret | 簽章快取 URL 用密鑰 |
| `OO_LITE_PUBLIC_URL` | 由請求推導 | 瀏覽器連到的本服務位址（簽章 URL 用） |
| `OO_LITE_SOURCE_URL` | 空 | 本專案原始碼的公開網址（AGPL §13）；顯示在 `/about` 頁面，正式部署務必設定 |
| `OO_LITE_INTERNAL_URL` | 同 `PUBLIC_URL` | 容器之間使用的位址（Compose：`http://onlyoffice-lite`） |
| `OO_LITE_VERSION` | `10.0.0-lite` | 靜態資源版本前綴／前端 buildVersion |
| `OO_LITE_ALLOW_PRIVATE_IP` | `false` | 允許下載／回呼私有 IP（Docker Compose 內網需要） |
| `OO_LITE_ALLOW_FETCH_HOSTS` | 空 | 允許的額外主機名稱（逗號分隔） |
| `OO_LITE_MAX_SESSIONS` | `32` | 同時存在的記憶體文件 session 上限 |
| `OO_LITE_MAX_CHANGES_BYTES` | `150 MiB` | 單一文件累積增量大小上限 |
| `OO_LITE_X2T_TIMEOUT_SECS` | `60` | 單次 x2t 轉換逾時 |
| `OO_LITE_CLOSE_GRACE_MS` | `30000` | 最後一條 WebSocket 意外斷線後等待用戶端重連（客戶端重連延遲 2s）再收尾；主動關閉分頁則立即收尾 |
| `OO_LITE_PORT` / `OO_LITE_BIND` | `80` / `0.0.0.0` | 監聽位址 |

## 驗證結果（本機 E2E）

- 以真實官方前端開啟 `.docx`、`.xlsx`、`.pptx`：`onDocumentReady` 正常觸發，canvas/SDK 完整初始化。
- 在 `.docx` 中插入 ` E2E-LITE-EDIT-12345`：`asc_getCanUndo()=true`、`isDocumentModified()=true`、前端送出 `stateChange`。
- `forceSave` 觸發 `x2t` 增量重組後，取得回呼 `status=6`（`forcesave`）、下載更新後的 `.docx`（25,765 bytes），解壓檢查 `word/document.xml` 確認包含新增文字。
- 未修改關閉收到 `status=4`；首次開啟收到 `status=1`。

## 與原始 ONLYOFFICE Document Server 比較

測試環境：同一台 Windows Docker Desktop 主機，同一時間、同一份瀏覽器；原始映像 `onlyoffice/documentserver:latest`（10.0.0，build 169）對照 `onlyoffice-lite:local`。兩者皆設定相同 JWT secret、允許私有 IP 下載文件與回呼。

### 資源與啟動

| 指標 | 原始 ONLYOFFICE 10.0.0 | onlyoffice-lite | 變化 |
| --- | ---: | ---: | --- |
| Docker image 大小（`docker images`） | 3.14 GB | 1.12 GB | 約 **-64%**（少 2.02 GB） |
| 常駐程序數（容器內） | 10（`docservice`、`converter`、`nginx`×2、`supervisord`、`cron`、log tail 等） | 1（`onlyoffice-lite`；x2t 僅轉換時短暫執行） | 單一 Rust 程序 |
| 常駐記憶體（全新啟動、閒置） | 1.172 GiB | 3.7 MiB | 約 **-99.7%**（節省 ~1.17 GiB） |
| 開啟 1 份 `.docx` 後記憶體 | 1.182 GiB | 15.9–17.1 MiB | 約 **-98.6%** |
| 首次完整啟動就緒時間 | 約 **205 秒**（`/healthcheck` 10.1s 就回 true，但其後仍在產生 AllFonts、主題與 gzip 靜態檔直到 204.9s） | **0.57 秒** | 約 **-99.7%** |
| 重新啟動後 `/healthcheck` | 15.2 秒（之後仍會重新執行字型／主題產生） | < 1 秒 | 啟動不重生資產 |

> 註：官方容器 `/healthcheck` 會在部分背景初始化完成前先回 `true`；上表的 205 秒是觀察到 entrypoint 完成初始化並進入 log tail 的實際時間。`onlyoffice-lite` 則把字型、主題與 JS cache 產生移到 Docker build 階段。

### 伺服器端開檔延遲（WebSocket `auth` → `documentOpen`）

同一份測試文件（`e2e.docx` 25.6 KB、`e2e.xlsx` 19.7 KB、`e2e.pptx` 35.2 KB），每種格式連續開啟 3 次，單位毫秒：

| 格式 | 原始 ONLYOFFICE（3 次） | onlyoffice-lite（3 次） | 平均 |
| --- | --- | --- | --- |
| `.docx` | 110 / 104 / 97 | 130 / 82 / 95 | 103.7ms → 102.3ms |
| `.xlsx` | 75 / 92 / 70 | 60 / 66 / 70 | 79.0ms → 65.3ms |
| `.pptx` | 104 / 100 / 99 | 73 / 68 / 66 | 101.0ms → 69.0ms |

瀏覽器端 `onDocumentReady`（含下載官方前端 JS、字型與 canvas 初始化）兩者幾乎一致：原始 7.62s vs lite 7.75s（同一瀏覽器實測），差異主要來自前端資產載入而非後端轉換。

### 架構差異

| 項目 | 原始 Document Server | onlyoffice-lite |
| --- | --- | --- |
| 後端執行環境 | Node.js DocService + converter + Nginx + supervisord/cron | 單一 Rust（Axum/Tokio）執行檔 |
| 文件狀態 | 需要伺服器快取／持久化服務與快取清理 | 僅存活於記憶體 session，重啟即清空 |
| 編輯與回寫 | 官方流程 | 相容 Engine.IO v4 / Socket.IO 事件、增量 `saveChanges`、`x2t` 重組回寫 |
| 建置時間 | 無額外建置（直接拉映像） | 首次建置需從 donor image 擷取前端／x2t 並預產生字型、主題（約數分鐘），之後映像可重複使用 |
| 資料庫／訊息佇列 | 本機實測 v10.0.0 以記憶體 runtime 內嵌 converter，映像仍保留完整 DocService 服務堆疊與 volume 設定；舊版官方部署另需 PostgreSQL／RabbitMQ／Redis | 不需要任何資料庫／訊息佇列／volume |

## 目錄

```
onlyoffice-lite/
├─ src/
│  ├─ main.rs          # Axum 路由、啟動
│  ├─ ws.rs            # Engine.IO v4 / Socket.IO 與 ONLYOFFICE 訊息處理
│  ├─ session.rs       # 記憶體 session、鎖、增量、x2t 收尾、回呼
│  ├─ x2t.rs           # OOXML/ODF → Editor.bin 與 changes → 原格式重組
│  ├─ static_files.rs  # web-apps/sdkjs/fonts/themes 與版本前綴
│  ├─ cache.rs         # /cache/files 簽章 URL 與下載
│  ├─ fetch.rs         # SSRF 防護下載與回呼重試
│  ├─ config.rs        # 環境變數設定
│  ├─ jwt.rs           # HS256 JWT
│  └─ util.rs          # 格式對應與工具
├─ Dockerfile          # 多階段：Rust build → 官方 donor 資產 → ubuntu:24.04 runtime
├─ docker-compose.yml  # 獨立部署（onlyoffice-net，可供其他容器共用）
├─ .env.example        # 部署設定範例（複製為 `.env`）
├─ INTEGRATION.md      # 其他專案／容器整合指南
├─ LICENSE             # AGPL-3.0 + ONLYOFFICE 附加條款
├─ NOTICE              # 原開發者與修改聲明
├─ third_party/        # 上游 3rd-Party.txt 與第三方授權檔
├─ .gitignore
└─ README.md
```
