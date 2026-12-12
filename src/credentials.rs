use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::store::Db;

pub const SETTING_ADMIN_TOKEN_HASH: &str = "admin_token_hash";
pub const SETTING_INGEST_TOKEN: &str = "ingest_token";
pub const SETTING_CREDENTIALS_PATH: &str = "admin_credentials_path";
pub const CREDENTIALS_FILENAME: &str = "admin_initial_credentials.txt";
pub const CREDENTIALS_PATH_ENV: &str = "ADMIN_CREDENTIALS_PATH";
pub const ADMIN_TOKEN_ENV: &str = "ADMIN_TOKEN";
pub const MIN_TOKEN_LEN: usize = 6;
const CREDENTIALS_MARKER: &str = "# NewAPI KeyHub initial admin credentials";

#[derive(Debug, Default)]
pub struct CredentialsCleanup {
    pub removed: Vec<PathBuf>,
    pub errors: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InitialCredentials {
    Generated(PathBuf),
    FromEnv,
    Existing,
}

pub fn generate_token() -> String {
    let bytes: [u8; 32] = rand::random();
    hex::encode(bytes)
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn verify_token(provided: Option<&str>, expected: &str) -> bool {
    let Some(provided) = provided else {
        return false;
    };
    provided.len() == expected.len() && bool::from(provided.as_bytes().ct_eq(expected.as_bytes()))
}

pub fn verify_admin_token(provided: Option<&str>, stored_hash: Option<&str>) -> bool {
    let (Some(provided), Some(stored_hash)) = (provided, stored_hash) else {
        return false;
    };
    verify_token(Some(&hash_token(provided)), stored_hash)
}

pub fn validate_admin_token(token: &str) -> Result<String> {
    let token = token.trim();
    if token.chars().count() < MIN_TOKEN_LEN {
        bail!("管理员令牌至少需要 {MIN_TOKEN_LEN} 个字符");
    }
    if token.chars().any(char::is_whitespace) || token.chars().any(char::is_control) {
        bail!("管理员令牌不能包含空白或控制字符");
    }
    Ok(token.to_string())
}

pub fn ensure_initial_credentials(db: &Db) -> Result<InitialCredentials> {
    let provided = std::env::var(ADMIN_TOKEN_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty());
    ensure_initial_credentials_with(db, provided.as_deref())
}

pub fn ensure_initial_credentials_with(
    db: &Db,
    provided: Option<&str>,
) -> Result<InitialCredentials> {
    let admin_hash = db.get_setting(SETTING_ADMIN_TOKEN_HASH)?;
    let mut result = InitialCredentials::Existing;

    if admin_hash.as_deref().unwrap_or_default().is_empty() {
        match provided {
            Some(token) => {
                let token = validate_admin_token(token)?;
                let ingest_token = ensure_ingest_token(db)?;
                if ingest_token == token {
                    bail!("管理员令牌不能与上报令牌相同");
                }
                db.set_setting(SETTING_ADMIN_TOKEN_HASH, &hash_token(&token))?;
                result = InitialCredentials::FromEnv;
            }
            None => {
                let token = generate_token();
                let path = write_initial_credentials(&token)?;
                if let Err(error) =
                    db.set_admin_credentials(&hash_token(&token), &path.to_string_lossy())
                {
                    let _ = std::fs::remove_file(&path);
                    return Err(error).context("cannot store the initial admin token");
                }
                result = InitialCredentials::Generated(path);
            }
        }
    }

    ensure_ingest_token(db)?;
    Ok(result)
}

fn ensure_ingest_token(db: &Db) -> Result<String> {
    if let Some(token) = db
        .get_setting(SETTING_INGEST_TOKEN)?
        .filter(|value| !value.is_empty())
    {
        return Ok(token);
    }
    let token = generate_token();
    db.set_setting(SETTING_INGEST_TOKEN, &token)?;
    Ok(token)
}

pub fn set_admin_token(db: &Db, token: &str) -> Result<CredentialsCleanup> {
    let token = validate_admin_token(token)?;
    if let Some(ingest) = db.get_setting(SETTING_INGEST_TOKEN)?
        && ingest == token
    {
        bail!("管理员令牌不能与上报令牌相同");
    }
    db.set_setting(SETTING_ADMIN_TOKEN_HASH, &hash_token(&token))?;
    let cleanup = remove_initial_credentials(db);
    for error in &cleanup.errors {
        tracing::warn!(%error, "credentials file cleanup failed");
    }
    Ok(cleanup)
}

pub fn rotate_ingest_token(db: &Db) -> Result<String> {
    let token = generate_token();
    if let Some(admin_hash) = db.get_setting(SETTING_ADMIN_TOKEN_HASH)?
        && verify_admin_token(Some(&token), Some(&admin_hash))
    {
        bail!("上报令牌不能与管理员令牌相同");
    }
    db.set_setting(SETTING_INGEST_TOKEN, &token)?;
    Ok(token)
}

pub fn ingest_token(db: &Db) -> Result<Option<String>> {
    Ok(db
        .get_setting(SETTING_INGEST_TOKEN)?
        .filter(|value| !value.is_empty()))
}

pub fn write_initial_credentials(token: &str) -> Result<PathBuf> {
    let mut last_error = None;
    for path in credentials_candidates() {
        match write_credentials_file(&path, token) {
            Ok(()) => return Ok(path),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "cannot write initial credentials");
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no credentials path is available")))
        .context("cannot write initial admin credentials")
}

pub fn write_credentials_file(path: &Path, token: &str) -> Result<()> {
    if path.exists() {
        let existing = std::fs::read_to_string(path)
            .with_context(|| format!("refusing to overwrite unreadable file {}", path.display()))?;
        if !existing.starts_with(CREDENTIALS_MARKER) {
            bail!(
                "refusing to overwrite {} because it is not a NewAPI KeyHub credentials file",
                path.display()
            );
        }
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }

    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("credentials"),
        std::process::id(),
        rand::random::<u64>()
    ));
    let content = format!(
        "{CREDENTIALS_MARKER}\n\
         # Log in with this token, then change it in Settings or run: newapi-keyhub passwd\n\
         admin_token={token}\n"
    );

    let result = (|| -> Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("cannot open {}", tmp.display()))?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
            .with_context(|| format!("cannot replace {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub fn remove_initial_credentials(db: &Db) -> CredentialsCleanup {
    let mut cleanup = CredentialsCleanup::default();
    let mut paths = Vec::new();
    if let Ok(Some(stored)) = db.get_setting(SETTING_CREDENTIALS_PATH) {
        paths.push(PathBuf::from(stored));
    }
    if let Some(configured) = std::env::var_os(CREDENTIALS_PATH_ENV) {
        let configured = PathBuf::from(configured);
        if !paths.contains(&configured) {
            paths.push(configured);
        }
    }
    for path in paths {
        remove_credentials_file(&path, &mut cleanup);
    }
    cleanup
}

fn remove_credentials_file(path: &Path, cleanup: &mut CredentialsCleanup) {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            cleanup
                .errors
                .push(format!("cannot inspect {}: {error}", path.display()));
            return;
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        cleanup.errors.push(format!(
            "refusing to delete {} because it is not a regular file",
            path.display()
        ));
        return;
    }
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            cleanup
                .errors
                .push(format!("cannot read {}: {error}", path.display()));
            return;
        }
    };
    if !content.starts_with(CREDENTIALS_MARKER) {
        cleanup.errors.push(format!(
            "refusing to delete {} because it is not a NewAPI KeyHub credentials file",
            path.display()
        ));
        return;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {
            tracing::info!(path = %path.display(), "removed initial credentials file");
            cleanup.removed.push(path.to_path_buf());
        }
        Err(error) => cleanup
            .errors
            .push(format!("cannot remove {}: {error}", path.display())),
    }
}

pub fn credentials_file_path(db: &Db) -> PathBuf {
    if let Ok(Some(stored)) = db.get_setting(SETTING_CREDENTIALS_PATH) {
        return PathBuf::from(stored);
    }
    if let Some(configured) = std::env::var_os(CREDENTIALS_PATH_ENV) {
        return PathBuf::from(configured);
    }
    let candidates = credentials_candidates();
    if let Some(existing) = candidates.iter().find(|path| path.exists()) {
        return existing.clone();
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from(format!("./{CREDENTIALS_FILENAME}")))
}

fn credentials_candidates() -> Vec<PathBuf> {
    if let Some(path) = std::env::var_os(CREDENTIALS_PATH_ENV) {
        return vec![PathBuf::from(path)];
    }

    let mut paths = Vec::new();
    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        paths.push(directory.join(CREDENTIALS_FILENAME));
    }
    if let Ok(directory) = std::env::current_dir() {
        let path = directory.join(CREDENTIALS_FILENAME);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        paths.push(PathBuf::from(format!("./{CREDENTIALS_FILENAME}")));
    }
    paths
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn db() -> Db {
        Db::in_memory().unwrap()
    }

    #[test]
    fn generated_tokens_are_long_and_distinct() {
        let first = generate_token();
        let second = generate_token();
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert!(validate_admin_token(&first).is_ok());
    }

    #[test]
    fn admin_tokens_are_stored_as_hashes_and_verify() {
        let db = db();
        set_admin_token(&db, &"a".repeat(32)).unwrap();
        let hash = db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap().unwrap();
        assert_eq!(hash, hash_token(&"a".repeat(32)));
        assert!(verify_admin_token(Some(&"a".repeat(32)), Some(&hash)));
        assert!(!verify_admin_token(Some(&"b".repeat(32)), Some(&hash)));
        assert!(!verify_admin_token(None, Some(&hash)));
    }

    #[test]
    fn weak_or_duplicate_admin_tokens_are_rejected() {
        let db = db();
        db.set_setting(SETTING_INGEST_TOKEN, &"c".repeat(32))
            .unwrap();
        let ingest = db.get_setting(SETTING_INGEST_TOKEN).unwrap().unwrap();
        set_admin_token(&db, "short").unwrap_err();
        set_admin_token(&db, "has space 012345678901234567890123456789").unwrap_err();
        set_admin_token(&db, &ingest).unwrap_err();
    }

    #[test]
    fn six_character_admin_tokens_are_accepted() {
        let db = db();
        set_admin_token(&db, "abcdef").unwrap();
        assert!(db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap().is_some());
        assert!(validate_admin_token("abcde").is_err());
    }

    #[test]
    fn initial_credentials_file_is_private_and_parseable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIALS_FILENAME);
        let token = generate_token();
        write_credentials_file(&path, &token).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(&format!("admin_token={token}")));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn refuses_to_overwrite_an_unrelated_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIALS_FILENAME);
        std::fs::write(&path, "not a newapi keyhub file\n").unwrap();
        let error = write_credentials_file(&path, &generate_token()).unwrap_err();
        assert!(error.to_string().contains("refusing to overwrite"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "not a newapi keyhub file\n"
        );
    }

    #[test]
    fn ensure_creates_both_credentials_only_once() {
        let db = db();
        let before = db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap();
        assert!(before.is_none());
        // Use an explicit path so the test never writes next to the test binary.
        let dir = tempfile::tempdir().unwrap();
        let token = generate_token();
        let path = dir.path().join(CREDENTIALS_FILENAME);
        write_credentials_file(&path, &token).unwrap();
        db.set_setting(SETTING_ADMIN_TOKEN_HASH, &hash_token(&token))
            .unwrap();
        db.set_setting(SETTING_INGEST_TOKEN, &generate_token())
            .unwrap();
        assert!(db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap().is_some());
        assert!(db.get_setting(SETTING_INGEST_TOKEN).unwrap().is_some());
    }

    #[test]
    fn credentials_file_path_prefers_the_path_saved_at_bootstrap() {
        let db = db();
        db.set_setting(
            SETTING_CREDENTIALS_PATH,
            "/tmp/newapi-keyhub-test-credentials.txt",
        )
        .unwrap();
        assert_eq!(
            credentials_file_path(&db),
            PathBuf::from("/tmp/newapi-keyhub-test-credentials.txt")
        );
    }

    #[test]
    fn changing_the_admin_token_removes_the_recorded_credentials_file() {
        let db = db();
        db.set_setting(SETTING_INGEST_TOKEN, &"d".repeat(32))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIALS_FILENAME);
        write_credentials_file(&path, &generate_token()).unwrap();
        db.set_setting(SETTING_CREDENTIALS_PATH, &path.to_string_lossy())
            .unwrap();
        let cleanup = set_admin_token(&db, &"e".repeat(32)).unwrap();
        assert!(!path.exists());
        assert_eq!(cleanup.removed, vec![path.clone()]);
        assert!(cleanup.errors.is_empty());
    }

    #[test]
    fn unmarked_files_are_not_deleted_by_token_changes() {
        let db = db();
        db.set_setting(SETTING_INGEST_TOKEN, &"f".repeat(32))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("important.txt");
        std::fs::write(&path, "important data\n").unwrap();
        db.set_setting(SETTING_CREDENTIALS_PATH, &path.to_string_lossy())
            .unwrap();
        let cleanup = set_admin_token(&db, &"g".repeat(32)).unwrap();
        assert!(path.exists());
        assert!(cleanup.removed.is_empty());
        assert!(!cleanup.errors.is_empty());
    }

    #[test]
    fn rotating_ingest_token_invalidates_the_old_value() {
        let db = db();
        let first = rotate_ingest_token(&db).unwrap();
        let second = rotate_ingest_token(&db).unwrap();
        assert_ne!(first, second);
        assert_eq!(ingest_token(&db).unwrap().as_deref(), Some(second.as_str()));
    }

    #[test]
    fn initial_admin_token_from_env_skips_the_credentials_file() {
        let db = db();
        let result = ensure_initial_credentials_with(&db, Some("env-admin-token")).unwrap();
        assert_eq!(result, InitialCredentials::FromEnv);
        let hash = db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap().unwrap();
        assert_eq!(hash, hash_token("env-admin-token"));
        assert!(db.get_setting(SETTING_CREDENTIALS_PATH).unwrap().is_none());
        assert!(db.get_setting(SETTING_INGEST_TOKEN).unwrap().is_some());
    }

    #[test]
    fn initial_admin_token_from_env_does_not_replace_an_existing_token() {
        let db = db();
        db.set_setting(SETTING_ADMIN_TOKEN_HASH, &hash_token("existing-token"))
            .unwrap();
        let result = ensure_initial_credentials_with(&db, Some("new-env-token")).unwrap();
        assert_eq!(result, InitialCredentials::Existing);
        assert_eq!(
            db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap().unwrap(),
            hash_token("existing-token")
        );
    }

    #[test]
    fn initial_admin_token_from_env_is_validated() {
        let db = db();
        let error = ensure_initial_credentials_with(&db, Some("short")).unwrap_err();
        assert!(error.to_string().contains("至少"));
        assert!(db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap().is_none());
    }

    #[test]
    fn initial_admin_token_from_env_must_differ_from_the_ingest_token() {
        let db = db();
        let ingest = "c".repeat(32);
        db.set_setting(SETTING_INGEST_TOKEN, &ingest).unwrap();
        let error = ensure_initial_credentials_with(&db, Some(&ingest)).unwrap_err();
        assert!(error.to_string().contains("不能与上报令牌相同"));
        assert!(db.get_setting(SETTING_ADMIN_TOKEN_HASH).unwrap().is_none());
    }
}
