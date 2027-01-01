//! Copying a database before its schema changes.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup as OnlineBackup, StepResult},
};

use crate::Error;

type Cause = Box<dyn std::error::Error + Send + Sync>;

/// How to back up a database before migrating it.
///
/// A backup is made only when a database file has migrations pending, and before any of them
/// run. In-memory, temporary and empty databases are not backed up. If the backup fails, the
/// migration does not run.
///
/// Backups are named after the database, the schema and the version they hold, such as
/// `app.db.my_app.v3.bak`. Backing up the same version again replaces the earlier backup.
///
/// The backup has the same permissions as the database, and is as sensitive.
#[derive(Debug, Clone)]
pub struct Backup {
    keep: Option<usize>,
}

impl Backup {
    /// Back up to a file in the same directory as the database, keeping every backup.
    pub fn beside_database() -> Self {
        Backup { keep: None }
    }

    /// Keep only the `count` most recent backups of each schema.
    ///
    /// Older ones are deleted after each new backup. The new backup is always kept, even if
    /// `count` is 0.
    pub fn keep(mut self, count: usize) -> Self {
        self.keep = Some(count);
        self
    }

    /// Back up the last committed state of the database that `connection` has open.
    ///
    /// The caller holds the write lock through `connection`, so that nothing is committed
    /// between the backup and the migration.
    pub(crate) fn create(
        &self,
        connection: &Connection,
        schema: &str,
        version: u32,
    ) -> Result<(), Error> {
        let database = match connection.path() {
            Some("") => {
                tracing::trace!("Not backing up a database which is not in a file");
                return Ok(());
            }
            Some(path) => Path::new(path),
            None => {
                return Err(Error::Backup {
                    database: PathBuf::new(),
                    cause: "the path of the database is not known, or is not UTF-8".into(),
                });
            }
        };
        self.create_beside(database, schema, version)
            .map_err(|cause| Error::Backup {
                database: database.to_owned(),
                cause,
            })
    }

    fn create_beside(&self, database: &Path, schema: &str, version: u32) -> Result<(), Cause> {
        // A connection can't copy a database that it is writing to, so read through another.
        // Never open the file except through SQLite: on Unix, closing it would release the
        // locks which this process holds.
        let source = Connection::open_with_flags(
            database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let has_content = source.prepare("SELECT 1 FROM sqlite_master")?.exists([])?;
        if !has_content {
            tracing::trace!("Not backing up an empty database");
            return Ok(());
        }

        let prefix = backup_prefix(database, schema)?;
        let backup = database.with_file_name(format!("{prefix}{version}.bak"));
        let partial = database.with_file_name(format!("{prefix}{version}.partial"));

        let copied = copy(&source, database, &partial)
            .and_then(|()| fs::rename(&partial, &backup).map_err(Cause::from))
            .and_then(|()| sync_directory(&backup).map_err(Cause::from));
        if let Err(cause) = copied {
            let _ = fs::remove_file(&partial);
            return Err(cause);
        }
        tracing::info!(backup = %backup.display(), "Backed up the database before migrating");

        if let Some(keep) = self.keep {
            // There is a backup, so failing to tidy up is no reason not to migrate.
            if let Err(error) = prune(&backup, &prefix, keep) {
                tracing::warn!(%error, "Could not delete old database backups");
            }
        }
        Ok(())
    }
}

/// What the names of all backups of `schema` start with, up to the version.
fn backup_prefix(database: &Path, schema: &str) -> Result<String, Cause> {
    let name = database
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the database has no file name")?;
    let mut prefix = format!("{name}.");
    // A schema can have any name, but not all characters can be in a file's.
    for byte in schema.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.".contains(&byte) {
            prefix.push(byte.into());
        } else {
            prefix.push_str(&format!("%{byte:02X}"));
        }
    }
    prefix.push_str(".v");
    Ok(prefix)
}

/// Copy all of `source`, which is the file at `database`, to `target`.
fn copy(source: &Connection, database: &Path, target: &Path) -> Result<(), Cause> {
    // A run which stopped part way may have left one.
    match fs::remove_file(target) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    create_private(target)?;

    let mut copy = Connection::open(target)?;
    match OnlineBackup::new(source, &mut copy)?.step(-1)? {
        StepResult::Done => {}
        other => return Err(format!("the copy did not finish: {other:?}").into()),
    }
    copy.close().map_err(|(_, error)| error)?;

    fs::set_permissions(target, fs::metadata(database)?.permissions())?;
    Ok(())
}

/// Create an empty file which only this user can read, where the platform supports that.
fn create_private(path: &Path) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map(drop)
}

/// Make a rename to `path` durable, so that a crash can't keep the migration but lose the backup.
fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(directory) = path.parent() {
        fs::File::open(directory)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Delete all but the `keep` most recent backups which start with `prefix`, sparing `newest`.
fn prune(newest: &Path, prefix: &str, keep: usize) -> io::Result<()> {
    let Some(directory) = newest.parent() else {
        return Ok(());
    };
    let mut others: Vec<(SystemTime, u32, PathBuf)> = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let version = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(prefix)?.strip_suffix(".bak"))
            .and_then(|version| version.parse().ok());
        if let Some(version) = version
            && path != newest
        {
            others.push((entry.metadata()?.modified()?, version, path));
        }
    }
    // By time, because a restored database is backed up again at an earlier version.
    others.sort();
    let excess = (others.len() + 1).saturating_sub(keep.max(1));
    for (_, _, path) in others.into_iter().take(excess) {
        fs::remove_file(&path)?;
        tracing::debug!(backup = %path.display(), "Deleted an old database backup");
    }
    Ok(())
}
