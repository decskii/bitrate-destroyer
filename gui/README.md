# HOLD-LINE 2006 — Rust GUI for `bitrate-destroyer`

A 2006 call-centre / PBX hold-terminal desktop & local-web GUI built in Rust.

## Workspace Layout

- `crates/bitrate-destroyer-core` — Pure Rust port of the FFmpeg DSP filtergraph, presets, and multi-hop telecom codec pipeline (no Python required at runtime).
- `ui/` — Shared HTML/CSS/JS PBX switchboard frontend (A/B audition player, Caller Queue, Engineer/Torture Rack, Web Audio DTMF SFX).
- `src-tauri/` — **Primary Tauri v2 desktop app** (native window, OS drag-and-drop, Save As, Reveal in Folder).
- `crates/bitrate-destroyer-web` — **Optional local web server mode** serving the exact same embedded UI in your browser on `http://127.0.0.1:4747`.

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

Optional flags for web mode: `--port 4747`, `--no-open`.

## Testing

```bash
cd gui
cargo test --workspace
```
