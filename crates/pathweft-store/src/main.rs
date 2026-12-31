use std::path::PathBuf;

use pathweft_store::server;
use pathweft_store::{Config, Store};
use tokio::sync::watch;

fn usage() -> &'static str {
    "usage: pathweft-store [--config FILE]\n       pathweft-store check-config [--config FILE]\n       PATHWEFT_STORE_CONFIG, PATHWEFT_STORE_* environment variables are also read"
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut check_config = false;
    let mut config_path: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "check-config" => check_config = true,
            "--config" => {
                index += 1;
                if index >= args.len() {
                    eprintln!("pathweft-store: --config needs a file");
                    std::process::exit(2);
                }
                config_path = Some(PathBuf::from(&args[index]));
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return;
            }
            other => {
                if let Some(value) = other.strip_prefix("--config=") {
                    config_path = Some(PathBuf::from(value));
                } else {
                    eprintln!("pathweft-store: unknown argument {other}");
                    eprintln!("{}", usage());
                    std::process::exit(2);
                }
            }
        }
        index += 1;
    }
    if config_path.is_none()
        && let Ok(value) = std::env::var("PATHWEFT_STORE_CONFIG")
        && !value.trim().is_empty()
    {
        config_path = Some(PathBuf::from(value.trim()));
    }
    let config = match Config::load(config_path.as_deref()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("pathweft-store: config error: {error}");
            std::process::exit(2);
        }
    };
    if check_config {
        print!("{}", config.summary());
        return;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            eprintln!("pathweft-store: cannot start runtime");
            std::process::exit(1);
        }
    };
    let code = runtime.block_on(async move { run(config).await });
    if let Err(error) = code {
        eprintln!("pathweft-store: {error}");
        std::process::exit(1);
    }
}

async fn run(config: Config) -> Result<(), String> {
    let listen = config.listen;
    let store = Store::open(config)?;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|_| "cannot bind listen address".to_string())?;
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_stop_signal().await;
        let _ = tx.send(true);
    });
    server::serve(listener, store, rx)
        .await
        .map_err(|_| "server failed".to_string())
}

async fn wait_for_stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
