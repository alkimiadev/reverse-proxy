use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use arc_swap::ArcSwap;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tracing::{error, info, warn};

use reverse_proxy::admin::handler::AdminState;
use reverse_proxy::admin::{load_admin_key, AdminAuthConfig};
use reverse_proxy::cli;
use reverse_proxy::config::ConfigReloadHandle;
use reverse_proxy::config::DynamicConfig;
use reverse_proxy::health;
use reverse_proxy::logging;
use reverse_proxy::proxy::{build_router, create_client_tls_config, create_http_client, ProxyState};
use reverse_proxy::rate_limit::{start_eviction_task, RateLimiter};
use reverse_proxy::server::{
    drain_in_flight, drain_upgraded_connections, serve_https_listener,
    ConnectionSemaphore, InFlightCounter, UPGRADED_DRAIN_GRACE_SECS,
};
use reverse_proxy::shutdown::GracefulShutdown;
use reverse_proxy::tls::acceptor::{setup_tls, TlsMode};
use reverse_proxy::tls::cert_health::TlsCertHealth;
use reverse_proxy::tls::redirect;

fn notify_systemd_ready() {
    if std::env::var("NOTIFY_SOCKET").is_ok() {
        match sd_notify::notify(true, &[sd_notify::NotifyState::Ready]) {
            Ok(()) => info!("sd_notify: READY=1 sent"),
            Err(e) => warn!("sd_notify: failed to notify systemd: {}", e),
        }
    }
}

fn main() {
    let args = cli::parse();

    if args.validate {
        match cli::run_validate(&args) {
            Ok(()) => std::process::exit(0),
            Err(_) => std::process::exit(1),
        }
    }

    let loaded_config = match cli::load_config(&args) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    };

    let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");

    rt.block_on(async move {
        if let Err(e) = run_server(loaded_config, &args.config).await {
            error!("fatal error: {e:#}");
            std::process::exit(1);
        }
    });
}

async fn run_server(loaded_config: cli::LoadedConfig, config_path: &str) -> Result<()> {
    let log_init = logging::init(&loaded_config.static_config.logging)
        .context("failed to initialize logging")?;

    info!("reverse-proxy starting");

    reverse_proxy::config::fd_budget::warn_if_default_nofile(
        loaded_config.static_config.max_connections,
    );

    let dynamic_config: DynamicConfig = loaded_config.dynamic_config;
    let config_arc = Arc::new(ArcSwap::from_pointee(dynamic_config));

    let shutdown = Arc::new(GracefulShutdown::new(
        loaded_config.static_config.shutdown_timeout_secs,
    ));

    let rate_limiter = Arc::new(RateLimiter::new(config_arc.clone()));

    let http_client = create_http_client();
    let client_tls_config =
        create_client_tls_config().context("failed to build TLS client config")?;
    let https_client = reverse_proxy::proxy::create_https_client(client_tls_config.clone())
        .context("failed to build HTTPS client")?;

    let proxy_state = Arc::new(ProxyState {
        config: config_arc.clone(),
        http_client,
        https_client,
        client_tls_config,
        ws_refusal_coalescer: reverse_proxy::proxy::RefusalWarnCoalescer::default(),
    });

    let reload_handle = Arc::new(ConfigReloadHandle::new(
        config_arc.clone(),
        loaded_config.static_config.clone(),
        loaded_config.allow_wildcard_bind,
    ));

    reverse_proxy::shutdown::register_signal_handlers(
        shutdown.clone(),
        reload_handle.clone(),
        config_path.to_string(),
        log_init.reopen_handle,
    )?;

    let admin_auth = if !loaded_config.static_config.admin_key_path.is_empty() {
        match load_admin_key(&loaded_config.static_config.admin_key_path) {
            Ok(Some(hash)) => Some(Arc::new(AdminAuthConfig { admin_key_hash: hash })),
            Ok(None) => {
                warn!("admin key file not found or empty, disabling admin endpoints");
                None
            }
            Err(e) => {
                warn!("admin key load failed, disabling admin endpoints: {}", e);
                None
            }
        }
    } else {
        None
    };

    let in_flight = InFlightCounter::new();
    let start_time = Instant::now();
    let cert_health = Arc::new(TlsCertHealth::new());
    let key_hash_arc = admin_auth.as_ref().map(|auth| {
        Arc::new(ArcSwap::from_pointee(auth.admin_key_hash))
    });

    let admin_state = admin_auth.map(|_auth| {
        Arc::new(AdminState {
            reload_handle: reload_handle.clone(),
            config_path: config_path.to_string(),
            start_time,
            key_hash: key_hash_arc.as_ref().unwrap().clone(),
            cert_health: cert_health.clone(),
            connection_counters: in_flight.clone(),
        })
    });

    if loaded_config.static_config.health_check_port > 0 {
        let (health_addr, _health_handle) =
            health::start_health_check_listener(
                loaded_config.static_config.health_check_port,
                admin_state,
                key_hash_arc,
            )
                .await
                .context("failed to bind health check port")?;
        info!(addr = %health_addr, "Health check listener bound");
    }

    let mut bound_listeners = Vec::new();

    for listener_config in &loaded_config.static_config.listeners {
        if listener_config.http_port > 0 {
            let (http_addr, _http_handle) = redirect::start_http_redirect_listener(listener_config)
                .await
                .context(format!(
                    "failed to bind HTTP redirect listener on {}:{}",
                    listener_config.bind_addr, listener_config.http_port
                ))?;
            info!(addr = %http_addr, "HTTP redirect listener bound");
        }

        let https_addr: SocketAddr = format!(
            "{}:{}",
            listener_config.bind_addr, listener_config.https_port
        )
        .parse()
        .context(format!(
            "invalid HTTPS bind address {}:{}",
            listener_config.bind_addr, listener_config.https_port
        ))?;

        let https_tcp = TcpListener::bind(https_addr).await.context(format!(
            "failed to bind HTTPS listener on {}:{}",
            listener_config.bind_addr, listener_config.https_port
        ))?;

        let local_addr = https_tcp.local_addr()?;
        info!(addr = %local_addr, "HTTPS listener bound");

        bound_listeners.push((listener_config.clone(), https_tcp));
    }

    let mut tls_acceptors = Vec::new();
    for (listener_config, _) in &bound_listeners {
        let tls_mode = setup_tls(
            &listener_config.tls,
            shutdown.clone(),
            cert_health.clone(),
        )
        .context(format!(
            "failed to setup TLS for listener {}",
            listener_config.bind_addr
        ))?;

        match tls_mode {
            TlsMode::Manual(server_config) => {
                let acceptor = TlsAcceptor::from(server_config);
                tls_acceptors.push(acceptor);
                info!(
                    addr = %listener_config.bind_addr,
                    "Manual TLS configured"
                );
            }
            TlsMode::Acme { default_config, .. } => {
                let acceptor = TlsAcceptor::from(default_config);
                tls_acceptors.push(acceptor);
                info!(
                    addr = %listener_config.bind_addr,
                    "ACME TLS configured"
                );
            }
        }
    }

    if bound_listeners.len() != tls_acceptors.len() {
        anyhow::bail!(
            "listener/acceptor count mismatch: {} listeners, {} acceptors",
            bound_listeners.len(),
            tls_acceptors.len()
        );
    }

    let _eviction_handle = start_eviction_task(
        rate_limiter.clone(),
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(300),
        shutdown.subscribe(),
    );

    let conn_sem = ConnectionSemaphore::new(loaded_config.static_config.max_connections);

    let app = build_router(proxy_state.clone(), config_arc.clone(), rate_limiter);

    info!(
        max_connections = conn_sem.max_connections(),
        "global connection semaphore created (shared across all listeners)"
    );

    let mut https_server_handles = Vec::new();

    for ((listener_config, tcp_listener), tls_acceptor) in
        bound_listeners.into_iter().zip(tls_acceptors)
    {
        let shutdown_rx = shutdown.subscribe();

        let handle = tokio::spawn(serve_https_listener(
            tcp_listener,
            tls_acceptor,
            app.clone(),
            shutdown_rx,
            in_flight.clone(),
            std::time::Duration::from_secs(
                loaded_config.static_config.connection_idle_timeout_secs,
            ),
            std::time::Duration::from_secs(
                loaded_config.static_config.tls_handshake_timeout_secs,
            ),
            conn_sem.clone(),
        ));

        info!(
            bind_addr = %listener_config.bind_addr,
            https_port = listener_config.https_port,
            "HTTPS listener accepting connections"
        );

        https_server_handles.push(handle);
    }

    info!("all listeners started");
    notify_systemd_ready();

    let mut shutdown_rx = shutdown.subscribe();
    shutdown_rx
        .changed()
        .await
        .map_err(|_| anyhow::anyhow!("shutdown channel error"))?;

    info!("shutdown signal received, starting graceful shutdown");

    let shutdown_timeout = shutdown.shutdown_timeout();
    for handle in https_server_handles {
        let result = tokio::time::timeout(shutdown_timeout, handle).await;
        if result.is_err() {
            warn!("shutdown timeout expired, aborting listener task");
        }
    }

    let remaining = drain_in_flight(&in_flight, shutdown.shutdown_timeout()).await;
    if remaining > 0 {
        warn!(
            remaining = remaining,
            "shutdown timeout expired, forcing exit"
        );
    } else {
        info!("all in-flight requests completed");
    }

    let upgraded_remaining = drain_upgraded_connections(
        &in_flight,
        std::time::Duration::from_secs(UPGRADED_DRAIN_GRACE_SECS),
    )
    .await;
    if upgraded_remaining > 0 {
        warn!(
            remaining = upgraded_remaining,
            grace_secs = UPGRADED_DRAIN_GRACE_SECS,
            "upgraded connection drain grace expired, force-closing upgraded connections"
        );
    } else {
        info!("all upgraded connections drained (or none were open)");
    }

    Ok(())
}
