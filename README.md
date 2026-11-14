# Raishin Core — Windows Local AI Desktop

**Tauri 2 · Rust · React · TypeScript · SQLite · local model integrations**

A Windows-first desktop application for local AI conversations and permission-controlled interactions with a developer's computer. This repository is a **sanitized, code-only portfolio snapshot** of an experimental personal computing interface, not a packaged consumer release.

## Implemented features

- Native desktop shell with a React/TypeScript interface built using Vite.
- Explicitly permissioned Windows system observation and project-folder registration.
- Reviewable launch grants for approved editor actions, with revocation and local audit records.
- Local conversation interface with selectable Ollama and llama.cpp servers. No model weights or bundled inference server.
- Persistent per-conversation local SQLite history; bounded model context, cancellation and per-conversation provider settings.
- Local-first storage, settings recovery, and explicit failure handling for unavailable services.
- Accessible keyboard operation, reduced-motion preferences, and separate UI component tests.

## Platform and tooling

This implementation targets **Windows**. Development requires Node.js 22 or newer, a working Rust toolchain for `x86_64-pc-windows-msvc` (project pinned to Rust 1.98.1), Visual Studio C++ Build Tools and Windows SDK, plus WebView2. Rust and JavaScript dependencies are locked where possible. Building the native desktop application on Linux/macOS is not a supported target for this snapshot.

## Getting started

```cmd
npm ci
npm run typecheck
npm test
npm run build
npm run tauri -- dev
```

Run the commands from the repository root with the Rust and MSVC toolchains available in your Windows environment. The Vite build alone validates the web interface; the Tauri command starts the actual native shell.

### Rust verification

```cmd
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo test --manifest-path src-tauri/Cargo.toml --locked
```

## Privacy and security

- Local user names, private identity-specific prompts, model weights, credentials, machine-specific paths, runtime databases, and build artifacts were removed from this portfolio copy.
- `src-tauri/src/profiles.json` contains generic sample assistant profiles, not the original personalized prompts.
- Registering a project folder does not automatically grant permission to run its code. Launch permissions require explicit review and can be revoked.
- The desktop application does not start or install a model service. Ollama/llama.cpp connections require an operator-started local server.
- Do not expose local model APIs to untrusted networks or store sensitive real data in demonstration workspaces.

## Verification status

TypeScript checks, **21 frontend tests**, and the web production build passed on the sanitized source snapshot. Native Rust test and CI results should be checked independently in the repository workflow. This is an experimental engineering project, not an independently security-audited operating-system replacement or autonomous system administrator.

## Repository layout

| Path | Description |
| --- | --- |
| `src/` | React interface, conversation UI, styles and component tests |
| `src-tauri/src/` | Native Rust commands, state handling, permission boundaries, local inference and storage |
| `src-tauri/permissions/` | Tauri command permissions |
| `src-tauri/capabilities/` | Native capability configuration |
| `scripts/check-theme.mjs` | CSS theme consistency checks |

**Portfolio focus:** Systems programming · Rust · desktop engineering · UI/UX · local LLM applications · security boundaries · test-driven development
