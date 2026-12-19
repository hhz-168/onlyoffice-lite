# 在其他專案中使用 onlyoffice-lite（整合指南）

這份文件說明**任何專案／容器**如何共用同一個 `onlyoffice-lite` 服務，在網頁中嵌入 Office 文件檢視／編輯，並把編輯結果存回自己的系統。

`onlyoffice-lite` 對外提供的仍是與官方 ONLYOFFICE Document Server 相容的介面：

- 前端 JS：`/web-apps/apps/api/documents/api.js`（`DocsAPI.DocEditor`）
- 編輯器 WebSocket：`/doc/:docid/c/`（Engine.IO v4 / Socket.IO）
- 簽章檔案下載：`/cache/files/*`
- 圖片上傳：`/upload/:docid`
- 健康檢查：`/healthcheck`（回傳 `true`）
- 授權資訊：`/about`、`/license`、`/3rd-party`

> 已跑起來的服務（預設 `http://localhost:8082`）即可直接共用；以下步驟 1 為啟動服務，步驟 2 起為整合端要做的事。

---

## 0. 整體流程

```
瀏覽器 ──(1) 載入 api.js + 編輯器 iframe──▶ onlyoffice-lite
   │                                           │
   │                               (2) 下載 document.url（原始檔案）
   │                                           │
   │                                           ▼
整合端後端 ◀──(3) POST callbackUrl（status=1 已開啟）── onlyoffice-lite
   ▲                                           │
   │                               (4) 使用者編輯；WS 增量留在記憶體
   │                                           │
   │                               (5) 關閉/forceSave；x2t 重組檔案
   │                                           ▼
整合端後端 ◀──(6) POST callbackUrl（status=2/4/6，含簽章 url）── onlyoffice-lite
   │
   └─(7) GET 簽章 url 下載新檔案 → 存回自己的系統；回傳 {"error": 0}
```

`onlyoffice-lite` **不需要資料庫或 volume**，文件狀態只存在記憶體 session，服務重啟即清空；因此整合端必須在 callback 時把結果檔案存回自己的儲存體（如上圖步驟 7）。

---

## 1. 啟動共用的 onlyoffice-lite（一次性）

在 `onlyoffice-lite` 專案目錄：

```powershell
copy .env.example .env
# 編輯 .env：設定 ONLYOFFICE_JWT_SECRET（所有整合端共用，或用 OO_LITE_JWT_SECRETS 列多組）
docker compose up -d --build
curl http://localhost:8082/healthcheck   # 應回傳 true
```

這會建立：

- 容器 `onlyoffice-lite`（容器內埠 80，主機埠 `ONLYOFFICE_PORT`，預設 `8082`）
- Docker 網路 `onlyoffice-net`（固定名稱，其他 Compose 專案以 `external: true` 加入）

---

## 2. 讓你的專案加入網路

假設你的專案叫 `my-app`，Compose 服務名稱為 `my-app`（在網路上即 DNS 名稱 `my-app`）。在它的 `docker-compose.yml`：

```yaml
services:
  my-app:
    build: .
    ports:
      - "9000:9000"
    environment:
      # 瀏覽器連到的 onlyoffice-lite（區網使用請換成 http://<主機IP>:8082）
      ONLYOFFICE_PUBLIC_URL: http://localhost:8082
      # 與 onlyoffice-lite 共用的 HS256 secret
      ONLYOFFICE_JWT_SECRET: webmaila-onlyoffice-shared-secret-change-me
    networks:
      - onlyoffice-net

networks:
  onlyoffice-net:
    external: true
```

重點：

- 服務名稱（`my-app`）就是 onlyoffice-lite 容器可以連到的 hostname，**不要只監聽 `127.0.0.1`**（容器內要聽 `0.0.0.0`）。
- 若你的專案不在 Docker（直接跑在 host），可讓 URL 指向 `http://host.docker.internal:<port>`（Linux Docker 需額外設定 host-gateway）；最省事的方式仍是同網路的容器。

---

## 3. onlyoffice-lite 端需要注意的設定

`onlyoffice-lite/.env`（或 `docker-compose.yml` 的 environment）：

| 變數 | 建議值 | 說明 |
| --- | --- | --- |
| `ONLYOFFICE_JWT_SECRET`（→ `OO_LITE_JWT_SECRET`） | 隨機長字串 | 主 JWT secret；所有整合端共用同一組即可 |
| `OO_LITE_JWT_SECRETS` | 逗號分隔 | 若不同整合端想各用各的 secret，把額外的 secret 列在這裡；驗證到哪組，該文件的 session token 與 callback JWT 就用哪組簽章 |
| `OO_LITE_PUBLIC_URL` | `http://localhost:8082` 或對外網址 | 瀏覽器載入靜態資源／編輯器用的 URL |
| `OO_LITE_INTERNAL_URL` | `http://onlyoffice-lite` | **整合端呼叫 callback 時，下載編輯結果的 URL 基底**；整合端必須能連到這個位址（同網路即可） |
| `OO_LITE_ALLOW_PRIVATE_IP` | `true`（Compose 預設） | 允許下載／回呼 Docker 內網私有 IP |
| `OO_LITE_ALLOW_FETCH_HOSTS` | 選填，如 `my-app,webmaila` | 額外允許的主機名稱（逗號分隔）；不想全面放行私有 IP 時可用 |
| `OO_LITE_SOURCE_URL` | 你的公開 repo URL | AGPL §13 原始碼提供連結，顯示於 `/about` |
| `OO_LITE_MAX_SESSIONS` | `32` | 同時存在的記憶體 session 上限 |
| `OO_LITE_CLOSE_GRACE_MS` | `30000` | 最後一條 WS 意外斷線後等待重連再收尾 |

`/healthcheck` 可用來做啟動時的健康檢查。

---

## 4. 後端：產生簽章設定（HS256 JWT）

編輯器需要一份 config JSON，並用 JWT secret 以 **HS256** 簽章，把 token 一併放在 config 的 `token` 欄位（或作為 `new DocsAPI.DocEditor` 的第二個參數）。

### config 範例

```json
{
  "documentType": "word",
  "type": "desktop",
  "width": "100%",
  "height": "100%",
  "document": {
    "fileType": "docx",
    "key": "myapp-9f2c7b1e4a6d8c0f",
    "title": "合約_v2.docx",
    "url": "http://my-app:9000/files/9f2c7b1e4a6d8c0f?v=1734567890",
    "permissions": { "edit": true, "download": true, "print": true, "comment": true }
  },
  "editorConfig": {
    "mode": "edit",
    "lang": "zh-TW",
    "callbackUrl": "http://my-app:9000/api/office/callback?file=9f2c7b1e4a6d8c0f",
    "user": { "id": "alice@example.com", "name": "Alice" },
    "customization": {
      "autosave": true,
      "forcesave": true,
      "uiTheme": "theme-light",
      "help": false,
      "compactRightMenu": true
    }
  }
}
```

### 欄位規則

| 欄位 | 規則 |
| --- | --- |
| `document.key` | 本次文件版本的唯一 id（亦即 WS 的 `docid`）。只允許 `A-Z a-z 0-9 - _ . =`，最長 240 字元。**共用服務時請加前綴**（如 `myapp-...`）確保全域唯一；內容變更時務必換新 key（可用內容 hash 或 size+mtime） |
| `document.fileType` | 副檔名不帶點，如 `docx`、`xlsx`、`pptx`、`odt`、`ods`、`odp`、`rtf`、`csv` |
| `document.url` | onlyoffice-lite **容器**要抓的原始檔 URL。可由簽章 query token 保護；必須直接回 200（不跟隨重新導向） |
| `document.title` | 檔名（含副檔名） |
| `document.permissions.edit` | `true` 才允許編輯；否則唯讀 |
| `editorConfig.mode` | `"edit"` 或 `"view"` |
| `editorConfig.callbackUrl` | onlyoffice-lite **容器**要 POST 的 URL；若無存檔需求可省略（僅檢視） |
| `editorConfig.user` | `{ id, name }`，會顯示在協作與回呼 payload |
| `editorConfig.lang` | 前端語系，如 `zh-TW`、`en-US` |

> onlyoffice-lite 對 token 的驗證要求：HS256 簽章正確、`document.key` 等於連線的 docid、`document.url` 非空、`editorConfig` 是物件。

### Node.js 簽章範例

```js
import crypto from 'node:crypto';

function signJwt(payload, secret) {
  const b64u = (v) => Buffer.from(v).toString('base64url');
  const h = b64u(JSON.stringify({ alg: 'HS256', typ: 'JWT' }));
  const p = b64u(JSON.stringify(payload));
  const s = crypto.createHmac('sha256', secret).update(`${h}.${p}`).digest('base64url');
  return `${h}.${p}.${s}`;
}

const config = { /* 上面的 config */ };
config.token = signJwt(config, process.env.ONLYOFFICE_JWT_SECRET);
```

（也可用 `jsonwebtoken`：`jwt.sign(config, secret, { algorithm: 'HS256', noTimestamp: true })`。）

### 支援格式

- Word：`docx`、`doc`、`odt`、`rtf`、`txt`、`docm`、`dotx`、`dot`
- Excel：`xlsx`、`xls`、`ods`、`csv`、`xlsm`、`xltx`
- PowerPoint：`pptx`、`ppt`、`odp`、`pptm`、`potx`

可編輯格式：`docx`、`xlsx`、`pptx`、`odt`、`ods`、`odp`、`rtf`、`csv`（另含 `docm`、`xlsm`、`pptm`）。

---

## 5. 前端：嵌入編輯器

在整合端頁面載入 onlyoffice-lite 的 `api.js`（注意用**瀏覽器**可連到的位址），再建立 `DocsAPI.DocEditor`：

```html
<div id="office-placeholder" style="height: 80vh"></div>
<script src="http://localhost:8082/web-apps/apps/api/documents/api.js"></script>
<script>
  const config = /* 由後端輸出的 config，已含 token */;
  config.events = {
    onDocumentReady: () => console.log('ready'),
    onError: (e) => console.error('office error', e),
    onDocumentStateChange: (e) => console.log('modified', e),
  };
  const editor = new DocsAPI.DocEditor('office-placeholder', config);
</script>
```

也可以讓後端輸出完整 HTML 頁面，再用 iframe 嵌入（WebMailA 即採此方式）。

---

## 6. 後端：實作 callback

onlyoffice-lite 會在下列時機以 `POST`（`Content-Type: application/json`）呼叫 `callbackUrl`：

| `status` | 意義 | 整合端要做的事 |
| ---: | --- | --- |
| `1` | 文件已開啟編輯 | 記錄即可 |
| `2` | 可儲存（最後連線關閉且有變更） | **依 `url` 下載新檔案並覆寫原檔** |
| `4` | 已關閉且無變更 | 不需處理 |
| `6` | 強制儲存（編輯中按儲存／autosave forceSave） | **依 `url` 下載新檔案並覆寫原檔** |

Callback 請求：

- Header：`Authorization: Bearer <jwt>`
- Body JSON 也包含 `token`（同一組 JWT）、`key`、`status`、`users`、`actions`、`url`、`history`、`lastsave`、`notmodified`、`userdata` 等欄位。
- JWT 使用**驗證該文件 session 的那組 secret** 簽章（若整合端使用 `OO_LITE_JWT_SECRETS` 中的第二組，則以第二組簽章）。
- 整合端必須回 HTTP 200 與 JSON `{"error": 0}`；若回非 0 或 5xx，onlyoffice-lite 會重試（預設 `OO_LITE_CALLBACK_RETRIES=3`）。
- `url` 指向 onlyoffice-lite 的簽章下載路徑（基底為 `OO_LITE_INTERNAL_URL`），**請在 callback 處理當下就下載**；逾時或回呼失敗後該結果會被清除。

### Node.js 範例（Express）

```js
import express from 'express';
import crypto from 'node:crypto';

const SECRET = process.env.ONLYOFFICE_JWT_SECRET;

function verifyJwt(token, secret) {
  const [h, p, s] = token.split('.');
  const expect = crypto.createHmac('sha256', secret).update(`${h}.${p}`).digest('base64url');
  if (s !== expect) throw new Error('bad signature');
  return JSON.parse(Buffer.from(p, 'base64url').toString('utf8'));
}

app.post('/api/office/callback', express.json(), async (req, res) => {
  try {
    const bearer = (req.headers.authorization || '').replace(/^Bearer\s+/i, '');
    const token = req.body.token || bearer;
    const payload = verifyJwt(token, SECRET);       // 驗章
    const status = payload.status ?? req.body.status;

    if (status === 2 || status === 6) {
      const url = payload.url ?? req.body.url;
      const r = await fetch(url);                   // 立刻下載新檔案
      if (!r.ok) throw new Error(`fetch result ${r.status}`);
      const bytes = Buffer.from(await r.arrayBuffer());
      await saveToMyStorage(payload.key, bytes);    // 存回自己的系統
    }
    res.json({ error: 0 });                         // 必須回 error: 0
  } catch (e) {
    console.error('office callback failed', e);
    res.json({ error: 1 });
  }
});
```

> 注意：整合端若把自己額外的 query token 放在 `callbackUrl`（如 WebMailA 的 `?token=`），請自行驗證；`callbackUrl` 本身即由 onlyoffice-lite 從已驗章的編輯器 config 取得，不會被任意改寫。

### 原始文件下載端點

`document.url` 的 GET 端點只要在 onlyoffice-lite 容器內可連即可（同網路的服務名稱，或 `host.docker.internal`）。建議像上面範例一樣在 URL 帶上簽章 token 或不可猜測的 id，避免別人直接讀取。onlyoffice-lite **不會**附加任何 Authorization header 去下載原始檔。

---

## 7. 多個整合端共用與 secret 管理

- **推薦**：所有整合端使用同一組 `ONLYOFFICE_JWT_SECRET`。
- **各用各的 secret**：在 onlyoffice-lite 的 `.env` 設定

  ```dotenv
  ONLYOFFICE_JWT_SECRET=primary-secret
  OO_LITE_JWT_SECRETS=my-app-secret,another-app-secret
  ```

  驗證時會依序嘗試；某文件由哪組 secret 通過驗證，該文件的 session token 與保存回呼 JWT 就會以**那一組**簽章，整合端用自己的 secret 驗證即可。
- `document.key`（docid）需**全域唯一**：請各整合端加前綴（例如 `myapp-<hash>`、`webmaila-<hash>`）。
- 同時 session 上限（`OO_LITE_MAX_SESSIONS`，預設 32）由共用實例統一計算；空閒 session 會在 `OO_LITE_SESSION_IDLE_TTL_SECS`（900 秒）後回收。
- 若整合端與 onlyoffice-lite 不在同一個 Docker 網路，`OO_LITE_INTERNAL_URL` 需設成整合端能連到的位址（例如 `http://host.docker.internal:8082`），並在 `OO_LITE_ALLOW_FETCH_HOSTS` 放行整合端主機。

---

## 8. 疑難排解

| 症狀 | 可能原因與解法 |
| --- | --- |
| 編輯器出現 `JWT error` / `auth result=0` | secret 不一致；確認整合端與 onlyoffice-lite 的 secret 相同，或已列在 `OO_LITE_JWT_SECRETS`。token 需為 HS256，且 claims 含 `document.key`（等於 docid）、`document.url`、`editorConfig` |
| 編輯器一直轉圈或 `documentOpen failed` | onlyoffice-lite 無法下載 `document.url`：確認 URL 在 onlyoffice-lite 容器內可達（用服務名稱，不是 `localhost`）、回 200 且無轉址；必要時設 `OO_LITE_ALLOW_FETCH_HOSTS=my-app` 或 `OO_LITE_ALLOW_PRIVATE_IP=true` |
| callback 沒收到 | `callbackUrl` 在 onlyoffice-lite 容器內不可達、或整合端只聽 `127.0.0.1`；確認服務在 `onlyoffice-net` 上且 host 被允許 |
| callback 收到但 `{"error":1}` 一直重試 | 檢查 JWT 驗章用對 secret、`status` 與 `url` 讀取正確；回傳必須是 HTTP 200 + `{"error":0}` |
| 下載 `url` 失敗 | 整合端不在 `onlyoffice-net`，或 `OO_LITE_INTERNAL_URL` 設定不對；把整合端加入 `onlyoffice-net`，或把 `OO_LITE_INTERNAL_URL` 設為整合端可達的位址 |
| 同一檔案反覆修改後看到舊內容 | `document.key` 沒隨內容更新；每次內容變更請換新 key |
| 檔案打開是唯讀 | `editorConfig.mode` 非 `edit`、`document.permissions.edit` 為 false，或副檔名不在可編輯清單 |
| 連線短暫中斷就跳唯讀 | onlyoffice-lite 已修正重連設定（`reconnection.delay=2000ms`）並預設 30 秒寬限；若仍發生，檢查是否有 proxy 中斷 WebSocket 超過 30 秒 |
| 編輯中的圖片上傳失敗 | 前端圖片上傳 `/upload/:docid` 需帶該文件的 Bearer JWT；確認整合端沒有阻擋該請求（由瀏覽器直接打 onlyoffice-lite） |

---

## 9. 參考實作

本 repo 同層的 [`../WebMailA`](../WebMailA) 是一個完整整合範例：

- `crates/webmail-core/src/office.rs`：產生簽章 config（`build_editor_session`）
- `crates/webmail-server/src/lib.rs`：`/api/office/download`（原始檔）、`/api/office/callback`（驗章、下載結果、寫回附件）
- `web/src/components/OnlyOfficeModal.svelte`：前端 iframe 嵌入（含「關於／授權」連結）

其 `docker-compose.yml` 亦示範了以 `external: true` 加入 `onlyoffice-net` 的寫法。
