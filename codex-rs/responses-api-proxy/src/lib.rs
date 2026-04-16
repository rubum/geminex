use std::fs::File;
use std::fs::{self};
use std::io::Read;
use std::io::Write;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use clap::Parser;
use reqwest::StatusCode as ReqwestStatusCode;
use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::header::AUTHORIZATION;
use reqwest::header::HOST;
use reqwest::header::HeaderMap;
use reqwest::header::HeaderName;
use reqwest::header::HeaderValue;
use serde::Serialize;
use tiny_http::Header;
use tiny_http::Method;
use tiny_http::Request;
use tiny_http::Response;
use tiny_http::Server;
use tiny_http::StatusCode;

mod dump;
mod gemini;
mod read_api_key;
use dump::ExchangeDumper;
use read_api_key::read_auth_headers_from_stdin;

/// CLI arguments for the proxy.
#[derive(Debug, Clone, Parser)]
#[command(name = "responses-api-proxy", about = "Minimal OpenAI responses proxy")]
pub struct Args {
    /// Port to listen on. If not set, an ephemeral port is used.
    #[arg(long)]
    pub port: Option<u16>,

    /// Path to a JSON file to write startup info (single line). Includes {"port": <u16>}.
    #[arg(long, value_name = "FILE")]
    pub server_info: Option<PathBuf>,

    /// Enable HTTP shutdown endpoint at GET /shutdown
    #[arg(long)]
    pub http_shutdown: bool,

    /// Absolute URL the proxy should forward requests to (defaults to OpenAI).
    #[arg(long, default_value = "https://api.openai.com/v1/responses")]
    pub upstream_url: String,

    /// Directory where request/response dumps should be written as JSON.
    #[arg(long, value_name = "DIR")]
    pub dump_dir: Option<PathBuf>,

    /// Enable translation from Responses API to Chat Completions API
    #[arg(long)]
    pub gemini_bridge: bool,
}

#[derive(Serialize)]
struct ServerInfo {
    port: u16,
    pid: u32,
}

struct ForwardConfig {
    upstream_url: Url,
    host_header: HeaderValue,
}

/// Tracks the pool of available API keys parsed at startup.
///
/// Because the proxy spins off an independent thread for each incoming request,
/// a `RwLock` is used around `KeyPool`. Threads read the current key quickly to
/// build their outgoing requests, but if they encounter a `429 Too Many Requests`,
/// they take a `write` lock to increment the pointer so subsequent proxy requests
/// automatically failover to the next available key.
struct KeyPool {
    headers: Vec<HeaderValue>,
    current_index: usize,
}

/// Entry point for the library main, for parity with other crates.
pub fn run_main(args: Args) -> Result<()> {
    let auth_headers_strs = read_auth_headers_from_stdin()?;
    let mut pool_headers = Vec::new();
    for auth_header in auth_headers_strs {
        // As part of our effort to to keep each `auth_header` secret, we use a
        // combination of `from_static()` and `set_sensitive(true)`.
        let mut header_value = HeaderValue::from_static(auth_header);
        header_value.set_sensitive(true);
        pool_headers.push(header_value);
    }
    let key_pool = Arc::new(RwLock::new(KeyPool {
        headers: pool_headers,
        current_index: 0,
    }));

    let upstream_url = Url::parse(&args.upstream_url).context("parsing --upstream-url")?;
    let host = match (upstream_url.host_str(), upstream_url.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_string(),
        _ => return Err(anyhow!("upstream URL must include a host")),
    };
    let host_header =
        HeaderValue::from_str(&host).context("constructing Host header from upstream URL")?;

    let forward_config = Arc::new(ForwardConfig {
        upstream_url,
        host_header,
    });
    let dump_dir = args
        .dump_dir
        .map(ExchangeDumper::new)
        .transpose()
        .context("creating --dump-dir")?
        .map(Arc::new);

    let (listener, bound_addr) = bind_listener(args.port)?;
    if let Some(path) = args.server_info.as_ref() {
        write_server_info(path, bound_addr.port())?;
    }
    let server = Server::from_listener(listener, None)
        .map_err(|err| anyhow!("creating HTTP server: {err}"))?;
    let client = Arc::new(
        Client::builder()
            // Disable reqwest's 30s default so long-lived response streams keep flowing.
            .timeout(None::<Duration>)
            .build()
            .context("building reqwest client")?,
    );

    eprintln!("responses-api-proxy listening on {bound_addr}");

    let http_shutdown = args.http_shutdown;
    let gemini_bridge = args.gemini_bridge;
    for request in server.incoming_requests() {
        let client = client.clone();
        let key_pool = key_pool.clone();
        let forward_config = forward_config.clone();
        let dump_dir = dump_dir.clone();
        std::thread::spawn(move || {
            if http_shutdown && request.method() == &Method::Get && request.url() == "/shutdown" {
                let _ = request.respond(Response::new_empty(StatusCode(200)));
                std::process::exit(0);
            }

            if let Err(e) = forward_request(
                &client,
                &key_pool,
                &forward_config,
                dump_dir.as_deref(),
                request,
                gemini_bridge,
            ) {
                eprintln!("forwarding error: {e}");
            }
        });
    }

    Err(anyhow!("server stopped unexpectedly"))
}

fn bind_listener(port: Option<u16>) -> Result<(TcpListener, SocketAddr)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port.unwrap_or(0)));
    let listener = TcpListener::bind(addr).with_context(|| format!("failed to bind {addr}"))?;
    let bound = listener.local_addr().context("failed to read local_addr")?;
    Ok((listener, bound))
}

fn write_server_info(path: &Path, port: u16) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let info = ServerInfo {
        port,
        pid: std::process::id(),
    };
    let mut data = serde_json::to_string(&info)?;
    data.push('\n');
    let mut f = File::create(path)?;
    f.write_all(data.as_bytes())?;
    Ok(())
}

fn forward_request(
    client: &Client,
    key_pool: &Arc<RwLock<KeyPool>>,
    config: &ForwardConfig,
    dump_dir: Option<&ExchangeDumper>,
    mut req: Request,
    gemini_bridge: bool,
) -> Result<()> {
    // Only allow POST /v1/responses exactly, no query string.
    let method = req.method().clone();
    let url_path = req.url().to_string();
    let allow = method == Method::Post && url_path == "/v1/responses";

    if !allow {
        let resp = Response::new_empty(StatusCode(403));
        let _ = req.respond(resp);
        return Ok(());
    }

    // Read request body
    let mut body = Vec::new();
    let reader = req.as_reader();
    reader.read_to_end(&mut body)?;

    if gemini_bridge {
        match serde_json::from_slice::<serde_json::Value>(&body) {
            Ok(json_body) => {
                let translated = gemini::translate_request(json_body);
                match serde_json::to_vec(&translated) {
                    Ok(translated_bytes) => {
                        body = translated_bytes;
                    }
                    Err(e) => eprintln!("Failed to serialize translated body: {}", e),
                }
            }
            Err(e) => {
                eprintln!("Failed to parse incoming body as JSON: {}", e);
                eprintln!("Body was: {}", String::from_utf8_lossy(&body));
            }
        }
    }

    let exchange_dump = dump_dir.and_then(|dump_dir| {
        dump_dir
            .dump_request(&method, &url_path, req.headers(), &body)
            .map_err(|err| {
                eprintln!("responses-api-proxy failed to dump request: {err}");
                err
            })
            .ok()
    });

    // Build headers for upstream, forwarding everything from the incoming
    // request except Authorization (we replace it below).
    let mut headers = HeaderMap::new();
    for header in req.headers() {
        let name_ascii = header.field.as_str();
        let lower = name_ascii.to_ascii_lowercase();
        if lower.as_str() == "authorization"
            || lower.as_str() == "host"
            || lower.as_str() == "content-length"
        {
            continue;
        }

        let header_name = match HeaderName::from_bytes(lower.as_bytes()) {
            Ok(name) => name,
            Err(_) => continue,
        };
        if let Ok(value) = HeaderValue::from_bytes(header.value.as_bytes()) {
            headers.append(header_name, value);
        }
    }

    headers.insert(HOST, config.host_header.clone());

    let max_attempts = { key_pool.read().unwrap().headers.len() };
    let mut attempts = 0;

    // Retry loop: If we encounter a `429 Too Many Requests` status from the upstream provider,
    // we seamlessly swap to the next API key in the `KeyPool` and re-send the request.
    // This perfectly insulates the parent proxy process (and Codex) from free-tier rate limits.
    let upstream_resp = loop {
        let auth_header_value = {
            let pool = key_pool.read().unwrap();
            pool.headers[pool.current_index].clone()
        };

        let mut current_headers = headers.clone();
        current_headers.insert(AUTHORIZATION, auth_header_value);

        let resp_result = client
            .post(config.upstream_url.clone())
            .headers(current_headers)
            // It is safe (and very cheap) to clone the body bytes here since they are
            // just a relatively small Vec<u8> JSON payload.
            .body(body.clone())
            .send();

        match resp_result {
            Ok(resp) => {
                if resp.status() == ReqwestStatusCode::TOO_MANY_REQUESTS
                    && attempts < max_attempts - 1
                {
                    attempts += 1;
                    {
                        let mut pool = key_pool.write().unwrap();
                        let next_index = (pool.current_index + 1) % pool.headers.len();
                        eprintln!(
                            "responses-api-proxy: received 429 Too Many Requests on key {}/{}. Rotating to key {}.",
                            pool.current_index + 1,
                            max_attempts,
                            next_index + 1
                        );
                        pool.current_index = next_index;
                    }
                    continue;
                }
                break resp;
            }
            Err(e) => return Err(e).context("forwarding request to upstream"),
        }
    };

    // We have to create an adapter between a `reqwest::blocking::Response`
    // and a `tiny_http::Response`. Fortunately, `reqwest::blocking::Response`
    // implements `Read`, so we can use it directly as the body of the
    // `tiny_http::Response`.
    let status = upstream_resp.status();
    let mut response_headers = Vec::new();
    for (name, value) in upstream_resp.headers().iter() {
        // Skip headers that tiny_http manages itself.
        if matches!(
            name.as_str(),
            "content-length" | "transfer-encoding" | "connection" | "trailer" | "upgrade"
        ) {
            continue;
        }

        if let Ok(header) = Header::from_bytes(name.as_str().as_bytes(), value.as_bytes()) {
            response_headers.push(header);
        }
    }

    let content_length = upstream_resp.content_length().and_then(|len| {
        if len <= usize::MAX as u64 {
            Some(len as usize)
        } else {
            None
        }
    });

    let response_body: Box<dyn Read + Send> = if let Some(exchange_dump) = exchange_dump {
        let headers = upstream_resp.headers().clone();
        let tee = exchange_dump.tee_response_body(status.as_u16(), &headers, upstream_resp);
        if gemini_bridge {
            Box::new(gemini::GeminiSseAdapter::new(tee))
        } else {
            Box::new(tee)
        }
    } else {
        if gemini_bridge {
            Box::new(gemini::GeminiSseAdapter::new(upstream_resp))
        } else {
            Box::new(upstream_resp)
        }
    };

    let response = Response::new(
        StatusCode(status.as_u16()),
        response_headers,
        response_body,
        content_length,
        None,
    );

    let _ = req.respond(response);
    Ok(())
}
