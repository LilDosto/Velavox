# Contributing to Velavox

Thanks for considering contributing to **Velavox**! Because Velavox handles end-to-end encryption, local key storage, and real-time media, contributions should prioritize correctness, minimalism, and security.

---

## Prerequisites

- **Rust:** `stable` toolchain (`edition = "2021"`)
- **Node.js:** `22+`
- **Platform SDKs:** [Tauri v2 Prerequisites](https://v2.tauri.app/start/prerequisites/) (Windows WebView2 & MSVC Build Tools)

---

## Local Development Setup

```bash
git clone https://github.com/LilDosto/Velavox.git
cd Velavox
npm install
cp .env.example .env
# Fill in public endpoints pointing to your test instance (see SELF_HOSTING.md)
npm run tauri:dev
```

Never commit `.env`, private signing keys, or server-only secrets (`service_role`, DB URLs, LiveKit API secrets).

---

## Verification Gates (Required Before Opening a PR)

Run all four gates locally and confirm zero failures:

```bash
# 1. Rust backend unit tests
cargo test --manifest-path "src-tauri/Cargo.toml" --lib -- --test-threads=1

# 2. Frontend unit tests (Vitest)
npm run test:unit

# 3. Svelte & TypeScript check (must report 0 errors and 0 warnings)
npm run check

# 4. Production frontend build
npm run build
```

---

## Pull Request Rules

1. **Preserve Compatibility & User Data:** Do not change `identifier` (`com.ldchat.desktop`), `schemes`, local SQLite database paths (`ldchat.db`), or E2EE key formats in a way that breaks existing installations or causes data loss.
2. **Respect the Security Boundary:** Never expose raw private keys, vault master keys, or server-only secrets to the JavaScript/Svelte layer.
3. **Include Targeted Tests:** Bug fixes and security changes should include focused unit tests covering the regression.
4. **Keep Commits Focused:** Use concise conventional commit messages (e.g., `fix: ...`, `feat: ...`, `security: ...`, `docs: ...`).
5. **No Personal Data:** Never include local user paths, real IPs, credentials, or personal emails in code, tests, docs, or commit messages.

---

## Reporting Security Issues

Please do **not** open public issues or PRs for undisclosed vulnerabilities. Use [Private Vulnerability Reporting](https://github.com/LilDosto/Velavox/security/advisories/new) (see [SECURITY.md](SECURITY.md)).
