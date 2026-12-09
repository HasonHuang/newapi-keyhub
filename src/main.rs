use std::io::IsTerminal;
use std::process::ExitCode;

use newapi_keyhub::api;
use newapi_keyhub::collect;
use newapi_keyhub::config::Config;
use newapi_keyhub::credentials;
use newapi_keyhub::maintenance;
use newapi_keyhub::scheduler;
use newapi_keyhub::state::init_state;
use newapi_keyhub::store::Db;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();

    if std::env::args().nth(1).as_deref() == Some("passwd") {
        return match change_password() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                ExitCode::FAILURE
            }
        };
    }

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("Configuration error: {error}");
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        bind = %config.bind_addr,
        base_path = %config.display_base_path(),
        database = %config.database_path.display(),
        timezone = %config.timezone_label(),
        "starting NewAPI KeyHub"
    );

    let state = match init_state(config.clone()) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("Startup error: {error:#}");
            return ExitCode::FAILURE;
        }
    };

    if !state.newapi_configured() {
        tracing::warn!("NewAPI is not configured. Set it in the admin console.");
    }
    match state.db.count_rules() {
        Ok(0) => tracing::warn!(
            "No channel rules exist. Add a rule in the admin console before pushing."
        ),
        Ok(count) => tracing::info!(count, "channel rules loaded"),
        Err(error) => tracing::error!(%error, "cannot count channel rules"),
    }

    let app = api::router(state.clone());
    let listener = match tokio::net::TcpListener::bind(&config.bind_addr).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Cannot bind {}: {error}", config.bind_addr);
            return ExitCode::FAILURE;
        }
    };
    let address = listener
        .local_addr()
        .map(|address| address.to_string())
        .unwrap_or_else(|_| config.bind_addr.clone());
    let console_path = if config.base_path.is_empty() {
        "/".to_string()
    } else {
        format!("{}/", config.base_path)
    };
    tracing::info!("admin console listening on http://{address}{console_path}");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let scheduler_task = tokio::spawn(scheduler::run(state.clone(), shutdown_rx.clone()));
    let maintenance_task = tokio::spawn(maintenance::run(state.clone(), shutdown_rx.clone()));
    let expirer_task = tokio::spawn(collect::runner::run_expirer(
        state.clone(),
        shutdown_rx.clone(),
    ));
    let collect_scheduler_task = tokio::spawn(collect::scheduler::run(state, shutdown_rx));

    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    let _ = shutdown_tx.send(true);
    let _ = scheduler_task.await;
    let _ = maintenance_task.await;
    let _ = expirer_task.await;
    let _ = collect_scheduler_task.await;

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Server error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn change_password() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    if !config.database_path.exists() {
        anyhow::bail!(
            "数据库不存在：{}。请先启动服务一次。",
            config.database_path.display()
        );
    }
    let db = Db::open(&config.database_path)?;
    if db
        .get_setting(credentials::SETTING_ADMIN_TOKEN_HASH)?
        .is_none()
    {
        anyhow::bail!(
            "数据库中还没有管理员令牌。请先启动服务一次，读取 {}。",
            credentials::CREDENTIALS_FILENAME
        );
    }
    let token = read_new_admin_token()?;
    let cleanup = credentials::set_admin_token(&db, &token)?;
    if cleanup.errors.is_empty() {
        if cleanup.removed.is_empty() {
            println!("管理员令牌已更新。");
        } else {
            println!("管理员令牌已更新。初始凭据文件已删除。");
        }
    } else {
        println!(
            "管理员令牌已更新，但初始凭据文件未删除：{}",
            cleanup.errors.join("; ")
        );
    }
    Ok(())
}

fn read_new_admin_token() -> anyhow::Result<String> {
    if let Some(token) = std::env::args().nth(2) {
        return Ok(token);
    }
    if std::io::stdin().is_terminal() {
        let first = rpassword::prompt_password("新管理员令牌（至少 6 字符，建议 32 位以上）: ")?;
        let second = rpassword::prompt_password("再次输入: ")?;
        if first != second {
            anyhow::bail!("两次输入不一致");
        }
        Ok(first)
    } else {
        use std::io::BufRead;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok(line.trim().to_string())
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("newapi_keyhub=info,info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot install Ctrl+C handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "cannot install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received");
}
