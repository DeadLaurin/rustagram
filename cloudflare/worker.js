// Cloudflare Container entrypoint for Rustagram.
//
// The Worker routes every request to a single singleton container running the
// same Docker image as the self-hosted deployment. The app's own password /
// API-key protection still applies inside the container.

import { DurableObject } from "cloudflare:workers";

const PORT = 3000;
const INACTIVITY_TIMEOUT_MS = 10 * 60 * 1000; // 10 minutes
const READY_ATTEMPTS = 150; // 30 seconds at 200 ms intervals
const CONTAINER_ENV_KEYS = [
  "HOST",
  "PORT",
  "API_KEYS",
  "IDLAPI_API_KEYS",
  "RUSTAGRAM_API_KEYS",
  "RUSTAGRAM_PASSWORD",
  "APP_PASSWORD",
  "IDLAPI_PASSWORD",
  "RUSTAGRAM_ALLOW_ANONYMOUS",
  "CACHE_TTL_SECONDS",
  "RUSTAGRAM_CACHE_MAX_ENTRIES",
  "RATE_LIMIT_PER_MIN",
  "RUSTAGRAM_MAX_CONCURRENCY",
  "RUSTAGRAM_REQUEST_TIMEOUT",
  "RUSTAGRAM_MAX_RETRIES",
  "PROXIES",
  "RUSTAGRAM_USER_AGENTS",
  "RUSTAGRAM_TITLE_MAX_CHARS",
  "RUSTAGRAM_LOG_LEVEL",
  "RUSTAGRAM_ENABLE_UI",
  "RUSTAGRAM_UI_EMBED_KEY",
  "RUSTAGRAM_HEADLESS",
  "CHROME_PATH",
  "RUSTAGRAM_HEADLESS_TIMEOUT",
  "RUSTAGRAM_HEADLESS_MAX_CONCURRENCY",
  "RUSTAGRAM_HEADLESS_NO_SANDBOX",
  "HEADLESS_NO_SANDBOX",
  "RUSTAGRAM_HEADLESS_ARGS",
  "RUSTAGRAM_SESSION_TTL_SECONDS",
];

export class RustagramContainer extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.bindings = env;
    this.starting = undefined;
    this.monitoring = undefined;
    const container = ctx.container;
    if (container?.running) {
      void ctx.blockConcurrencyWhile(() =>
        container.setInactivityTimeout(INACTIVITY_TIMEOUT_MS),
      );
      this.observeExit();
    }
  }

  containerEnv() {
    const env = {
      HOST: "0.0.0.0",
      PORT: String(PORT),
    };
    for (const key of CONTAINER_ENV_KEYS) {
      const value = this.bindings?.[key];
      if (typeof value === "string" && value.length > 0) {
        env[key] = value;
      }
    }
    // Cloudflare does not read .env files; fail clearly inside the container
    // unless a password or API key was configured as a Worker secret/var.
    return env;
  }

  async fetch(request) {
    this.starting ??= this.startAndWaitForPort().finally(() => {
      this.starting = undefined;
    });
    await this.starting;

    const incoming = new URL(request.url);
    const url = new URL(request.url);
    url.protocol = "http:";
    url.host = "container";
    const forwarded = new Request(url, request);
    forwarded.headers.delete("host");
    forwarded.headers.set("x-forwarded-host", incoming.host);
    if (!forwarded.headers.has("x-forwarded-proto")) {
      forwarded.headers.set("x-forwarded-proto", incoming.protocol.slice(0, -1));
    }
    return this.ctx.container.getTcpPort(PORT).fetch(forwarded);
  }

  async startAndWaitForPort() {
    const container = this.ctx.container;
    if (!container) {
      throw new Error("Cloudflare Containers are not enabled for this Worker.");
    }
    if (!container.running) {
      container.start({
        image: container.images.base,
        instance: "standard-1", // 4 GiB RAM — needed for headless Chromium
        enableInternet: true, // outbound access to Instagram/CDNs
        env: this.containerEnv(),
      });
    }
    this.observeExit();
    await container.setInactivityTimeout(INACTIVITY_TIMEOUT_MS);

    const port = container.getTcpPort(PORT);
    for (let attempt = 0; attempt < READY_ATTEMPTS; attempt++) {
      try {
        const response = await port.fetch("http://container/health", {
          signal: AbortSignal.timeout(1000),
        });
        await response.body?.cancel();
        if (response.ok) return;
      } catch {
        // The HTTP server may not be listening yet; retry the readiness probe.
      }
      await scheduler.wait(200);
    }
    throw new Error("Rustagram container did not become ready on port 3000");
  }

  observeExit() {
    if (this.monitoring) return;
    this.monitoring = this.ctx.container
      .monitor()
      .then(() => console.log("Rustagram container exited"))
      .catch((error) => console.error("Rustagram container failed:", error))
      .finally(() => {
        this.monitoring = undefined;
      });
    this.ctx.waitUntil(this.monitoring);
  }
}

export default {
  async fetch(request, env) {
    try {
      return await env.RUSTAGRAM.getByName("singleton").fetch(request);
    } catch (error) {
      console.error("Rustagram container request failed:", error);
      return Response.json(
        {
          status: "error",
          error: "upstream",
          message:
            "Rustagram container is unavailable. Check Cloudflare logs, secrets, and container provisioning.",
        },
        { status: 502 },
      );
    }
  },
};
