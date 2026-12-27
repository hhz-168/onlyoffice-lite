# onlyoffice-lite

[繁體中文](README.md) | English

A lightweight, in-memory ONLYOFFICE-compatible document service that deploys as a single Docker container and can be shared by multiple integrators to embed viewing/editing of Office attachments.

It does not rewrite the Office engine. It keeps ONLYOFFICE's frontend (`web-apps` / `sdkjs`) and C++ conversion core (`x2t`), and replaces the original Node.js DocService, Nginx, supervisord/cron and other resident services with a single Rust (Axum + Tokio) service. PostgreSQL / RabbitMQ / Redis are not needed either.

> **Unofficial project.** This is not an official ONLYOFFICE product and is not endorsed by Ascensio System SIA.

## License and commercial use

This project contains and modifies ONLYOFFICE Document Server's `web-apps`, `sdkjs` and `x2t`, which are licensed by Ascensio System SIA under the **GNU AGPL v3** (with Section 7 additional terms). Therefore **this project as a whole is licensed under AGPL-3.0-only**, not MIT. See [`LICENSE`](LICENSE) for the full terms and [`NOTICE`](NOTICE) plus the `/about` page for original-developer and modification notices.

Practical points for commercial use (not legal advice; consult a lawyer before commercial deployment):

1. **Scope of copyleft**: If your commercial product and `onlyoffice-lite` are separate programs (different containers, interacting over HTTP/WebSocket/JWT, not linked or merged into one derivative work), AGPL obligations in principle fall on the `onlyoffice-lite` side only. An integrator that only talks to it via URLs, JWT and signed callbacks, without including ONLYOFFICE source or assets, can remain closed-source. This depends on the actual integration.
2. **Corresponding Source**: AGPL §13 requires offering the Corresponding Source (including your modifications, build method and Dockerfile) to users interacting with `onlyoffice-lite` over a network. Publish the source (or a written offer) and set `OO_LITE_SOURCE_URL` in `.env` to the source repository URL; the `/about` page displays that link and license information. The public source repository is <https://github.com/hhz-168/onlyoffice-lite>.
3. **Attribution and modification notices**: Keep ONLYOFFICE copyright/license notices, state that this is a modified version (with modification dates) and credit Ascensio System SIA. `LICENSE`, `3rd-Party.txt` and third-party license files ship in the image under `/opt/onlyoffice/licenses/` and are available from `/about`, `/license` and `/3rd-party`. Non-program content (icons, illustrations, documentation) is CC BY-SA 4.0.
4. **Trademark**: AGPL does not grant ONLYOFFICE trademark rights. Follow the [ONLYOFFICE Trademark Policy](https://www.onlyoffice.com/trademark-policy); do not imply this is an official or endorsed product.
5. **Avoiding AGPL obligations**: You may purchase a commercial license from Ascensio System SIA and deploy under those terms instead.

> If your business model does not allow publishing the `onlyoffice-lite` source, you must use a commercial license; AGPL does not permit offering a closed-source network service based on it.

## Design

- **Single Rust binary** serving:
  - Static assets: `/web-apps`, `/sdkjs`, `/fonts`, `/dictionaries`, `document_editor_service_worker.js`, `themes.json`
  - ONLYOFFICE frontend-compatible API: `/web-apps/apps/api/documents/api.js`, `/document-formats`, `/cache/files/*`, `/upload/*`
  - Engine.IO v4 / Socket.IO WebSocket: `/doc/:docid/c/`
  - Health check: `/healthcheck`
- **Documents live entirely in memory**:
  - On open, the source attachment is downloaded and `x2t` produces `Editor.bin` (including images) stored in an in-memory session.
  - During editing, `saveChanges` increments accumulate in memory.
  - On `forceSave` or when the last editor closes, `x2t` reassembles OOXML/ODF/RTF/CSV with `m_bFromChanges=true` and delivers it to the integrator via a signed callback.
  - No PostgreSQL / RabbitMQ / Redis, no persistent volume; restarting the process clears everything.
- **Frontend state-machine compatibility**: after connecting, the service pushes a `license` message to trigger the official frontend's `asc_LoadDocument()` / `auth` flow, and returns `auth`, `documentOpen`, `saveLock`, `saveChanges`, `unSaveLock`, `forceSaveStart`, `forceSave`, `locks` events.
- **Official C++ engine**: `x2t` and its shared libraries are extracted from the `onlyoffice/documentserver:10.0.0` donor image at Docker build time only. Font lists, presentation themes and the JS cache are also generated at build time, so container startup needs no minutes-long initialization. ONLYOFFICE assets are **not** stored in this repository.
- **Security**: JWT (HS256) validation for `document.url` / `callbackUrl` / signed cache URLs; SSRF protection (private IPs denied by default, allow via `OO_LITE_ALLOW_PRIVATE_IP` and `OO_LITE_ALLOW_FETCH_HOSTS`); upload, document, change and session size limits.

## Supported formats

- Word: `.docx`, `.doc`, `.odt`, `.rtf`, `.txt`, `.docm`, `.dotx`, `.dot`
- Excel: `.xlsx`, `.xls`, `.ods`, `.csv`, `.xlsm`, `.xltx`
- PowerPoint: `.pptx`, `.ppt`, `.odp`, `.pptm`, `.potx`

Editable formats follow `editable_ext` in `src/util.rs` (e.g. `.docx/.xlsx/.pptx/.odt/.ods/.odp/.rtf/.csv`); saving writes back in the original format.

## Build and run (standalone container, shareable)

```powershell
# 1. Prepare configuration (first time)
copy .env.example .env
#    Edit ONLYOFFICE_JWT_SECRET in .env (all integrators share it,
#    or list theirs in OO_LITE_JWT_SECRETS)

# 2. Build and start (creates the fixed Docker network: onlyoffice-net)
docker compose up -d --build

# 3. Health check
curl http://localhost:8082/healthcheck
```

Or without Compose, using `docker run` directly (create and join `onlyoffice-net` yourself):

```powershell
docker build -t onlyoffice-lite:local .
docker network create onlyoffice-net
docker run -d --name onlyoffice-lite --network onlyoffice-net -p 8082:80 `
  -e OO_LITE_JWT_SECRET=change-me-to-a-long-random-secret `
  -e OO_LITE_PUBLIC_URL=http://localhost:8082 `
  -e OO_LITE_INTERNAL_URL=http://onlyoffice-lite `
  -e OO_LITE_ALLOW_PRIVATE_IP=true `
  -e OO_LITE_SOURCE_URL=https://github.com/hhz-168/onlyoffice-lite `
  onlyoffice-lite:local
```

### Sharing with other containers

> **Full cross-project integration guide (Compose setup, JWT-signed config, frontend embedding, callback implementation, troubleshooting): [`INTEGRATION.md`](INTEGRATION.md)** (Traditional Chinese).

- This container is a **shared service**: any other Compose project can join the external `onlyoffice-net` network.
- Integrator containers reach it as host `onlyoffice-lite` on `onlyoffice-net`; browsers use `ONLYOFFICE_PUBLIC_URL` (default `http://localhost:8082`).
- The `document.url` and `editorConfig.callbackUrl` given to the editor must be reachable from the onlyoffice-lite container (e.g. `http://webmaila:8080/...` on the same network).
- `OO_LITE_ALLOW_PRIVATE_IP=true` by default in Compose allows downloading/calling back to Docker-internal private IPs; add `OO_LITE_ALLOW_FETCH_HOSTS=webmaila,otherapp` for other hostnames.
- **JWT secret**: integrators can share `OO_LITE_JWT_SECRET`, or list per-integrator secrets comma-separated in `OO_LITE_JWT_SECRETS`. Session tokens and save callbacks are signed with **that integrator's own secret**.
- `document.key` (docid) must be globally unique across integrators (prefix it, e.g. `webmaila-<id>`).
- Concurrent sessions are capped by `OO_LITE_MAX_SESSIONS` (default 32); in-memory sessions finalize after the last connection closes and are cleared on container restart.

### Environment variables

| Variable | Default | Description |
| --- | --- | --- |
| `OO_LITE_JWT_SECRET` (or `JWT_SECRET`) | required | Primary HS256 JWT secret |
| `OO_LITE_JWT_SECRETS` | empty | Extra accepted JWT secrets (comma-separated) for integrators with their own secret |
| `OO_LITE_CACHE_SECRET` | same as JWT secret | Key for signed cache URLs |
| `OO_LITE_PUBLIC_URL` | derived from request | Browser-facing URL of this service (for signed URLs) |
| `OO_LITE_SOURCE_URL` | empty | Public source repository URL (AGPL §13), shown on `/about`; set it for any real deployment |
| `OO_LITE_INTERNAL_URL` | same as `PUBLIC_URL` | Container-to-container URL (Compose: `http://onlyoffice-lite`) |
| `OO_LITE_VERSION` | `10.0.0-lite` | Static asset version prefix / frontend buildVersion |
| `OO_LITE_ALLOW_PRIVATE_IP` | `false` | Allow downloading/calling back to private IPs (needed on Docker internal networks) |
| `OO_LITE_ALLOW_FETCH_HOSTS` | empty | Extra allowed hostnames (comma-separated) |
| `OO_LITE_MAX_SESSIONS` | `32` | Maximum concurrent in-memory document sessions |
| `OO_LITE_MAX_CHANGES_BYTES` | `150 MiB` | Per-document accumulated increment size limit |
| `OO_LITE_X2T_TIMEOUT_SECS` | `60` | Per-conversion x2t timeout |
| `OO_LITE_CLOSE_GRACE_MS` | `30000` | Grace period after the last WebSocket drops unexpectedly before finalizing |
| `OO_LITE_PORT` / `OO_LITE_BIND` | `80` / `0.0.0.0` | Listen address |

## Measured results (local E2E)

Compared with the original `onlyoffice/documentserver:latest` (10.0.0) on the same Windows Docker Desktop host:

| Metric | Original ONLYOFFICE 10.0.0 | onlyoffice-lite | Change |
| --- | ---: | ---: | --- |
| Docker image size | 3.14 GB | 1.12 GB | about **-64%** |
| Resident processes | 10 | 1 | single Rust process |
| Resident memory (idle) | 1.172 GiB | 3.7 MiB | about **-99.7%** |
| Memory with one `.docx` open | 1.182 GiB | 15.9–17.1 MiB | about **-98.6%** |
| Time to fully ready | about **205 s** | **0.57 s** | about **-99.7%** |

Server-side document-open latency (`auth` → `documentOpen`) was comparable or slightly faster than the original across `.docx` / `.xlsx` / `.pptx`; browser-side `onDocumentReady` was nearly identical (dominated by frontend asset loading). See the [Chinese README](README.md) for full measurements.

## Repository layout

```
onlyoffice-lite/
├─ src/                 # Rust service (Axum routes, Engine.IO/Socket.IO, sessions, x2t, config, JWT)
├─ Dockerfile           # Multi-stage: Rust build → upstream donor assets → ubuntu:24.04 runtime
├─ docker-compose.yml   # Standalone deployment (onlyoffice-net, shareable)
├─ .env.example         # Deployment configuration example (copy to .env)
├─ INTEGRATION.md       # Integration guide for other projects/containers (zh-TW)
├─ LICENSE              # AGPL-3.0 + ONLYOFFICE additional terms
├─ NOTICE               # Original developer and modification notices
├─ third_party/         # Upstream 3rd-Party.txt and third-party license files
├─ README.md            # Traditional Chinese README
└─ README.en.md         # This file
```
