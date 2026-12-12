use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};

use crate::collect::hub::CollectHub;
use crate::collect::rate_limit::RateLimiter;
use crate::collect::runner;
use crate::collect::settings::CollectSettings;
use crate::config::Config;
use crate::credentials;
use crate::newapi::{NewApiClient, NewApiError};
use crate::store::{Db, SETTING_NEWAPI_HOST, SETTING_NEWAPI_TOKEN};

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub config: Arc<Config>,
    pub push_lock: Arc<tokio::sync::Mutex<()>>,
    pub collect_hub: Arc<CollectHub>,
    pub batch_create_limiter: Arc<RateLimiter>,
    pub started_at: Instant,
    pub version: &'static str,
}

impl AppState {
    pub fn new(config: Config, db: Db) -> Result<Self> {
        config.validate()?;
        if db.schedules()?.is_none() {
            db.set_schedules(&config.push_schedules)?;
        }
        let recovered = db.recover_orphan_runs(crate::now_ms())?;
        if recovered > 0 {
            tracing::warn!(recovered, "marked interrupted push runs as failed");
        }

        match CollectSettings::load(&db) {
            Ok(settings) => match runner::recover_orphans(&db, &settings, crate::now_ms()) {
                Ok(batches) if !batches.is_empty() => {
                    tracing::warn!(
                        batches = batches.len(),
                        "recovered interrupted collect jobs"
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "cannot recover collect jobs");
                }
            },
            Err(error) => tracing::warn!(%error, "cannot load collect settings"),
        }

        Ok(Self {
            db,
            config: Arc::new(config),
            push_lock: Arc::new(tokio::sync::Mutex::new(())),
            collect_hub: Arc::new(CollectHub::new()),
            batch_create_limiter: Arc::new(RateLimiter::new()),
            started_at: Instant::now(),
            version: env!("CARGO_PKG_VERSION"),
        })
    }

    /// Build a NewAPI client from the settings stored in the database.
    ///
    /// The client is built for each operation. Settings changes take effect on
    /// the next request without a restart.
    pub fn newapi_client(&self) -> Result<NewApiClient, NewApiError> {
        let host = self
            .db
            .get_setting(SETTING_NEWAPI_HOST)
            .map_err(|error| NewApiError::Configuration(error.to_string()))?;
        let token = self
            .db
            .get_setting(SETTING_NEWAPI_TOKEN)
            .map_err(|error| NewApiError::Configuration(error.to_string()))?;
        let host = host.unwrap_or_default();
        let token = token.unwrap_or_default();
        if host.trim().is_empty() || token.trim().is_empty() {
            return Err(NewApiError::NotConfigured);
        }
        NewApiClient::new(&host, &token, self.config.newapi_timeout_secs)
    }

    pub fn newapi_configured(&self) -> bool {
        let host = self.db.get_setting(SETTING_NEWAPI_HOST).ok().flatten();
        let token = self.db.get_setting(SETTING_NEWAPI_TOKEN).ok().flatten();
        host.as_deref()
            .is_some_and(|value| !value.trim().is_empty())
            && token
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
    }

    pub fn newapi_host(&self) -> String {
        self.db
            .get_setting(SETTING_NEWAPI_HOST)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    pub fn timezone(&self) -> String {
        self.config.timezone_label()
    }
}

pub fn init_state(config: Config) -> Result<AppState> {
    let db = Db::open(&config.database_path)?;
    let initial = credentials::ensure_initial_credentials(&db)
        .context("cannot initialize admin credentials")?;
    match initial {
        credentials::InitialCredentials::Generated(path) => {
            tracing::info!(
                path = %path.display(),
                "initial admin token written. Read this file and log in."
            );
        }
        credentials::InitialCredentials::FromEnv => {
            tracing::info!("initial admin token loaded from ADMIN_TOKEN");
        }
        credentials::InitialCredentials::Existing => {
            let path = credentials::credentials_file_path(&db);
            if path.exists() {
                tracing::info!(path = %path.display(), "admin credentials file");
            } else {
                tracing::info!("admin token is already configured");
            }
        }
    }
    AppState::new(config, db)
}
