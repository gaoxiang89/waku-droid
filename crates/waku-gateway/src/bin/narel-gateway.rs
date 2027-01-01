//! Thin headless CLI smoke-test binary wrapping `waku-gateway::GatewayServer`
//! and a local `DaemonSupervisor` for testing VPS + Caddy + `ssh -R` tunnels
//! without launching the full desktop GUI.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use waku_client::DaemonSupervisor;
use waku_client::persistence::{StateStore, default_gateway_path};
use waku_client::remote::LOCAL_CONNECTION_ID;
use waku_gateway::{
    DEFAULT_GATEWAY_PORT, GatewayCatalog, GatewayServer, GatewayServerOptions, HostCatalogEntry,
    HostConnectionState, HostKind, PermissionTier, ProjectCatalogEntry,
};

struct CliArgs {
    port: u16,
    public_url: Option<String>,
    open_pairing: bool,
    read_only: bool,
    trusted_proxy_header: Option<String>,
    config_path: Option<PathBuf>,
    daemon_bin: Option<PathBuf>,
}

fn print_usage() {
    eprintln!(
        "Usage: narel-gateway [OPTIONS]\n\
         \n\
         Options:\n\
         \x20 --port <PORT>                  Loopback port on 127.0.0.1 (default: {DEFAULT_GATEWAY_PORT})\n\
         \x20 --public-url <URL>             Public HTTPS URL advertised in pairing URIs\n\
         \x20 --open-pairing                 Open a 5-minute single-use pairing window on startup\n\
         \x20 --read-only                    Grant ReadOnly tier when --open-pairing is used\n\
         \x20 --trusted-proxy-header <NAME>  Proxy header for client IP backoff (e.g. X-Forwarded-For)\n\
         \x20 --config <PATH>                Path to gateway.json (defaults to platform config path)\n\
         \x20 --daemon-bin <PATH>            Path to narel-daemon executable (defaults to sibling binary)\n\
         \x20 -h, --help                     Show this help"
    );
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut args = std::env::args().skip(1);
    let mut out = CliArgs {
        port: DEFAULT_GATEWAY_PORT,
        public_url: None,
        open_pairing: false,
        read_only: false,
        trusted_proxy_header: None,
        config_path: None,
        daemon_bin: None,
    };

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            }
            "--port" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--port requires a port number".to_string())?;
                out.port = value
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port value: {value}"))?;
            }
            "--public-url" => {
                out.public_url = Some(
                    args.next()
                        .ok_or_else(|| "--public-url requires a URL".to_string())?,
                );
            }
            "--open-pairing" => out.open_pairing = true,
            "--read-only" => out.read_only = true,
            "--trusted-proxy-header" => {
                out.trusted_proxy_header =
                    Some(args.next().ok_or_else(|| {
                        "--trusted-proxy-header requires a header name".to_string()
                    })?);
            }
            "--config" => {
                out.config_path =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        "--config requires a file path".to_string()
                    })?));
            }
            "--daemon-bin" => {
                out.daemon_bin =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        "--daemon-bin requires a file path".to_string()
                    })?));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(Some(out))
}

fn resolve_daemon_binary(override_path: Option<PathBuf>) -> PathBuf {
    if let Some(path) = override_path {
        return path;
    }
    let daemon_name = format!("narel-daemon{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(&daemon_name);
        if sibling.exists() {
            return sibling;
        }
    }
    PathBuf::from(daemon_name)
}

fn run(cli: CliArgs) -> Result<(), String> {
    let config_path = cli.config_path.unwrap_or_else(default_gateway_path);
    let daemon_bin = resolve_daemon_binary(cli.daemon_bin);

    let daemon = DaemonSupervisor::spawn(&daemon_bin, false).map_err(|err| {
        format!(
            "failed to start local daemon ({}): {err:#}",
            daemon_bin.display()
        )
    })?;

    let projects = StateStore::remote(daemon.clone())
        .load_projects()
        .unwrap_or_default()
        .into_iter()
        .map(|project| ProjectCatalogEntry {
            id: project.id,
            name: project.name,
            root: project.path,
        })
        .collect::<Vec<_>>();

    let mut options = GatewayServerOptions::with_config_path(&config_path);
    options.bind_port_override = Some(cli.port);

    let server =
        GatewayServer::start(options).map_err(|err| format!("gateway start failed: {err}"))?;
    let handle = server.into_handle();

    if cli.public_url.is_some() || cli.trusted_proxy_header.is_some() {
        let current = handle.config();
        let public_url = cli.public_url.or(current.public_url);
        let trusted_proxy_header = cli.trusted_proxy_header.or(current.trusted_proxy_header);
        handle
            .update_settings(public_url, current.prevent_sleep, trusted_proxy_header)
            .map_err(|err| format!("failed to persist gateway settings: {err}"))?;
    }

    handle.update_catalog(GatewayCatalog {
        hosts: vec![HostCatalogEntry {
            id: LOCAL_CONNECTION_ID.to_string(),
            name: "Local".to_string(),
            kind: HostKind::Local,
            state: HostConnectionState::Connected,
            saved: true,
            client: Some(daemon.client()),
            projects,
        }],
        terminals: Vec::new(),
    });

    println!("narel-gateway listening on http://{}", handle.listen_addr());
    println!("gatewayId: {}", handle.gateway_id());
    println!("config: {}", config_path.display());

    if cli.open_pairing {
        let tier = if cli.read_only {
            PermissionTier::ReadOnly
        } else {
            PermissionTier::Full
        };
        let info = handle
            .open_pairing_window(None, None, tier)
            .map_err(|err| format!("failed to open pairing window: {err}"))?;
        println!("pairing window open (5m, tier={tier:?}):");
        println!("  uri:    {}", info.pairing_uri);
        println!("  secret: {}", info.secret);
    }

    println!("Press Ctrl+C to stop.");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn main() -> ExitCode {
    match parse_args() {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(cli)) => match run(cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("error: {err}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}
