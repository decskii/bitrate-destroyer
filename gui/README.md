# HOLD-LINE 2006 — Rust GUI for `bitrate-destroyer`

A 2006 call-centre / PBX hold-terminal desktop & local-web GUI built in Rust.

## Workspace Layout

- `crates/bitrate-destroyer-core` — Pure Rust port of the FFmpeg DSP filtergraph, presets, Keep-Video MP4 remuxing, Tunnel Mode packet loss, stage timeouts, and multi-hop telecom codec pipeline (no Python required at runtime).
- `ui/` — Shared HTML/CSS/JS PBX switchboard frontend (live dot-matrix LCD spectrum, stage LEDs, A/B audition player, Caller Queue, waveform trim selector, thermal Destruction Receipt, Web Audio DTMF SFX).
- `src-tauri/` — **Primary Tauri v2 desktop app** (native window, OS drag-and-drop, Save As, Reveal in Folder, allowlisted `pbx://` audio streaming with HTTP `Range` support).
- `crates/bitrate-destroyer-web` — **Optional local web server mode** serving the exact same embedded UI on `http://127.0.0.1:4747`.

## Running

### Desktop App (Primary)

```bash
cd gui
cargo run -p bitrate-destroyer-gui
```

### Local Web Browser Mode (Option / Feature)

Either pass `--web` to the desktop binary:

```bash
cd gui
cargo run -p bitrate-destroyer-gui -- --web
```

Or run the lightweight web-only binary directly:

```bash
cd gui
cargo run -p bitrate-destroyer-web
```

Optional flags for web mode:
- `--port 4747` — TCP port on `127.0.0.1`
- `--no-open` — do not auto-open browser
- `--allowed-host pbx.example.com` — allow a specific HTTPS hostname when running behind a TLS reverse proxy or **Cloudflare Tunnel (`cloudflared`)**

## Security, TLS/SSL & Cloudflare Tunnel Readiness

- **Localhost-only binding**: Web mode binds strictly to `127.0.0.1` with `Host` (DNS rebinding) and `Origin`/`Sec-Fetch-Site` (CSRF) enforcement.
- **Defense in depth**: Opaque 128-bit random job IDs prevent sequential job enumeration, and concurrent processing is capped at 4 active jobs (`429 Too Many Requests` when saturated).
- **OWASP Headers**: Strict `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`, `Permissions-Policy`, and `Cache-Control: no-store` on `/api/*`.
- **TLS/SSL & Cloudflare Tunnel**: When fronted by Cloudflare Tunnel (`cloudflared tunnel --url http://127.0.0.1:4747`) or any TLS reverse proxy (Caddy/nginx) with `--allowed-host yourdomain.com`:
  - `Strict-Transport-Security` (HSTS) is automatically emitted whenever `X-Forwarded-Proto: https` is present.
  - Recommended Cloudflare settings: **SSL/TLS Mode = Full (Strict)**, **Always Use HTTPS = On**, **Minimum TLS Version = 1.2+**, and **Cloudflare Access** (Zero Trust) to authenticate callers.

> [!WARNING]
> **Unauthenticated public exposure is unsupported.** `Host`, `Origin`, and `Sec-Fetch-Site` checks prevent DNS rebinding and CSRF, **not** unauthenticated access. Always put `--allowed-host` behind external authentication (such as Cloudflare Access or reverse-proxy basic/OIDC auth) before exposing web mode beyond loopback.

## Release Builds & Checksums

```powershell
.\gui\scripts\build-release.ps1
```

Builds `--release --locked` binaries and generates `gui/target/release/SHA256SUMS.txt` for GitHub Releases.

## Testing & Linting

```bash
cd gui
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```
