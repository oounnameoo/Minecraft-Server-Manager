# MCM — Minecraft Server Manager

> **Original Codebase Attribution:** Based on [Minecraft-Container-Manager](https://github.com/ChokunPlayZ/Minecraft-Container-Manager) by [ChokunPlayZ](https://github.com/ChokunPlayZ), rebuilt with a **Rust (Axum + SQLite)** backend, a **React / Vite / TanStack Router** frontend, and packaged for **Docker** (`linux/amd64` & `linux/arm64`).

MCM is a self-hosted Minecraft server control panel designed to run cleanly inside **Docker** on Linux, macOS, and Windows. The production Docker image bundles **OpenJDK 17**, **Eclipse Temurin 21**, and **Eclipse Temurin 25** so you can host modern and legacy Minecraft servers, modpacks, and proxies side-by-side with a single `docker compose up -d --build`.

---

## Quick Start (Docker)

```bash
git clone https://github.com/oounnameoo/Minecraft-Server-Manager.git
cd Minecraft-Server-Manager
docker compose up -d --build
```

Then open **`https://localhost:8080`** (plain HTTP on `:8080` automatically redirects to HTTPS) to create the first administrator account.

All panel state, SQLite data, backups, and Minecraft server worlds persist in the named `mcm-data` Docker volume (never pass `-v` to `docker compose down` if you want to keep your servers).

### Optional Docker Compose Overrides

- **Link accounts & SSO with Steam Server Manager (SSM)** on the same host:
  ```bash
  docker volume create panel-link
  docker compose -f docker-compose.yml -f compose.link.yml up -d --build
  ```
  Run the matching `compose.link.yml` override in [Steam-Server-Manager](https://github.com/oounnameoo/Steam-Server-Manager) to keep users, passwords, and 2FA synced with one-click single sign-on between panels.

- **Proxmox / Linux LXC hosts** (accurate LXC container RAM reporting):
  ```bash
  docker compose -f docker-compose.yml -f compose.lxc.yml up -d --build
  ```

- **Pre-built multi-architecture GHCR image (`linux/amd64` + `linux/arm64`):**
  ```bash
  docker pull ghcr.io/oounnameoo/minecraft-server-manager:latest
  ```
  Or build locally with Docker Buildx:
  ```bash
  make docker-buildx IMAGE_TAG=ghcr.io/oounnameoo/minecraft-server-manager:latest
  ```

---

## Features (v2.0.0)

- **Multi-Flavor Minecraft Hosting:** Vanilla, Paper, Purpur, Spigot, CraftBukkit, Fabric, Quilt, Forge, NeoForge, Mohist, Arclight, Magma, Velocity, Waterfall, BungeeCord, and custom JARs — with exact version/build installation, upgrades, and downgrades.
- **Modpacks & Mod Ecosystem:** Full modpack engine supporting Modrinth (`.mrpack`), CurseForge (`.zip`), and official FTB server packs (skipping client-only mods with Modrinth SHA-1 fallback), plus built-in Modrinth, CurseForge, Hangar, and Spiget browsers, dependency resolution, and batch mod updates.
- **Real-Time Console, Files & Backups:** Interactive WebSocket console, file manager with text/NBT editors and streaming downloads, live SSE progress bars across installs/backups/uploads, scheduled backup/command chains, and local or S3-compatible backups.
- **Worlds, Players & Server Tuning:** World CRUD/import/export, saved player data & NBT inventory editor, visual MOTD designer, `server.properties` editor with automatic port sync and restart, and automatic Cloudflare / Porkbun / DigitalOcean / Route 53 DNS SRV publishing.
- **Modern UI & Security:** Light & dark workspace, solid sticky toolbars, floating **Go to top** navigation, Argon2id password hashing, CSRF protection, native HTTPS with same-port HTTP→HTTPS redirects, email-first sign-in with method selector, RFC 6238 TOTP 2FA with QR code enrollment, optional passwordless 2FA sign-in, RBAC per-server permissions, and MCM ↔ SSM account linking + SSO.

---

## Environment Variables

See [.env.example](.env.example) for a ready-to-copy configuration template.

| Variable | Default | Description |
| --- | --- | --- |
| `MCM_PANEL_PORT` | `8080` | Host port exposed for the web panel. |
| `MCM_HTTP_ONLY` | `false` | Serve plain HTTP instead of native HTTPS (only when behind a TLS reverse proxy). |
| `MCM_TLS_REDIRECT` | `true` | Redirect plain HTTP to HTTPS on the panel port (`301`/`308`). |
| `MCM_TLS_CERT` / `MCM_TLS_KEY` | *(auto)* | Optional PEM certificate and key paths inside the container (auto-generates a self-signed cert if unset). |
| `MCM_TLS_SANS` | *(empty)* | Optional comma-separated extra hostnames/IPs for the auto-generated certificate. |
| `MCM_HOST_MEMORY_MB` | *(auto)* | Optional host RAM override in MB (useful on nested LXC hosts without `compose.lxc.yml`). |
| `MCM_SESSION_SECRET` | *(auto)* | Optional session secret (auto-generated and persisted in SQLite when unset). |
| `TZ` | `UTC` | Timezone for logs and scheduled tasks. |
| `CURSEFORGE_API_KEY` | *(empty)* | Optional shared CurseForge API key fallback (can also be set in App Settings). |
| `MCM_S3_*` | *(empty)* | Optional S3-compatible backup target (`ENDPOINT`, `ACCESS_KEY`, `SECRET_KEY`, `BUCKET`, `REGION`). |
| `MCM_LINK_DIR` | *(empty)* | Shared volume path (`/var/lib/panel-link`) for account sync & SSO with SSM. |
| `MCM_LINK_PEER_NAME` | `Steam Server Manager` | Label shown on the peer panel switcher button. |
| `MCM_LINK_PEER_URL` | *(auto)* | Optional explicit peer panel URL (defaults to same host on `MCM_LINK_PEER_PORT`). |
| `MCM_LINK_PEER_PORT` | `8443` | Port used when deriving the SSM URL automatically. |
| `MCM_LINK_SECRET` | *(auto)* | Optional shared HMAC secret (auto-generated inside `MCM_LINK_DIR` when unset). |

---

## Development & Verification

```bash
# Run full workspace build, Rust tests, and frontend lint/typecheck/tests/build
make verify

# Run Rust Clippy checks
make lint
```

GitHub Actions automatically runs:
- [.github/workflows/verify.yml](.github/workflows/verify.yml) — builds and verifies Rust & web tests on both `amd64` and `arm64`.
- [.github/workflows/docker-image.yml](.github/workflows/docker-image.yml) — builds & pushes multi-arch Docker images (`linux/amd64`, `linux/arm64`) to GHCR and publishes a GitHub Release on `v*` tags.
