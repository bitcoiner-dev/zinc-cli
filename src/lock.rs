use crate::error::AppError;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct LockMetadata {
    pub pid: u32,
    pub created_at_unix: u64,
}

pub struct ProfileLock {
    file: fs::File,
}

impl ProfileLock {
    /// Acquire an OS advisory exclusive lock (`flock` / `LockFileEx`) on `<profile>.lock`.
    /// Because the OS automatically releases advisory locks on process exit or SIGKILL,
    /// crashed processes never permanently brick a profile.
    pub fn acquire(profile_path: &Path) -> Result<Self, AppError> {
        let lock_path = profile_path.with_extension("lock");

        if let Some(parent) = lock_path.parent() {
            crate::paths::create_secure_dir_all(parent)
                .map_err(|e| AppError::Config(format!("failed to create lock dir: {e}")))?;
        }

        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }

        let mut file = options
            .open(&lock_path)
            .map_err(|e| AppError::Config(format!("failed to open lock file: {e}")))?;

        file.try_lock_exclusive()
            .map_err(|_| AppError::Config("profile is locked by another instance".to_string()))?;

        let metadata = LockMetadata {
            pid: process::id(),
            created_at_unix: now_unix(),
        };
        let bytes = serde_json::to_vec(&metadata)
            .map_err(|e| AppError::Internal(format!("failed to serialize lock metadata: {e}")))?;
        file.set_len(0)
            .map_err(|e| AppError::Config(format!("failed to truncate lock metadata: {e}")))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| AppError::Config(format!("failed to seek lock metadata: {e}")))?;
        file.write_all(&bytes)
            .map_err(|e| AppError::Config(format!("failed to write lock metadata: {e}")))?;
        file.flush()
            .map_err(|e| AppError::Config(format!("failed to flush lock metadata: {e}")))?;

        Ok(Self { file })
    }

    /// Probe whether another process (or handle) currently holds an active exclusive lock
    /// on `lock_path`. Returns `false` if the file does not exist or is stale (unheld).
    pub fn is_actively_locked(lock_path: &Path) -> bool {
        if !lock_path.exists() {
            return false;
        }
        let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path)
        else {
            return false;
        };
        match file.try_lock_exclusive() {
            Ok(()) => {
                let _ = FileExt::unlock(&file);
                false
            }
            Err(_) => true,
        }
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

#[must_use]
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::{now_unix, LockMetadata, ProfileLock};
    use crate::error::AppError;
    use std::path::PathBuf;

    fn unique_profile_path(tag: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("zinc-cli-lock-{}-{}", std::process::id(), tag))
            .join("profiles")
            .join("default.json")
    }

    #[test]
    fn now_unix_is_after_2020() {
        assert!(now_unix() > 1_577_836_800);
    }

    #[test]
    fn lock_metadata_serde_roundtrip() {
        let meta = LockMetadata {
            pid: 4321,
            created_at_unix: 1_700_000_000,
        };
        let json = serde_json::to_string(&meta).unwrap();
        let back: LockMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pid, 4321);
        assert_eq!(back.created_at_unix, 1_700_000_000);
    }

    #[test]
    fn acquire_locks_then_releases_on_drop_and_allows_reacquire() {
        let profile_path = unique_profile_path("drop");
        let lock_file = profile_path.with_extension("lock");

        {
            let _lock = ProfileLock::acquire(&profile_path).expect("acquire lock");
            assert!(lock_file.exists(), "lock file should exist while held");
            assert!(
                ProfileLock::is_actively_locked(&lock_file),
                "lock should report actively locked while held"
            );
        }
        assert!(
            !ProfileLock::is_actively_locked(&lock_file),
            "lock should not be actively locked after drop"
        );
        // Reacquiring after drop succeeds even if the lock file remains on disk.
        let reacquired = ProfileLock::acquire(&profile_path).expect("reacquire after drop");
        drop(reacquired);

        let _ = std::fs::remove_dir_all(profile_path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn stale_lock_file_does_not_block_acquire() {
        let profile_path = unique_profile_path("stale");
        let lock_file = profile_path.with_extension("lock");
        std::fs::create_dir_all(lock_file.parent().unwrap()).unwrap();
        // Simulate a stale lock file left behind by a SIGKILL'd process.
        std::fs::write(&lock_file, r#"{"pid":999999,"created_at_unix":1}"#).unwrap();

        assert!(!ProfileLock::is_actively_locked(&lock_file));
        let lock = ProfileLock::acquire(&profile_path).expect("stale file must not block acquire");
        assert!(ProfileLock::is_actively_locked(&lock_file));
        drop(lock);

        let _ = std::fs::remove_dir_all(profile_path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn second_acquire_is_rejected_while_held() {
        let profile_path = unique_profile_path("contend");
        let held = ProfileLock::acquire(&profile_path);
        assert!(held.is_ok(), "first acquire should succeed");
        match ProfileLock::acquire(&profile_path) {
            Ok(_) => panic!("second acquire should fail while lock is held"),
            Err(AppError::Config(msg)) => {
                assert!(msg.contains("locked by another instance"));
            }
            Err(other) => panic!("expected Config error, got {other:?}"),
        }
        drop(held);
        let _ = std::fs::remove_dir_all(profile_path.parent().unwrap().parent().unwrap());
    }
}
