use anyhow::{Context, Result};
use rustbreak::{deser::Ron, error::BackendError, PathDatabase, RustbreakError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Saves go through a temp file + rename, so a crash mid-save cannot
/// corrupt the database.
pub struct FileDatabase {
    db: PathDatabase<HashMap<String, HostDatabaseEntry>, Ron>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, Copy)]
pub struct HostDatabaseEntry {
    pub connection_count: i64,
    pub last_used_date: i64,
}

impl FileDatabase {
    pub fn new(path: &Path) -> Result<FileDatabase> {
        let load = || {
            PathDatabase::<HashMap<String, HostDatabaseEntry>, Ron>::load_from_path_or_default(
                path.to_path_buf(),
            )
        };

        match load() {
            Ok(db) => Ok(FileDatabase { db }),
            // A corrupt database should not make the app unusable: move it
            // aside and start from a fresh one. Other errors (permissions,
            // IO) say nothing about the contents, so the file is left alone.
            Err(RustbreakError::DeSerialization(error)) => {
                let backup = free_backup_path(path);
                std::fs::rename(path, &backup).with_context(|| {
                    format!(
                        "Database at {} is unreadable ({error}) and could not be backed up to {}",
                        path.display(),
                        backup.display()
                    )
                })?;
                eprintln!(
                    "Warning: unreadable database at {} moved to {} ({error})",
                    path.display(),
                    backup.display()
                );

                let db = load().with_context(|| {
                    format!(
                        "Error while creating a fresh database at {}",
                        path.display()
                    )
                })?;
                Ok(FileDatabase { db })
            }
            Err(error) => Err(error)
                .with_context(|| format!("Could not open the database at {}", path.display())),
        }
    }

    pub fn read_entries<F, R>(&self, f: F) -> Result<R, RustbreakError>
    where
        F: FnOnce(&HashMap<String, HostDatabaseEntry>) -> R,
    {
        self.db.read(f)
    }

    #[cfg(test)]
    pub fn get_host_values(&self, host_key: &str) -> Result<HostDatabaseEntry, RustbreakError> {
        self.db
            .read(|db| db.get(host_key).copied().unwrap_or_default())
    }

    #[cfg(test)]
    pub fn save_host_values(
        &self,
        host_key: &str,
        connection_count: i64,
        last_used_date: i64,
    ) -> Result<(), RustbreakError> {
        self.db.write(|db| {
            db.insert(
                host_key.to_owned(),
                HostDatabaseEntry {
                    connection_count,
                    last_used_date,
                },
            );
        })?;

        self.db.save()?;
        Ok(())
    }

    /// Reloads the latest state from disk so concurrent sessions are not
    /// clobbered, increments the host's connection count, and saves atomically.
    pub fn record_connection(
        &self,
        host_key: &str,
        last_used_date: i64,
    ) -> Result<(), RustbreakError> {
        match self.db.load() {
            Ok(()) => {}
            Err(RustbreakError::Backend(BackendError::Io(ref err)))
                if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }

        self.db.write(|db| {
            let entry = db.entry(host_key.to_owned()).or_default();
            entry.connection_count = entry.connection_count.saturating_add(1);
            entry.last_used_date = last_used_date;
        })?;

        self.db.save()?;
        Ok(())
    }
}

/// First of `<path>.bak`, `<path>.bak.1`, ... that does not exist yet, so an
/// earlier backup is never overwritten.
fn free_backup_path(path: &Path) -> PathBuf {
    let mut base: OsString = path.as_os_str().to_os_string();
    base.push(".bak");

    std::iter::once(PathBuf::from(&base))
        .chain((1..).map(|n| {
            let mut candidate = base.clone();
            candidate.push(format!(".{n}"));
            PathBuf::from(candidate)
        }))
        .find(|candidate| candidate.symlink_metadata().is_err())
        .expect("unbounded candidate list")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Each test gets its own database file so parallel tests cannot clobber
    /// or delete each other's data.
    fn get_test_db_path() -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);

        let test_dir = std::env::temp_dir().join("fast_ssh_tests");
        fs::create_dir_all(&test_dir).unwrap();
        let path = test_dir.join(format!(
            "test_db_{}_{}.ron",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        path
    }

    fn cleanup_test_db(path: &Path) {
        let _ = fs::remove_file(path);
    }

    #[test]
    fn test_file_database_new() {
        let path = get_test_db_path();
        let result = FileDatabase::new(&path);
        assert!(
            result.is_ok(),
            "failed to create database: {:?}",
            result.err()
        );
        cleanup_test_db(&path);
    }

    #[test]
    fn test_get_host_values_nonexistent() {
        let path = get_test_db_path();
        let db = FileDatabase::new(&path).expect("failed to create database");

        let entry = db.get_host_values("nonexistent-host").expect("read failed");
        assert_eq!(entry.connection_count, 0);
        assert_eq!(entry.last_used_date, 0);

        cleanup_test_db(&path);
    }

    #[test]
    fn test_save_and_get_host_values() {
        let path = get_test_db_path();
        let db = FileDatabase::new(&path).expect("failed to create database");

        db.save_host_values("test-host", 42, 1234567890)
            .expect("save failed");

        let entry = db.get_host_values("test-host").expect("read failed");
        assert_eq!(entry.connection_count, 42);
        assert_eq!(entry.last_used_date, 1234567890);

        cleanup_test_db(&path);
    }

    #[test]
    fn test_update_host_values() {
        let path = get_test_db_path();
        let db = FileDatabase::new(&path).expect("failed to create database");

        db.save_host_values("test-host", 1, 100)
            .expect("save failed");
        db.save_host_values("test-host", 5, 500)
            .expect("save failed");

        let entry = db.get_host_values("test-host").expect("read failed");
        assert_eq!(entry.connection_count, 5);
        assert_eq!(entry.last_used_date, 500);

        cleanup_test_db(&path);
    }

    #[test]
    fn test_multiple_hosts() {
        let path = get_test_db_path();
        let db = FileDatabase::new(&path).expect("failed to create database");

        db.save_host_values("host1", 10, 1000).expect("save failed");
        db.save_host_values("host2", 20, 2000).expect("save failed");
        db.save_host_values("host3", 30, 3000).expect("save failed");

        assert_eq!(db.get_host_values("host1").unwrap().connection_count, 10);
        assert_eq!(db.get_host_values("host2").unwrap().connection_count, 20);
        assert_eq!(db.get_host_values("host3").unwrap().connection_count, 30);

        cleanup_test_db(&path);
    }

    #[test]
    fn test_corrupt_database_is_backed_up_and_reset() {
        let path = get_test_db_path();
        fs::write(&path, "this is not valid ron").unwrap();

        let db = FileDatabase::new(&path).expect("should recover from a corrupt database");
        assert_eq!(db.get_host_values("host").unwrap().connection_count, 0);
        drop(db);

        // A second corruption keeps the first backup
        fs::write(&path, "corrupt again").unwrap();
        FileDatabase::new(&path).expect("should recover again");

        let backup = PathBuf::from(format!("{}.bak", path.display()));
        let second_backup = PathBuf::from(format!("{}.bak.1", path.display()));
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            "this is not valid ron"
        );
        assert_eq!(fs::read_to_string(&second_backup).unwrap(), "corrupt again");

        cleanup_test_db(&path);
        let _ = fs::remove_file(backup);
        let _ = fs::remove_file(second_backup);
    }

    #[test]
    fn test_database_persistence() {
        let path = get_test_db_path();

        {
            let db = FileDatabase::new(&path).expect("failed to create database");
            db.save_host_values("persistent-host", 99, 9999)
                .expect("save failed");
        }

        let db = FileDatabase::new(&path).expect("failed to reopen database");
        let entry = db.get_host_values("persistent-host").expect("read failed");
        assert_eq!(entry.connection_count, 99);
        assert_eq!(entry.last_used_date, 9999);

        cleanup_test_db(&path);
    }

    #[test]
    fn test_record_connection_preserves_concurrent_updates() {
        let path = get_test_db_path();
        let db1 = FileDatabase::new(&path).expect("failed to create db1");
        let db2 = FileDatabase::new(&path).expect("failed to create db2");

        db1.record_connection("host-a", 1000).unwrap();
        db2.record_connection("host-b", 2000).unwrap();
        db1.record_connection("host-b", 3000).unwrap();

        let reloaded = FileDatabase::new(&path).expect("failed to reopen db");
        let a = reloaded.get_host_values("host-a").unwrap();
        let b = reloaded.get_host_values("host-b").unwrap();
        assert_eq!(a.connection_count, 1);
        assert_eq!(a.last_used_date, 1000);
        assert_eq!(b.connection_count, 2);
        assert_eq!(b.last_used_date, 3000);

        cleanup_test_db(&path);
    }

    #[test]
    fn test_record_connection_saturates_count() {
        let path = get_test_db_path();
        let db = FileDatabase::new(&path).expect("failed to create db");
        db.save_host_values("host", i64::MAX, 10).unwrap();
        db.record_connection("host", 20).unwrap();

        let entry = db.get_host_values("host").unwrap();
        assert_eq!(entry.connection_count, i64::MAX);
        assert_eq!(entry.last_used_date, 20);

        cleanup_test_db(&path);
    }
}
