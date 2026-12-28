# Self-Hosting Velavox

Velavox is designed to run on infrastructure you fully control. The server never sees plaintext message bodies, file contents, original filenames, or user private keys—it routes opaque encrypted envelopes, enforces row-level security (RLS), and relays real-time WebRTC streams.

---

## Requirements

- **Server:** Linux VPS (`2 vCPU / 4 GB RAM` minimum recommended)
- **Runtime:** Docker & Docker Compose v2
- **Networking:** Public domain with TLS termination (Caddy or Nginx reverse proxy)
- **Firewall Ports:**
  - `80/tcp`, `443/tcp` — HTTPS reverse proxy (Supabase API & Edge Functions + LiveKit signaling)
  - `7881/tcp`, `7882/udp` (or configured RTC UDP range) — LiveKit media transport
- **Build Machine (desktop client):** Node.js `22+`, Rust `stable`, and [Tauri v2 prerequisites](https://v2.tauri.app/start/prerequisites/)

---

## Component Architecture

| Component | Role |
| :--- | :--- |
| **Self-Hosted Supabase** | Postgres database (RLS), Auth, Realtime subscriptions, Storage (`avatars`, `banners`, `files`), and Deno Edge Functions |
| **LiveKit SFU** | Low-latency WebRTC voice, camera, and screen share relay with client-side E2EE key provider |
| **Edge Functions** (`supabase/functions/`) | `livekit-token` (server-derived room JWTs), `deliver-message` (validated message delivery), `bot-api` (optional slash commands & SSE gateway) |
| **Optional Bot Worker** | Custom SSE/webhook bot connected via `bot-api` (not required for core chat/voice) |

---

## Environment Variables

Copy `.env.example` to `.env` before building the desktop client. **Never commit `.env`.**

`src-tauri/build.rs` strictly separates public client-embeddable configuration from server-only secrets:

### Public Client Variables (embedded obfuscated at build time)

| Variable | Description |
| :--- | :--- |
| `VEILANON_SUPABASE_URL` | Base HTTPS URL of your Supabase instance (e.g. `https://api.example.com`) |
| `VEILANON_SUPABASE_ANON_KEY` | Supabase public `anon` JWT key |
| `VEILANON_LIVEKIT_URL` | LiveKit WebSocket URL (e.g. `wss://rtc.example.com`) |
| `VEILANON_R2_ACCOUNT_ID` | *(Optional)* Cloudflare R2 account ID |
| `VEILANON_R2_BUCKET` | *(Optional)* Cloudflare R2 bucket name |
| `VEILANON_TENOR_API_KEY` | *(Optional)* Tenor API key for GIF picker |
| `VEILANON_GIPHY_API_KEY` | *(Optional)* GIPHY API key for GIF picker |

### Server-Only Secrets (skipped by `build.rs` — NEVER embedded in desktop builds)

| Variable | Where to Set | Description |
| :--- | :--- | :--- |
| `SUPABASE_URL` | Edge Functions | Internal/public Supabase API URL |
| `SUPABASE_ANON_KEY` | Edge Functions | Supabase `anon` key |
| `SUPABASE_SERVICE_ROLE_KEY` | Supabase & Edge Functions | Privileged database/auth key (`VEILANON_SUPABASE_SERVICE_ROLE_KEY` in `.env.example`) |
| `LIVEKIT_URL` | Edge Functions | LiveKit server URL returned alongside tokens |
| `LIVEKIT_API_KEY` | LiveKit & Edge Functions | LiveKit API key (`VEILANON_LIVEKIT_API_KEY` in `.env.example`) |
| `LIVEKIT_API_SECRET` | LiveKit & Edge Functions | LiveKit HS256 signing secret (`VEILANON_LIVEKIT_API_SECRET` in `.env.example`) |
| `VEILANON_SUPABASE_DB_URL` | Admin tooling / migrations only | Direct Postgres connection URI |

---

## Step-by-Step Setup

### 1. Start Self-Hosted Supabase & LiveKit

Deploy standard self-hosted [Supabase Docker](https://supabase.com/docs/guides/self-hosting/docker) and [LiveKit Server](https://docs.livekit.io/home/self-hosting/deployment/) behind your TLS reverse proxy (`api.example.com` → Supabase Kong/Envoy, `rtc.example.com` → LiveKit `:7880`).

Generate fresh cryptographically random values for `LIVEKIT_API_KEY`, `LIVEKIT_API_SECRET`, Supabase JWT secret, `anon` key, and `service_role` key.

### 2. Apply SQL Migrations

Apply all migrations from `supabase/migrations/` in chronological order against your Postgres database, then reload PostgREST's schema cache:

```bash
for file in $(ls supabase/migrations/*.sql | sort); do
  echo "Applying $file"
  psql "$VEILANON_SUPABASE_DB_URL" -v ON_ERROR_STOP=1 --single-transaction -f "$file"
done

psql "$VEILANON_SUPABASE_DB_URL" -v ON_ERROR_STOP=1 -c "NOTIFY pgrst, 'reload schema';"
```

> **Note:** Verify `storage.objects` ownership before applying `20261225000000_appsec_storage_and_users_hardening.sql` on an existing database:
> `SELECT bucket_id, COUNT(*) AS total, COUNT(owner) AS with_owner FROM storage.objects GROUP BY bucket_id;`

### 3. Deploy Edge Functions

Copy the 3 Edge Functions into your Supabase Edge Runtime functions volume and restart the runtime container:

- `supabase/functions/livekit-token/index.ts` — Mints short-lived (2h) LiveKit JWTs with server-derived room names (`channel-<uuid>` / `space:<uuid>`) after verifying membership.
- `supabase/functions/deliver-message/index.ts` — Authenticates caller JWT, validates channel membership, and delivers encrypted message envelopes.
- `supabase/functions/bot-api/index.ts` — *(Optional)* Bot creation, slash commands, interactions, and SSE event stream.

Ensure the Edge Runtime container has `SUPABASE_URL`, `SUPABASE_ANON_KEY`, `SUPABASE_SERVICE_ROLE_KEY`, `LIVEKIT_URL`, `LIVEKIT_API_KEY`, and `LIVEKIT_API_SECRET` configured in its environment.

Verify `livekit-token` responds with `401` on an unauthenticated request:

```bash
curl -sS -o /dev/null -w "%{http_code}\n" -X POST \
  "https://api.example.com/functions/v1/livekit-token" \
  -H "Content-Type: application/json" \
  -d '{}'
# Expected: 401
```

### 4. Build the Desktop Client

On your build machine, fill in only the public client variables (and optional GIF keys) in `.env`, then compile:

```bash
git clone https://github.com/LilDosto/Velavox.git
cd Velavox
cp .env.example .env
# Edit .env with your VEILANON_SUPABASE_URL, VEILANON_SUPABASE_ANON_KEY, VEILANON_LIVEKIT_URL

npm ci
npm run check
npm run tauri:build
```

The Windows NSIS installer is written to `src-tauri/target/release/bundle/nsis/` (or `$CARGO_TARGET_DIR/release/bundle/nsis/`).

---

## Security Checklist Before Opening Access

- Confirm `src-tauri/tauri.conf.json` updater `endpoints` and `pubkey` point to your own release host (or disable OTA if distributing manually).
- Verify all `supabase/migrations/*.sql` RLS hardening migrations are applied and `NOTIFY pgrst, 'reload schema';` succeeded.
- Never embed `service_role`, database URIs, or `LIVEKIT_API_SECRET` in the client `.env`.
- Keep Postgres (`5432`) bound to localhost / internal Docker network only.
