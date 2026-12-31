use crate::error::AppError;
use crate::lock::now_unix;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

/// Validate a profile name against `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`.
/// Prevents path traversal across `profile_path`, `snapshot_dir`, and `idempotency_path`.
pub fn validate_profile_name(name: &str) -> Result<(), AppError> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(AppError::Invalid(format!(
            "invalid profile name {name:?}: must be 1..=64 ASCII chars matching ^[A-Za-z0-9][A-Za-z0-9_-]{{0,63}}$"
        )));
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(AppError::Invalid(format!(
            "invalid profile name {name:?}: must start with an ASCII letter or digit"
        )));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return Err(AppError::Invalid(format!(
            "invalid profile name {name:?}: only ASCII letters, digits, '_' and '-' are allowed"
        )));
    }
    Ok(())
}

pub fn create_secure_dir_all<P: AsRef<Path>>(path: P) -> std::io::Result<()> {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        builder.mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

pub fn write_secure_file<P: AsRef<Path>>(path: P, contents: &[u8]) -> std::io::Result<()> {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        let mut file = options.open(path)?;
        file.write_all(contents)?;
        file.sync_all()
    }
    #[cfg(not(unix))]
    {
        fs::write(path, contents)
    }
}

pub fn data_dir(config: &crate::config::ServiceConfig<'_>) -> PathBuf {
    if let Some(path) = config.data_dir {
        path.to_path_buf()
    } else {
        home_dir().join(".zinc-cli")
    }
}

#[must_use]
pub fn home_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
    } else {
        PathBuf::from(".")
    }
}

pub fn profile_path(config: &crate::config::ServiceConfig<'_>) -> Result<PathBuf, AppError> {
    validate_profile_name(config.profile)?;
    let root = data_dir(config);
    let profiles = root.join("profiles");
    if !profiles.exists() {
        create_secure_dir_all(&profiles)
            .map_err(|e| AppError::Config(format!("failed to create profiles dir: {e}")))?;
    }
    Ok(profiles.join(format!("{}.json", config.profile)))
}

pub fn profile_lock_path(config: &crate::config::ServiceConfig<'_>) -> Result<PathBuf, AppError> {
    Ok(profile_path(config)?.with_extension("lock"))
}

pub fn ord_cache_key_path(profile_path: &Path) -> PathBuf {
    profile_path.with_extension("ordkey")
}

pub fn snapshot_dir(config: &crate::config::ServiceConfig<'_>) -> Result<PathBuf, AppError> {
    validate_profile_name(config.profile)?;
    let root = data_dir(config);
    let directory = root.join("snapshots").join(config.profile);
    create_secure_dir_all(&directory)
        .map_err(|e| AppError::Config(format!("failed to create snapshot dir: {e}")))?;
    Ok(directory)
}

pub fn idempotency_path(config: &crate::config::ServiceConfig<'_>) -> Result<PathBuf, AppError> {
    validate_profile_name(config.profile)?;
    let root = data_dir(config);
    Ok(root
        .join("idempotency")
        .join(format!("{}.json", config.profile)))
}

pub fn write_bytes_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        create_secure_dir_all(parent)
            .map_err(|e| AppError::Config(format!("failed to create dir for {label}: {e}")))?;
    }
    let tmp_name = format!(
        ".{}.tmp-{}-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp"),
        process::id(),
        now_unix()
    );
    let tmp_path = path.with_file_name(tmp_name);

    write_secure_file(&tmp_path, bytes)
        .map_err(|e| AppError::Config(format!("failed to write temp {label}: {e}")))?;
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::Config(format!(
            "failed to commit {label} write: {e}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        create_secure_dir_all, data_dir, home_dir, idempotency_path, ord_cache_key_path,
        profile_lock_path, profile_path, snapshot_dir, validate_profile_name, write_bytes_atomic,
        write_secure_file,
    };
    use crate::config::ServiceConfig;
    use crate::error::AppError;
    use std::path::{Path, PathBuf};

    fn unique_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("zinc-cli-paths-{}-{}", std::process::id(), tag))
    }

    fn service<'a>(data_dir: &'a Path, profile: &'a str) -> ServiceConfig<'a> {
        ServiceConfig {
            data_dir: Some(data_dir),
            profile,
            password_env: "ZINC_WALLET_PASSWORD",
            password_stdin: false,
            password_override: None,
            vault_key_env: None,
            vault_key_file: None,
            agent: false,
            network_override: None,
            explicit_network: false,
            scheme_override: None,
            payment_address_type_override: None,
            esplora_url_override: None,
            ord_url_override: None,
            ascii_mode: false,
        }
    }

    #[test]
    fn validate_profile_name_accepts_valid_and_rejects_traversal() {
        for ok in ["default", "a", "A1", "agent_01", "prod-wallet-99"] {
            assert!(validate_profile_name(ok).is_ok(), "{ok} should be valid");
        }
        let max_len = "a".repeat(64);
        assert!(validate_profile_name(&max_len).is_ok());

        let too_long = "a".repeat(65);
        for bad in [
            "",
            "-leading-dash",
            "_leading_underscore",
            ".hidden",
            "..",
            "../evil",
            "a/b",
            "a\\b",
            "with space",
            "dot.name",
            "nul\0byte",
            &too_long,
        ] {
            assert!(
                matches!(validate_profile_name(bad), Err(AppError::Invalid(_))),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn traversal_profile_rejected_across_all_path_helpers() {
        let dir = unique_dir("traversal");
        let svc = service(&dir, "../escape");
        assert!(matches!(profile_path(&svc), Err(AppError::Invalid(_))));
        assert!(matches!(profile_lock_path(&svc), Err(AppError::Invalid(_))));
        assert!(matches!(snapshot_dir(&svc), Err(AppError::Invalid(_))));
        assert!(matches!(idempotency_path(&svc), Err(AppError::Invalid(_))));
    }

    #[test]
    fn home_dir_is_non_empty() {
        let home = home_dir();
        assert!(!home.as_os_str().is_empty());
    }

    #[test]
    fn data_dir_uses_override_then_default() {
        let dir = unique_dir("data");
        let svc = service(&dir, "default");
        assert_eq!(data_dir(&svc), dir);

        let mut no_override = service(&dir, "default");
        no_override.data_dir = None;
        assert!(data_dir(&no_override).ends_with(".zinc-cli"));
    }

    #[test]
    fn profile_path_lock_ordkey_and_idempotency_derived() {
        let dir = unique_dir("profile");
        let svc = service(&dir, "acct");
        let path = profile_path(&svc).expect("profile path");
        assert!(path.ends_with("profiles/acct.json"));
        assert!(dir.join("profiles").is_dir());

        let lock = profile_lock_path(&svc).expect("lock path");
        assert!(lock.ends_with("profiles/acct.lock"));

        let ordkey = ord_cache_key_path(&path);
        assert!(ordkey.ends_with("profiles/acct.ordkey"));

        let idem = idempotency_path(&svc).expect("idempotency path");
        assert!(idem.ends_with("idempotency/acct.json"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_dir_is_created_per_profile() {
        let dir = unique_dir("snap");
        let svc = service(&dir, "myprofile");
        let snap = snapshot_dir(&svc).expect("snapshot dir");
        assert!(snap.ends_with("snapshots/myprofile"));
        assert!(snap.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_bytes_atomic_creates_parents_and_writes() {
        let dir = unique_dir("atomic");
        let path = dir.join("nested").join("file.bin");
        write_bytes_atomic(&path, b"payload", "test").expect("atomic write");
        assert_eq!(std::fs::read(&path).unwrap(), b"payload");

        write_bytes_atomic(&path, b"updated", "test").expect("atomic overwrite");
        assert_eq!(std::fs::read(&path).unwrap(), b"updated");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_dir_and_write_secure_file() {
        let dir = unique_dir("secure");
        create_secure_dir_all(&dir).expect("mkdir");
        assert!(dir.is_dir());
        let path = dir.join("secret.txt");
        write_secure_file(&path, b"top secret").expect("write");
        assert_eq!(std::fs::read(&path).unwrap(), b"top secret");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
