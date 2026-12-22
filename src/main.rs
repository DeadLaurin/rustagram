//! Rustagram command-line entry point: `serve`, `keygen`, `resolve`, `healthcheck`.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use rand::distributions::Alphanumeric;
use rand::Rng;
use serde_json::json;
use tracing_subscriber::EnvFilter;

use rustagram::api::{build_payload, create_router, AppState};
use rustagram::config::{load_settings, redacted, Settings};
use rustagram::errors::ApiError;
use rustagram::shortcodes::parse_target;
use rustagram::VERSION;

#[derive(Parser)]
#[command(
    name = "rustagram",
    version = VERSION,
    about = "Self-hosted Instagram download API with headless browser fallback"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the HTTP API server.
    Serve {
        /// Bind address (default from HOST, else 127.0.0.1).
        #[arg(long)]
        host: Option<String>,
        /// Port (default from PORT, else 3000).
        #[arg(long)]
        port: Option<u16>,
        /// Path to a .env file.
        #[arg(long, default_value = ".env")]
        env_file: String,
        /// debug, info, warning, error
        #[arg(long)]
        log_level: Option<String>,
    },
    /// Generate API key(s).
    Keygen {
        #[arg(short = 'n', long, default_value_t = 1)]
        count: usize,
        /// Print bare keys, one per line.
        #[arg(long)]
        plain: bool,
    },
    /// Resolve one URL and print JSON (local diagnostic; no API key needed).
    Resolve {
        /// Instagram reel/post URL or shortcode.
        url: String,
        #[arg(long, default_value = ".env")]
        env_file: String,
        #[arg(long)]
        log_level: Option<String>,
        /// Return a still image when the post has no video.
        #[arg(long)]
        include_images: bool,
        /// Force the headless Chromium path (diagnostic).
        #[arg(long)]
        headless: bool,
    },
    /// Check a running server's /health endpoint (exit 0 on 2xx).
    Healthcheck {
        #[arg(long, default_value = "http://127.0.0.1:3000/health")]
        url: String,
    },
}

fn configure_logging(level: &str) {
    let level = level.to_ascii_lowercase();
    // Keep our own log level, but never let noisy HTTP/TLS crates dump full
    // signed CDN URLs or handshake details at debug level.
    let directives = format!(
        "{level},reqwest=warn,hyper=warn,hyper_util=warn,rustls=warn,tokio_tungstenite=warn,tungstenite=warn"
    );
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(&directives))
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn apply_overrides(
    mut settings: Settings,
    host: Option<String>,
    port: Option<u16>,
    log_level: Option<String>,
) -> Result<Settings, String> {
    if let Some(host) = host {
        settings.host = host;
    }
    if let Some(port) = port {
        settings.port = port;
    }
    if let Some(level) = log_level {
        settings.log_level = level.to_ascii_lowercase();
    }
    settings.validate(true)?;
    Ok(settings)
}

async fn cmd_serve(
    host: Option<String>,
    port: Option<u16>,
    env_file: String,
    log_level: Option<String>,
) -> ExitCode {
    let settings = match load_settings(Some(Path::new(&env_file)), true) {
        Ok(settings) => match apply_overrides(settings, host, port, log_level) {
            Ok(settings) => settings,
            Err(err) => {
                eprintln!("configuration error: {err}");
                return ExitCode::from(2);
            }
        },
        Err(err) => {
            eprintln!("configuration error: {err}");
            return ExitCode::from(2);
        }
    };
    configure_logging(&settings.log_level);
    let state = match AppState::new(settings.clone()) {
        Ok(state) => Arc::new(state),
        Err(err) => {
            eprintln!("could not start Rustagram: {err}");
            return ExitCode::from(2);
        }
    };
    tracing::info!(
        "Rustagram {} starting with {}",
        VERSION,
        redacted(&settings)
    );

    let app = create_router(state);
    let addr = format!("{}:{}", settings.host, settings.port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("could not bind {addr}: {err}");
            return ExitCode::from(1);
        }
    };
    tracing::info!("listening on http://{addr}");

    let serve = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    if let Err(err) = serve.await {
        eprintln!("server error: {err}");
        return ExitCode::from(1);
    }
    tracing::info!("Rustagram stopped");
    ExitCode::SUCCESS
}

fn cmd_keygen(count: usize, plain: bool) -> ExitCode {
    let count = count.max(1);
    let mut rng = rand::thread_rng();
    let keys: Vec<String> = (0..count)
        .map(|_| {
            let token: String = (0..32)
                .map(|_| rng.sample(Alphanumeric) as char)
                .collect();
            token
        })
        .collect();
    if plain {
        for key in keys {
            println!("{key}");
        }
    } else {
        println!("Add to your environment (comma-separated):");
        println!();
        println!("API_KEYS={}", keys.join(","));
    }
    ExitCode::SUCCESS
}

async fn cmd_resolve(
    url: String,
    env_file: String,
    log_level: Option<String>,
    include_images: bool,
    force_headless: bool,
) -> ExitCode {
    let mut settings = match load_settings(Some(Path::new(&env_file)), false) {
        Ok(settings) => settings,
        Err(err) => {
            eprintln!("configuration error: {err}");
            return ExitCode::from(2);
        }
    };
    if let Some(level) = log_level {
        settings.log_level = level.to_ascii_lowercase();
    }
    configure_logging(&settings.log_level);
    let state = match AppState::new(settings.clone()) {
        Ok(state) => state,
        Err(err) => {
            eprintln!("could not initialise Rustagram: {err}");
            return ExitCode::from(2);
        }
    };
    let result = async {
        let target = parse_target(&url)?;
        let mut info = if force_headless {
            let browser = rustagram::headless::HeadlessBrowser::new(settings);
            let cookies: Vec<(String, String)> = state
                .fetcher
                .session_cookies("https://www.instagram.com/")
                .into_iter()
                .collect();
            browser
                .extract(&target, &cookies)
                .await?
                .ok_or_else(|| {
                    ApiError::private(
                        "Headless Chromium found no playable video (is Chromium installed?).",
                    )
                })?
        } else {
            state.extractor.extract(&target).await?
        };
        info.shortcode = target.shortcode.clone();
        if info.media_id.is_empty() {
            info.media_id = target.media_id;
        }
        build_payload(&state, &info, "http://localhost:3000", include_images)
    }
    .await;

    match result {
        Ok(payload) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            let error = json!({
                "status": "error",
                "error": err.error,
                "message": err.message,
            });
            eprintln!(
                "{}",
                serde_json::to_string_pretty(&error).unwrap_or_else(|_| "{}".into())
            );
            ExitCode::from(1)
        }
    }
}

async fn cmd_healthcheck(url: String) -> ExitCode {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(_) => return ExitCode::from(1),
    };
    match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => ExitCode::SUCCESS,
        _ => ExitCode::from(1),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => {
            eprintln!("Run `rustagram --help` for usage.");
            ExitCode::from(2)
        }
        Some(Commands::Serve {
            host,
            port,
            env_file,
            log_level,
        }) => cmd_serve(host, port, env_file, log_level).await,
        Some(Commands::Keygen { count, plain }) => cmd_keygen(count, plain),
        Some(Commands::Resolve {
            url,
            env_file,
            log_level,
            include_images,
            headless,
        }) => cmd_resolve(url, env_file, log_level, include_images, headless).await,
        Some(Commands::Healthcheck { url }) => cmd_healthcheck(url).await,
    }
}

#[allow(dead_code)]
fn _error_is_displayable(err: &ApiError) -> String {
    err.to_string()
}
