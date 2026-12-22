# Deploying Rustagram on Cloudflare Containers

A pure Cloudflare Worker cannot run Rustagram: Workers don't run native
binaries, long-lived headless Chromium, or the Rust `reqwest`/`tokio` stack.
Cloudflare **Containers** (Durable Object–managed containers on the Workers Paid
plan) *can* run the included Docker image, including headless Chromium.

The repository includes everything needed:

- `Dockerfile` — Linux image with the Rustagram binary and Chromium.
- `wrangler.jsonc` — Worker + `RustagramContainer` Durable Object, `standard-1`
  instance (4 GiB RAM), one singleton container, 10-minute inactivity timeout.
- `cloudflare/worker.js` — forwards all requests to the container, preserves
  the public host/proto for generated links, and passes Worker secrets/vars
  into the container's environment.

## Prerequisites

- A Cloudflare account with **Workers Paid** and Containers available.
- [Wrangler](https://developers.cloudflare.com/workers/wrangler/) installed
  locally (`npm install` in this repository) and `npx wrangler login` done.
- A Docker-compatible engine running locally (`docker info` must succeed),
  because `wrangler deploy` builds and pushes the container image.

## Deploy

From the repository root:

```bash
npm install
npx wrangler login

# Pick at least one auth method. Password is recommended for phone/UI use:
npx wrangler secret put RUSTAGRAM_PASSWORD
# And/or an app key for iOS Shortcuts/other clients:
npx wrangler secret put API_KEYS

npx wrangler deploy
```

You can also set optional secrets: `PROXIES`. `COOKIE_FILE` is not supported as
a local file in this deployment; use the self-hosted Docker/systemd binary if
you need a cookie jar file.

After the first deploy Cloudflare may spend a few minutes pulling/provisioning
the image; requests can fail with a 502 until the container becomes ready.

Open `https://<your-worker>.workers.dev/ui`:

- If `RUSTAGRAM_PASSWORD` is set, you get the login page first.
- API clients (including iOS Shortcuts) can use either a configured API key or
  the password itself as `?key=...` / `x-api-key`.

## Cost / limitations

- Containers are billed while running (CPU/memory/disk), though the container
  sleeps after 10 minutes of inactivity. `standard-1` is used because Chromium
  needs memory; change `instance` in `cloudflare/worker.js` if you accept less
  headless capacity.
- The container's filesystem is ephemeral; the SQLite cache lives in memory
  and resets when the container stops.
- Instagram may challenge datacenter IPs more often. If `blocked` errors are
  frequent, set the `PROXIES` secret (residential proxies work best).

## Cheaper alternative: Cloudflare Tunnel

If you already have a Linux VPS/server, keep running the single binary (or
Docker image) there and expose it securely through Cloudflare Tunnel, with
`RUSTAGRAM_PASSWORD` enabled:

```bash
cloudflared tunnel --url http://127.0.0.1:3000
```
