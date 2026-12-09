use std::path::PathBuf;

use anyhow::{Result, bail};

pub const DEFAULT_BIND_ADDR: &str = "0.0.0.0:8080";
pub const DEFAULT_DATABASE_PATH: &str = "data/newapi-keyhub.db";
pub const DEFAULT_SCHEDULE: &str = "00:00:00";
pub const DEFAULT_BASE_PATH: &str = "";

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: String,
    /// URL prefix for all routes. Empty means the server uses the root path.
    pub base_path: String,
    pub database_path: PathBuf,
    pub push_schedules: Vec<String>,
    pub newapi_timeout_secs: u64,
    pub push_max_attempts: u32,
    pub push_retry_delay_ms: u64,
}

impl Config {
    /// Read runtime configuration from environment variables.
    ///
    /// The application does not read `.env` files. Secrets are stored in the
    /// database and managed from the admin console.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let bind_addr = lookup("BIND_ADDR")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_BIND_ADDR.to_string());

        let base_path = normalize_base_path(lookup("BASE_PATH"))?;

        let database_path = lookup("DATABASE_PATH")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_DATABASE_PATH.to_string())
            .into();

        let push_schedules = lookup("PUSH_SCHEDULES")
            .map(|value| parse_schedules(&value))
            .unwrap_or_else(|| vec![DEFAULT_SCHEDULE.to_string()]);

        let newapi_timeout_secs = parse_u64(lookup("NEWAPI_TIMEOUT_SECS"), 15, 1, 300);
        let push_max_attempts = parse_u64(lookup("PUSH_MAX_ATTEMPTS"), 3, 1, 10) as u32;
        let push_retry_delay_ms = parse_u64(lookup("PUSH_RETRY_DELAY_MS"), 300, 0, 30_000);

        let config = Self {
            bind_addr,
            base_path,
            database_path,
            push_schedules,
            newapi_timeout_secs,
            push_max_attempts,
            push_retry_delay_ms,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        use std::net::ToSocketAddrs;
        if self.bind_addr.to_socket_addrs().is_err() {
            bail!("BIND_ADDR is not a valid address: {}", self.bind_addr);
        }
        let normalized = normalize_base_path(Some(self.base_path.clone()))?;
        if normalized != self.base_path {
            bail!(
                "BASE_PATH must start with \"/\" and have no trailing \"/\": {}",
                self.base_path
            );
        }
        for expression in &self.push_schedules {
            if let Err(error) = crate::schedule::ScheduleSpec::parse(expression) {
                bail!("invalid PUSH_SCHEDULES entry {expression:?}: {error}");
            }
        }
        Ok(())
    }

    pub fn timezone_label(&self) -> String {
        std::env::var("TZ")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "system local".to_string())
    }

    /// Return the URL prefix for logs. An empty prefix becomes `/`.
    pub fn display_base_path(&self) -> &str {
        if self.base_path.is_empty() {
            "/"
        } else {
            self.base_path.as_str()
        }
    }
}

/// Normalize the optional URL prefix.
///
/// `BASE_PATH` accepts `keyhub`, `keyhub/`, `/keyhub` and `/keyhub/`. The
/// result always starts with `/` and has no trailing `/`. An empty value or
/// `/` removes the prefix. A value with an unsupported character is an error.
fn normalize_base_path(value: Option<String>) -> Result<String> {
    let Some(value) = value else {
        return Ok(DEFAULT_BASE_PATH.to_string());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok(DEFAULT_BASE_PATH.to_string());
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    let segments = with_slash.trim_matches('/');
    if segments.is_empty() {
        return Ok(DEFAULT_BASE_PATH.to_string());
    }
    for segment in segments.split('/') {
        if segment.is_empty() {
            bail!("BASE_PATH must not contain empty segments: {trimmed}");
        }
        if segment == "." || segment == ".." {
            bail!("BASE_PATH must not contain \".\" or \"..\": {trimmed}");
        }
        if !segment.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '~')
        }) {
            bail!("BASE_PATH contains an unsupported character: {trimmed}");
        }
    }
    Ok(format!("/{segments}"))
}

pub fn parse_schedules(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let parts: Vec<&str> = if trimmed.contains(';') || trimmed.contains('\n') {
        trimmed
            .split([';', '\n'])
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .collect()
    } else {
        trimmed
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .collect()
    };
    let mut schedules: Vec<String> = parts.into_iter().map(ToOwned::to_owned).collect();
    if schedules.len() > 1
        && schedules
            .iter()
            .any(|item| crate::schedule::ScheduleSpec::parse(item).is_err())
        && crate::schedule::ScheduleSpec::parse(trimmed).is_ok()
    {
        schedules = vec![trimmed.to_string()];
    }
    schedules
}

fn parse_u64(value: Option<String>, default: u64, min: u64, max: u64) -> u64 {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(default)
        .clamp(min, max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config_result(values: &[(&str, &str)]) -> Result<Config> {
        let map: HashMap<String, String> = values
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        Config::from_lookup(|key| map.get(key).cloned())
    }

    fn config(values: &[(&str, &str)]) -> Config {
        config_result(values).unwrap()
    }

    #[test]
    fn defaults_are_usable() {
        let config = config(&[]);
        assert_eq!(config.bind_addr, DEFAULT_BIND_ADDR);
        assert_eq!(config.base_path, DEFAULT_BASE_PATH);
        assert_eq!(config.database_path, PathBuf::from(DEFAULT_DATABASE_PATH));
        assert_eq!(config.push_schedules, vec![DEFAULT_SCHEDULE.to_string()]);
        assert_eq!(config.push_max_attempts, 3);
    }

    #[test]
    fn base_path_is_normalized() {
        assert_eq!(config(&[("BASE_PATH", "/keyhub")]).base_path, "/keyhub");
        assert_eq!(config(&[("BASE_PATH", "keyhub/")]).base_path, "/keyhub");
        assert_eq!(config(&[("BASE_PATH", " /keyhub/ ")]).base_path, "/keyhub");
        assert_eq!(
            config(&[("BASE_PATH", "/tools/keyhub")]).base_path,
            "/tools/keyhub"
        );
        assert_eq!(config(&[("BASE_PATH", "/")]).base_path, "");
        assert_eq!(config(&[("BASE_PATH", "  ")]).base_path, "");
    }

    #[test]
    fn invalid_base_path_is_a_startup_error() {
        for value in [
            "/key hub",
            "/keyhub//tools",
            "/../keyhub",
            "/keyhub/../x",
            "/key?hub",
        ] {
            assert!(
                config_result(&[("BASE_PATH", value)]).is_err(),
                "BASE_PATH {value:?} must fail"
            );
        }
    }

    #[test]
    fn validate_rejects_non_canonical_base_path() {
        let mut config = config(&[]);
        config.base_path = "keyhub".into();
        assert!(config.validate().is_err());
        config.base_path = "/keyhub/".into();
        assert!(config.validate().is_err());
        config.base_path = "/keyhub".into();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn reads_values_and_trims_trailing_values() {
        let config = config(&[
            ("BIND_ADDR", "127.0.0.1:9000"),
            ("DATABASE_PATH", "/tmp/kb.db"),
            ("PUSH_SCHEDULES", "00:00:00, */10 * * * * *"),
        ]);
        assert_eq!(config.bind_addr, "127.0.0.1:9000");
        assert_eq!(config.database_path, PathBuf::from("/tmp/kb.db"));
        assert_eq!(
            config.push_schedules,
            vec!["00:00:00".to_string(), "*/10 * * * * *".to_string()]
        );
    }

    #[test]
    fn schedules_are_trimmed_and_invalid_values_are_rejected() {
        assert_eq!(
            parse_schedules(" 00:00:00 , */10 * * * * * ,, "),
            vec!["00:00:00".to_string(), "*/10 * * * * *".to_string()]
        );
        assert_eq!(
            parse_schedules("0 0 9,18 * * *"),
            vec!["0 0 9,18 * * *".to_string()]
        );
        assert_eq!(
            parse_schedules("00:00:00; 0 0 9,18 * * *"),
            vec!["00:00:00".to_string(), "0 0 9,18 * * *".to_string()]
        );
        assert!(config_result(&[("PUSH_SCHEDULES", "bad")]).is_err());
    }

    #[test]
    fn explicit_empty_schedules_disable_scheduling() {
        assert!(
            config(&[("PUSH_SCHEDULES", "  ")])
                .push_schedules
                .is_empty()
        );
    }

    #[test]
    fn invalid_bind_address_is_a_startup_error() {
        assert!(config_result(&[("BIND_ADDR", "not an address")]).is_err());
    }

    #[test]
    fn numeric_settings_are_clamped() {
        let config = config(&[
            ("NEWAPI_TIMEOUT_SECS", "999"),
            ("PUSH_MAX_ATTEMPTS", "0"),
            ("PUSH_RETRY_DELAY_MS", "999999"),
        ]);
        assert_eq!(config.newapi_timeout_secs, 300);
        assert_eq!(config.push_max_attempts, 1);
        assert_eq!(config.push_retry_delay_ms, 30_000);
    }
}
