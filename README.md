<img src="assets/icon.svg" width="64" height="64" alt="">

# Rustagram

Self-hosted Instagram download API written in Rust. Give it a reel or post
link, get back a direct, playable **MP4** — or the actual file download — with
the same API shape as [iDLapi](https://github.com/DeadLaurin/idlapi), plus a
**headless Chromium fallback** so links that the browserless extractor cannot
serve still get fetched.

Built for a Linux headless server, an iPhone Shortcut, and other apps:

- **Browserless first** — reads Instagram's public embed page with a verified
  User-Agent rotation (no desktop Chrome UAs), then logged-out GraphQL/media
  API fallbacks.
- **Headless Chrome fallback** — if the browserless path is walled, gated, or
  returns no playable video, Rustagram launches headless Chromium via the
  DevTools Protocol, loads the real permalink, and captures the media URL from
  the page's network traffic, DOM and embedded JSON.
- **Stable file endpoints** — `/api/stream` (Range-aware, for `<video>`) and
  `/api/file` (attachment download, iOS Shortcut friendly) proxy the signed
  CDN URL so links never go stale.
- **Safe by default** — API-key auth, optional password login for the web UI,
  per-key rate limiting, typed errors, in-memory TTL/LRU cache, SSRF-locked CDN
  proxy, proxy rotation and optional Netscape `cookies.txt`.
- **Minimal mobile web UI** at `/ui` — paste a link, watch it play, download it.
- **One binary + Docker image** with Chromium included for the fallback.

```
POST /api/download  { "url": "https://www.instagram.com/reel/DRU4smMj0cu/" }
        ↓
{ "status": "ok",
  "url": "https://scontent.cdninstagram.com/o1/v/t2/f2/m86/....mp4",
  "author": "yuumi_cat9", "duration": 27.469, "width": 640, "height": 1136,
  "extractor": "embed", ... }
```

---

## How extraction works

1. **Public embed page** — `https://www.instagram.com/p/<shortcode>/embed/`
   returns server-rendered HTML whose `contextJSON` blob contains the
   `shortcode_media` object, including a signed `video_url`.
   The User-Agent decides the payload: desktop Chrome gets a login wall without
   `contextJSON`; mobile Safari, the Instagram Android app, crawlers and plain
   clients receive the media payload. The built-in rotation deliberately
   excludes desktop Chrome profiles. `contextJSON: null` is treated as a
   definitive "post missing", and a declared video without a `video_url` is
   reported as gated rather than returned as its cover image.
2. **GraphQL fallbacks** — logged-out Polaris GraphQL, legacy shortcode
   GraphQL and the private media API are attempted when the embed withholds a
   playable URL.
3. **Headless Chromium fallback** — when the browserless strategies fail (or
   only produce a gated/empty video), a headless Chromium instance is launched
   over CDP and cookies from `COOKIE_FILE` are injected. It first opens the
   post's embed page and reads the progressive (audio + video) MP4 out of the
   real browser-rendered `contextJSON`; if that is still gated, it opens the
   real permalink and collects video URLs from network requests, `<video>`
   elements, performance resources and page JSON (stripping browser byte-range
   query params so the full file is fetched). This is what lets
   JavaScript-rendered links and many gated posts still resolve.
   If no Chromium is installed (or `RUSTAGRAM_HEADLESS=0`), the fallback is
   skipped and the typed browserless error is returned.

`extractor` in the response tells you which path won:
`embed`, `polaris_graphql`, `legacy_graphql`, `media_api`, or `headless`.

---

## Requirements

- **Docker** (recommended for a headless Linux server — the image includes
  Chromium), **or**
- **Rust 1.80+** for a native build, plus **Chromium/Chrome** if you want the
  headless fallback (`apt-get install chromium` on Debian/Ubuntu).

No Instagram account is required. An optional `COOKIE_FILE` from a logged-in
throwaway browser session raises coverage for gated posts.

---

## Quick start

### Docker (recommended on Linux)

```bash
cp .env.example .env
KEY=$(openssl rand -hex 32)                 # or: rustagram keygen --plain
sed -i "s|^API_KEYS=.*|API_KEYS=$KEY|" .env # or edit .env by hand
# Optional but recommended for the browser UI / phone: set a login password too
echo 'RUSTAGRAM_PASSWORD=choose-a-long-password' >> .env

docker compose up -d --build
# -> http://127.0.0.1:3000/ui  (login page if RUSTAGRAM_PASSWORD is set)
```

`API_KEYS` is intentionally empty in `.env.example`: copying it and starting
without setting a key fails loudly instead of booting on a placeholder.

The published port is `0.0.0.0:3000`, so the API is reachable from your phone
on the LAN. Treat that port as public: `/api/*` requires the key, but `/health`
and `/ui` are open. For internet use, put Rustagram behind an HTTPS reverse
proxy (Caddy, Nginx, Cloudflare Tunnel, Tailscale) and keep `API_KEYS` strong.

### Native install

```bash
./install.sh --prefix /opt/rustagram
/opt/rustagram/rustagram serve --env-file /opt/rustagram/.env
```

`install.sh` builds the release binary, copies it to the prefix, generates a
`.env` with a fresh API key, and warns if Chromium is missing.

### systemd

`deploy/rustagram.service` is a hardened unit for `/opt/rustagram` (read-only
filesystem, private tmp, no capabilities, optional no-sandbox for Chromium).
Adjust paths/User then:

```bash
sudo cp deploy/rustagram.service /etc/systemd/system/
sudo systemctl enable --now rustagram
```

### Manual

```bash
cargo build --release --locked
cp .env.example .env
./target/release/rustagram keygen --plain   # put the key in API_KEYS
./target/release/rustagram serve --env-file .env
```

---

## API

Every `/api/*` route needs a credential, sent as `x-api-key`,
`Authorization: Bearer <key>`, or `?key=<key>` (the query form exists for
`<video>` tags and iOS Shortcuts, which cannot set headers). The credential can
be an API key, or — when password protection is enabled — the password itself,
or a browser login session cookie.

```bash
curl -X POST http://127.0.0.1:3000/api/download \
  -H 'content-type: application/json' \
  -H 'x-api-key: YOUR_KEY' \
  -d '{"url":"https://www.instagram.com/reel/DRU4smMj0cu/"}'
```

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/download` | Resolve → JSON with the direct MP4 URL |
| `GET` | `/api/download?url=` | Same, GET-shaped |
| `GET` | `/api/info?url=` | Alias of `/api/download` |
| `GET` | `/api/redirect?url=` | `302` straight to the CDN MP4 |
| `GET` | `/api/stream?url=` | Proxied MP4, `Range`-aware — for `<video>` tags |
| `GET` | `/api/file?url=` | Proxied MP4 as an attachment with a clean filename |
| `GET` | `/api/shortcut?url=` | Alias of `/api/file` for iOS Shortcuts |
| `GET` | `/health` | Health/metrics, **no auth** |
| `GET` | `/ui` | Bundled web console |

`url` accepts a full reel/post URL, a share link with `?igsh=...`, a
username-prefixed permalink, an `l.instagram.com/?u=...` wrapper, or a bare
shortcode (`DRU4smMj0cu`). Add `include_images=true` (or `include_images: true`
in JSON) to allow photo posts/carousels.

### Response

```json
{
  "status": "ok",
  "shortcode": "DRU4smMj0cu",
  "media_id": "3770888143290451758",
  "kind": "reel",
  "author": "yuumi_cat9",
  "title": "first 200 chars of the caption",
  "caption": "the full caption",
  "duration": 27.469,
  "thumbnail": "https://scontent.cdninstagram.com/....jpg",
  "view_count": 337915,
  "format": "mp4",
  "width": 640,
  "height": 1136,
  "has_audio": true,
  "url": "https://scontent.cdninstagram.com/o1/v/t2/f2/m86/....mp4",
  "expires_at": 1786500000,
  "expires_in": 17800,
  "extractor": "embed",
  "cached": false,
  "items": [
    { "kind": "video", "format": "mp4", "url": "...", "width": 640, "height": 1136, "has_audio": true }
  ],
  "stream_url": "http://127.0.0.1:3000/api/stream?url=DRU4smMj0cu",
  "download_url": "http://127.0.0.1:3000/api/file?url=DRU4smMj0cu",
  "redirect_url": "http://127.0.0.1:3000/api/redirect?url=DRU4smMj0cu"
}
```

The three `*_url` helpers point back at this server keyed by **shortcode**, so
they re-resolve on use and never go stale. They do not contain your API key;
append `&key=...` when a `<video>` tag or Shortcut needs it.

Response headers include `x-rustagram-extractor` and `x-rustagram-cache`
(`hit` / `miss`).

### Errors

| HTTP | `error` | Meaning |
|---|---|---|
| 400 | `invalid_url` | Not an Instagram post/reel link |
| 400 | `no_video` | Real post, but no video (photo post). Pass `include_images=true` |
| 401 | `unauthorized` | Missing or wrong API key |
| 403 | `private` | Instagram declares a video but withholds it from logged-out clients |
| 404 | `not_found` | Post removed or never existed |
| 410 | `media_expired` | CDN link lapsed — re-resolve the post |
| 429 | `rate_limited` | Per-key limit (see `Retry-After`) |
| 502 | `upstream` | Unexpected upstream/CDN failure |
| 503 | `blocked` | This IP/server is being served the login wall |

Every error body is
`{"status": "error", "error": "<code>", "message": "<human>"}` (rate limits
may add a `detail` object).

---

## Password protection

Set `RUSTAGRAM_PASSWORD` to require a login for the web UI and stop random
visitors from using the service:

- `GET /ui` and `/` redirect unauthenticated browsers to `/login`.
- `POST /login` checks the password in constant time (with a per-IP attempt
  rate limit), sets an `HttpOnly; SameSite=Lax` session cookie (30-day sliding
  expiry, `Secure` when HTTPS is detected via `X-Forwarded-Proto` or
  `CF-Visitor`), and redirects to `/ui`.
- `GET /logout` revokes the session and clears the cookie.
- `/api/*` accepts a valid session cookie, an API key (header or `?key=`), or
  the password itself as `?key=` / `x-api-key` — so an iOS Shortcut can simply
  use `?key=YOUR_PASSWORD` without extra headers.
- `/health` stays open so Docker/Cloudflare readiness checks keep working; it
  contains no secrets or media.
- With `RUSTAGRAM_PASSWORD` set, `API_KEYS` may be left empty; otherwise both
  can be configured together.

Sessions are stored in memory, so restarting the process logs everyone out.
`RUSTAGRAM_SESSION_TTL_SECONDS` controls the sliding lifetime (default 30 days).

---

## iOS Shortcut

The Share Sheet-friendly endpoint is `/api/file` (or its alias `/api/shortcut`).
It resolves the shared link and returns the actual MP4 as an attachment.

1. Open **Shortcuts** → **+** → **New Shortcut**.
2. Tap the shortcut name / **Details**: enable **Show in Share Sheet**, and
   accept **URLs** (and optionally Text).
3. Add the **URL Encode** action. Its input is **Shortcut Input**; set it to
   **Encode** so the `?`/`&` inside the Instagram link are escaped.
4. Add a **Text** action containing:

   ```text
   https://YOUR-SERVER/api/file?key=YOUR_KEY&url=
   ```

   Put the cursor at the end and insert the **URL Encoded** variable from step 3
   so the result is a single URL. (Use `/api/shortcut` instead of `/api/file`
   if you prefer.)
5. Add **Get Contents of URL** with that Text/URL as the URL, method **GET**.
   Use an API key from `API_KEYS`, or the `RUSTAGRAM_PASSWORD` value, as the
   `key=`. You can send `x-api-key` as a header instead of `key=` if you prefer.
6. Add **Save to Photo Album** (input: **Contents of URL**) for reels, or
   **Quick Look** to preview first. For photo posts use
   `/api/file?include_images=1&...` and save to the photo library.
7. Name it (e.g. “Save Instagram”), tap **Done**.

Then in Instagram: **Share → Save Instagram**. The first request for a link
that needs the headless fallback can take several seconds (up to
`RUSTAGRAM_HEADLESS_TIMEOUT`, default 25s). If you reach Rustagram over the
internet, use an HTTPS hostname (reverse proxy or Tailscale); iOS is much
happier with TLS endpoints.

For other apps, `POST /api/download` returns JSON with the direct MP4 `url` and
the server `download_url`/`stream_url` helper links.

---

## Web UI

`http://127.0.0.1:3000/ui` is a single-file, mobile-first console served from
the same origin as the API. Paste a URL, resolve it, play the result through
either the direct CDN or the Range-aware `/api/stream` proxy, and download it.
On loopback requests the first API key is embedded so localhost works with zero
setup; LAN and reverse-proxied requests must paste a key. Set
`RUSTAGRAM_ENABLE_UI=0` to remove the page.

---

## Configuration

All values come from environment variables or an optional `.env` file; real
environment variables win. `IDLAPI_*` aliases are accepted for most settings so
existing iDLapi deployments can migrate easily.

| Variable | Default | Description |
|---|---|---|
| `API_KEYS` | *(empty)* | Comma-separated accepted API keys. Required unless `RUSTAGRAM_PASSWORD` or anonymous mode is set |
| `RUSTAGRAM_PASSWORD` | *(empty)* | Enable password login for UI/root; also accepted as an API credential (`?key=` / `x-api-key`) |
| `RUSTAGRAM_SESSION_TTL_SECONDS` | `2592000` | Sliding lifetime of browser login sessions (minimum 60) |
| `RUSTAGRAM_ALLOW_ANONYMOUS` | `0` | Run without auth. Refuses to start without a key or password otherwise |
| `HOST` / `PORT` | `127.0.0.1` / `3000` | Bind address. Docker sets `0.0.0.0` |
| `CACHE_TTL_SECONDS` | `1800` | How long resolved URLs are cached (never past the CDN expiry) |
| `RUSTAGRAM_CACHE_MAX_ENTRIES` | `2048` | LRU bound on the in-memory cache |
| `RATE_LIMIT_PER_MIN` | `30` | Per-key requests/minute. `0` disables |
| `RUSTAGRAM_MAX_CONCURRENCY` | `8` | Simultaneous upstream lookups |
| `RUSTAGRAM_REQUEST_TIMEOUT` | `15` | Per-request timeout (seconds, float allowed) |
| `RUSTAGRAM_MAX_RETRIES` | `2` | Retries per request, with exponential backoff + jitter |
| `PROXIES` | *(empty)* | Comma-separated proxy URLs, rotated round-robin |
| `COOKIE_FILE` | *(empty)* | Netscape `cookies.txt` from a logged-in browser |
| `RUSTAGRAM_USER_AGENTS` | *(built-in)* | Override the UA rotation |
| `RUSTAGRAM_TITLE_MAX_CHARS` | `200` | Length of the `title` field |
| `RUSTAGRAM_LOG_LEVEL` | `info` | `debug` shows which strategy failed and why |
| `RUSTAGRAM_ENABLE_UI` | `1` | Serve the console at `/ui`. Set `0` to remove it |
| `RUSTAGRAM_UI_EMBED_KEY` | `1` | Embed the first key in `/ui` for loopback requests |
| `RUSTAGRAM_HEADLESS` | `1` | Enable the headless Chromium fallback |
| `CHROME_PATH` | *(auto on Linux; opt-in on macOS)* | Chromium/Chrome binary path |
| `RUSTAGRAM_HEADLESS_TIMEOUT` | `25` | Max seconds to wait for the headless page |
| `RUSTAGRAM_HEADLESS_MAX_CONCURRENCY` | `2` | Simultaneous headless browser jobs |
| `RUSTAGRAM_HEADLESS_NO_SANDBOX` | `0` | Pass `--no-sandbox` to Chromium (set `1` in containers) |
| `RUSTAGRAM_HEADLESS_ARGS` | *(empty)* | Extra comma-separated Chromium flags |

Headless browser detection is automatic on Linux (and in the Docker image). On
macOS Rustagram never auto-launches a browser: set `CHROME_PATH` explicitly if
you want the fallback there.

`COOKIE_FILE` note: treating that file like a password is essential — anyone
holding it can act as the account it belongs to. Use a throwaway account and
`chmod 600`.

---

## Reliability and security notes

- **Caching** turns repeat lookups into milliseconds and keeps Instagram
  requests down. Entries expire at `min(CACHE_TTL_SECONDS, signed URL expiry - 30s)`.
- **Retries with backoff + jitter** on timeouts, 5xx and 429 (honouring
  `Retry-After`); never on 404.
- **Typed failures**: `blocked`, `private`, `not_found`, `no_video` and
  `media_expired` are distinct states.
- **The streaming proxy is not an open proxy.** It only fetches HTTPS URLs on
  `*.cdninstagram.com` / `*.fbcdn.net`, rejects userinfo/backslashes/non-default
  ports, and re-validates every redirect hop (at most one). Tests cover the
  metadata-IP and redirect-style SSRF cases.
- **Auth before rate limiting** so guessing keys cannot burn a legitimate
  caller's quota. Keys are compared in constant time and never echoed back.
- **Filenames** are rebuilt from an allowlist of ASCII characters.
- **Logging** never logs full request query strings or signed CDN URLs by
  default.
- **Not every post is reachable.** Instagram withholds some age/region-locked
  or private content from logged-out clients; the headless fallback and
  `COOKIE_FILE` improve coverage but cannot defeat a real private account.
  Datacenter IPs are challenged more often — `PROXIES` is the knob there.
- **Headless Chromium uses memory** (~150–300 MB per concurrent page). Keep
  `RUSTAGRAM_HEADLESS_MAX_CONCURRENCY` low on small VPS instances.

---

## Development

```bash
cargo test              # offline unit + API tests (no network, no browser)
cargo run -- resolve "https://www.instagram.com/reel/DRU4smMj0cu/"
RUSTAGRAM_HEADLESS=0 cargo run -- resolve "https://www.instagram.com/reel/DRU4smMj0cu/"
cargo run -- resolve "https://www.instagram.com/reel/DRU4smMj0cu/" --headless  # force fallback
```

`tests/fixtures/` contains real Instagram embed page slices used by the parser
tests, so a change in Instagram's payload shape breaks tests immediately.
Live testing is easiest against a running server:

```bash
API_KEYS=devkey RUSTAGRAM_HEADLESS=0 cargo run -- serve
curl -s -H 'x-api-key: devkey' \
  'http://127.0.0.1:3000/api/download?url=https://www.instagram.com/reel/DRU4smMj0cu/' | jq
```

### Native build notes

- Linux Debian/Ubuntu: `sudo apt-get install -y chromium fonts-liberation`
- The binary embeds the UI and static assets; no runtime files are needed
  besides the binary, `.env`, and optionally `cookies.txt`.

---

## Single binary & releases

Rustagram compiles to **one self-contained binary** with the web UI embedded
and TLS provided by rustls (no OpenSSL/system libraries). The GitHub Releases
workflow builds static Linux binaries:

- `rustagram-linux-x86_64` — static musl build, runs on any x86_64 Linux server
- `rustagram-linux-aarch64` — static musl build for ARM64 servers

Download from the repository's **Releases** page (or push a `v*` tag /
run the `Release` workflow), then:

```bash
chmod +x rustagram-linux-x86_64
API_KEYS=$(./rustagram-linux-x86_64 keygen --plain) \
RUSTAGRAM_PASSWORD='choose-a-long-password' \
HOST=0.0.0.0 PORT=3000 ./rustagram-linux-x86_64 serve --env-file .env
```

The binary alone is enough for the browserless extractor and the web UI. For
the **headless browser fallback** on a server, install Chromium
(`apt-get install chromium fonts-liberation`) or use the Docker image, which
bundles Chromium. On macOS the fallback is opt-in via `CHROME_PATH`.

---

## Cloudflare deployment

A plain Cloudflare Worker cannot run this service (native binary + headless
Chromium), but **Cloudflare Containers** can run the included Docker image.
The repository ships with `wrangler.jsonc` and `cloudflare/worker.js`; see
[`cloudflare/README.md`](cloudflare/README.md) for the full steps. In short
(requires Workers Paid plan and Docker running locally):

```bash
npm install
npx wrangler login
npx wrangler secret put RUSTAGRAM_PASSWORD
npx wrangler secret put API_KEYS        # optional
npx wrangler deploy
```

Your app's password protection is enforced inside the container. If you do not
need Cloudflare-hosted compute, a cheaper option is running the single binary
on a VPS and exposing it with Cloudflare Tunnel (`cloudflared tunnel --url
http://127.0.0.1:3000`).

---

## Legal

Downloading Instagram content may violate Instagram's Terms of Service. Use
this only for content you have the right to download. The URLs returned are the
same signed CDN links Instagram's own web app uses — nothing is decrypted and no
DRM is bypassed.

MIT licensed.
